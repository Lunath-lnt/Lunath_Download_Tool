//! Windows 直写（无缓冲 + 写穿）对齐块写入器 + 全局单线程写泵（QD=1）+ 启动时磁盘写速自探测。
//!
//! 背景（实测数据见 `segment_coordinator.rs` 顶部说明）：
//! 本机 QLC NVMe 上，经 Windows 页缓存的稀疏单文件 16 路并发写 1 GB 后，
//! 系统脏页水位触发全局写节流：worker 的 `write/flush`、协调器日志、甚至
//! 12 KB 的 DB JSON 落盘都会被阻塞 10–14 秒（`[db] persist slow (bg):
//! total=12831ms`、`seg finish flush took 11294ms`、`coord loop gap 10116ms`）。
//! 而绕过页缓存的 `FILE_FLAG_NO_BUFFERING | FILE_FLAG_WRITE_THROUGH` +
//! 稀疏文件 + 1 MB 对齐块直写，同机实测 1 GB 仅 0.70 s（≈1.47 GB/s），
//! 最大单块延迟 55 ms，写后 `FlushFileBuffers` 仅 1 ms，不再产生脏页积压。
//!
//! 为什么改成「全局单线程写泵（设备队列深度 QD=1）」：
//! 2026-12-22 独立队列深度基准（16 区间轮转 1 MB 对齐块）
//! 发现该盘在突发大写入后的降速窗口内对队列深度极度敏感——同窗口实测：
//!   QD= 1 → 911–1286 MB/s（maxLat 2–37 ms）
//!   QD= 2 → 643–1717 MB/s
//!   QD= 4 →   41 MB/s（maxLat 263 ms）
//!   QD= 8 →   28 MB/s（maxLat 675 ms）
//!   QD=16 →   20 MB/s（maxLat 2273 ms）
//! 旧实现每个 worker 各自 `spawn_blocking` 写、最多 2 块在飞，16 路合计在飞可达
//! 32 块（QD≈32），恰好落在最差区间（旧轮实测中段掉到 ~29 MB/s 持续 17 s）。
//! 现在所有 worker 的满块都交给同一个专用写线程串行 `write_all_at`（QD=1）：
//! 每个 worker 提交一块后等待 ack（拿到块缓冲复用）再继续读网络 → 设备侧永远
//! 只有一个在飞写，磁盘变慢时 ack 变慢 → 对网络读施加背压（"阀门"而非"刹车"）；
//! 磁盘快时单线程 1 MB 写也能跑 1.4 GB/s 以上，远高于 158 MB/s 的网络目标。
//!
//! 约束：无缓冲 I/O 要求「偏移、长度、内存缓冲区地址」三者都按卷扇区对齐
//! （本机 4 KB，取 1 MB 块对齐兼容 4Kn）。因此直写模式下：
//!   * 目标文件必须处于稀疏（FSCTL_SET_SPARSE）状态并预分配到对齐长度；
//!   * 分段边界必须是 [`DIRECT_BLOCK`] 的整数倍（见 build_fresh_segments /
//!     try_split_largest / try_proactive_split 的对齐逻辑）；
//!   * 每个 worker 持有一块对齐缓冲区：填满 1 MB → 交给全局写泵 → 等 ack 取回
//!     缓冲块（同时意味着该块已写穿落盘）；磁盘变慢时自然背压；
//!   * 段尾不足 1 MB 的残块在 flush 时零填充到块边界写出（仅文件最后一段
//!     可能出现），任务收尾时再把文件截回精确长度。

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::AsyncWriteExt;

/// 直写对齐块大小（1 MiB）。
pub const DIRECT_BLOCK: usize = 1024 * 1024;
/// 与 [`DIRECT_BLOCK`] 等值的 i64 版本（分段边界运算用）。
pub const DIRECT_BLOCK_I64: i64 = DIRECT_BLOCK as i64;

#[cfg(windows)]
const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
#[cfg(windows)]
const FILE_FLAG_WRITE_THROUGH: u32 = 0x8000_0000;

/// 向下对齐到 `align` 的整数倍（`v >= 0`，`align > 0`）。
#[inline]
pub fn align_down(v: i64, align: i64) -> i64 {
    debug_assert!(align > 0);
    v.div_euclid(align) * align
}

/// 向上对齐到 `align` 的整数倍（`v >= 0`，`align > 0`）。
#[inline]
pub fn align_up(v: i64, align: i64) -> i64 {
    debug_assert!(align > 0);
    ((v + align - 1).div_euclid(align)) * align
}

/// 4096 字节对齐的 1 MB 内存块。无缓冲 `WriteFile` 要求缓冲区地址对齐。
pub(crate) struct AlignedBlock {
    ptr: *mut u8,
}

// 块的所有权在 worker 与 spawn_blocking 写任务之间转移，指针本身独占访问。
unsafe impl Send for AlignedBlock {}
unsafe impl Sync for AlignedBlock {}

impl AlignedBlock {
    pub(crate) fn new() -> io::Result<Self> {
        let layout = std::alloc::Layout::from_size_align(DIRECT_BLOCK, 4096)
            .map_err(|e| io::Error::other(format!("aligned layout: {e}")))?;
        // SAFETY: layout 的 size 非零；alloc_zeroed 返回的块由 Drop 用同一 layout 释放。
        let ptr = unsafe { std::alloc::alloc_zeroed(layout) };
        if ptr.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::OutOfMemory,
                "allocate 1MiB aligned direct-IO block failed",
            ));
        }
        Ok(Self { ptr })
    }

    #[inline]
    fn as_slice(&self) -> &[u8] {
        // SAFETY: ptr 指向 DIRECT_BLOCK 字节的有效分配，生命周期与 self 绑定。
        unsafe { std::slice::from_raw_parts(self.ptr, DIRECT_BLOCK) }
    }

    #[inline]
    fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: 同上；&mut self 保证独占访问。
        unsafe { std::slice::from_raw_parts_mut(self.ptr, DIRECT_BLOCK) }
    }
}

impl Drop for AlignedBlock {
    fn drop(&mut self) {
        if let Ok(layout) = std::alloc::Layout::from_size_align(DIRECT_BLOCK, 4096) {
            // SAFETY: 与 new() 中分配时相同的 layout。
            unsafe { std::alloc::dealloc(self.ptr, layout) };
        }
    }
}

/// 以直写标志（无缓冲 + 写穿）打开已存在的文件做读写。
pub(crate) fn open_direct_rw(path: &Path) -> io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true).write(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(FILE_FLAG_NO_BUFFERING | FILE_FLAG_WRITE_THROUGH);
    }
    opts.open(path)
}

/// 在指定文件偏移写满整个 `buf`（缓冲区与偏移须满足无缓冲对齐）。
fn write_all_at(file: &std::fs::File, buf: &[u8], off: u64) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        let mut done = 0usize;
        while done < buf.len() {
            let n = file.seek_write(&buf[done..], off + done as u64)?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "direct write returned 0 bytes",
                ));
            }
            done += n;
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::FileExt;
        file.write_all_at(buf, off)
    }
}

/// 写泵任务：把一块已填满（或零填充封口）的对齐块写到 `file` 的 `offset`。
struct PumpJob {
    file: Arc<std::fs::File>,
    offset: u64,
    block: AlignedBlock,
    ack: tokio::sync::oneshot::Sender<(io::Result<()>, AlignedBlock)>,
}

/// 全局单线程写泵（进程内唯一）：所有直写 worker 的块都串行经过它落盘，
/// 保证设备队列深度恒为 1（QD=1）。专用 OS 线程阻塞执行 `write_all_at`，
/// 完成后通过 oneshot 把结果与块缓冲还给提交者。
pub struct WritePump {
    tx: tokio::sync::mpsc::Sender<PumpJob>,
}

static WRITE_PUMP: std::sync::OnceLock<WritePump> = std::sync::OnceLock::new();

/// 取全局写泵（首次调用时启动专用写线程）。
pub fn write_pump() -> &'static WritePump {
    WRITE_PUMP.get_or_init(WritePump::start)
}

impl WritePump {
    fn start() -> Self {
        // 容量 64：每个 worker 同一时刻只会有 1 块在排队等 ack（提交后即等待），
        // 16 路远低于容量；留余量给多任务并发时的短暂峰值。
        let (tx, mut rx) = tokio::sync::mpsc::channel::<PumpJob>(64);
        let spawn_res = std::thread::Builder::new()
            .name("ldt-disk-writer".to_string())
            .spawn(move || {
                while let Some(job) = rx.blocking_recv() {
                    let PumpJob {
                        file,
                        offset,
                        block,
                        ack,
                    } = job;
                    let res = write_all_at(&file, block.as_slice(), offset);
                    // 先释放句柄引用再回 ack：调用方收到 ack 后立即做 truncate/rename
                    // 时不会与本线程持有的旧句柄竞争。
                    drop(file);
                    let _ = ack.send((res, block));
                }
            });
        if let Err(e) = spawn_res {
            // 极端情况下线程创建失败：闭包（连同 rx）已被丢弃，channel 失效，
            // 后续 submit 会立刻返回错误而不是 panic。
            log::error!("[dl-perf] spawn disk writer thread failed: {e}");
            return Self { tx };
        }
        Self { tx }
    }

    /// 提交一块并等待写完（ack 返回块缓冲与写结果）。`Err` 表示写失败或写泵已退出。
    async fn submit(&self, file: Arc<std::fs::File>, offset: u64, block: AlignedBlock) -> io::Result<AlignedBlock> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tx
            .send(PumpJob {
                file,
                offset,
                block,
                ack: tx,
            })
            .await
            .map_err(|_| io::Error::other("disk writer pump is closed"))?;
        match rx.await {
            Ok((Ok(()), block)) => Ok(block),
            Ok((Err(e), _)) => Err(e),
            Err(_) => Err(io::Error::other("disk writer pump dropped ack")),
        }
    }
}

/// 段级直写器：1 MB 块对齐、无缓冲 + 写穿、全局写泵串行落盘（QD=1）。
///
/// 调用契约：
/// - `base_off` 必须是 [`DIRECT_BLOCK`] 的整数倍，且等于请求 Range 的起点；
/// - `write_all` 按到达顺序拼接字节流，满 1 MB 即提交写泵并等待该块写穿确认；
/// - `flush` 把不足 1 MB 的残块零填充后提交写出；
///   **`flush` 之后不得再调用 `write_all`**（残块已把当前块封口）。
pub struct DirectWriter {
    file: Arc<std::fs::File>,
    /// 当前填充块；提交后在等 ack 期间为 None，ack 归还同一块复用（零分配抖动）。
    active: Option<AlignedBlock>,
    fill: usize,
    base_off: u64,
    blocks_submitted: u64,
    data_received: u64,
    data_written: u64,
}

impl DirectWriter {
    /// 打开目标文件并分配 1 块对齐缓冲区。
    pub fn open(path: &Path, base_off: u64) -> io::Result<Self> {
        debug_assert_eq!(base_off % DIRECT_BLOCK_I64 as u64, 0);
        let file = open_direct_rw(path)?;
        let b0 = AlignedBlock::new()?;
        Ok(Self {
            file: Arc::new(file),
            active: Some(b0),
            fill: 0,
            base_off,
            blocks_submitted: 0,
            data_received: 0,
            data_written: 0,
        })
    }

    /// 已经被设备确认（写穿完成）的数据字节数（不含零填充字节）。
    pub fn durable_data_bytes(&self) -> u64 {
        self.data_written
    }

    /// 已接收（写入流水线）的数据字节数。
    pub fn received_data_bytes(&self) -> u64 {
        self.data_received
    }

    /// 把当前活动块（满块或零填充后的残块）提交给全局写泵并等待写穿完成。
    async fn submit_active(&mut self) -> io::Result<()> {
        let mut block = self
            .active
            .take()
            .ok_or_else(|| io::Error::other("direct writer: no active block"))?;
        let data_bytes = self.fill as u64;
        if self.fill < DIRECT_BLOCK {
            block.as_mut_slice()[self.fill..].fill(0);
        }
        let off = self.base_off + self.blocks_submitted * DIRECT_BLOCK as u64;
        self.blocks_submitted += 1;
        self.fill = 0;
        let returned = write_pump()
            .submit(Arc::clone(&self.file), off, block)
            .await?;
        self.active = Some(returned);
        self.data_written += data_bytes;
        Ok(())
    }

    /// 追加一段数据（任意长度）。满块时提交写泵并等待写穿确认；磁盘慢时在
    /// 这里等待，对网络读形成自然背压（设备侧始终 QD=1，不会触发 QLC 队列
    /// 深度悬崖）。
    pub async fn write_all(&mut self, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            if self.active.is_none() {
                return Err(io::Error::other("direct writer: buffer missing (previous write failed)"));
            }
            let space = DIRECT_BLOCK - self.fill;
            let n = space.min(data.len());
            {
                let block = self
                    .active
                    .as_mut()
                    .ok_or_else(|| io::Error::other("direct writer: no active block"))?;
                block.as_mut_slice()[self.fill..self.fill + n].copy_from_slice(&data[..n]);
            }
            self.fill += n;
            self.data_received += n as u64;
            data = &data[n..];
            if self.fill == DIRECT_BLOCK {
                self.submit_active().await?;
            }
        }
        Ok(())
    }

    /// 把残块（如有）零填充写出并等待写穿确认。之后不得再写。
    pub async fn flush(&mut self) -> io::Result<()> {
        if self.fill > 0 {
            self.submit_active().await?;
        }
        Ok(())
    }
}

/// 启动时磁盘直写探测的结果。
#[derive(Debug, Clone, Copy)]
pub struct DirectProbe {
    /// 实测直写吞吐（字节/秒）。
    pub bytes_per_sec: f64,
    /// 实测总耗时（毫秒）。
    pub elapsed_ms: u128,
    /// 单块最大写延迟（毫秒）。
    pub max_block_ms: u128,
    /// 写入总字节数。
    pub bytes: u64,
    /// 并发写流数。
    pub streams: usize,
}

impl DirectProbe {
    pub fn mb_per_sec(&self) -> f64 {
        self.bytes_per_sec / 1_000_000.0
    }
}

/// 启动探测只写 16 MB：快盘 ~11 ms 完成；即使磁盘正处于降速窗口（~15 MB/s）
/// 也只需 ~1 s，不会像旧探测（64 MB × 3 次重试）那样在慢盘上白等 11 秒才开下。
const PROBE_BYTES: usize = 16 * 1024 * 1024;
/// 探测与正式写入保持一致：单线程串行（QD=1）。
const PROBE_STREAMS: usize = 1;

#[cfg(windows)]
fn probe_blocking(path: &Path) -> io::Result<DirectProbe> {
    use std::os::windows::io::AsRawHandle;
    use std::time::Instant;

    // 1. 建文件 → 置稀疏 → 设长度到探测大小（模拟目标文件预分配）。
    {
        let f = std::fs::File::create(path)?;
        let handle = f.as_raw_handle();
        #[repr(C)]
        struct SetSparseBuf {
            set_sparse: u32,
        }
        let sb = SetSparseBuf { set_sparse: 1 };
        let ok = unsafe {
            windows_sys::Win32::System::IO::DeviceIoControl(
                handle,
                windows_sys::Win32::System::Ioctl::FSCTL_SET_SPARSE,
                &sb as *const SetSparseBuf as *const core::ffi::c_void,
                std::mem::size_of::<SetSparseBuf>() as u32,
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        f.set_len(PROBE_BYTES as u64)?;
    }

    let mut template = AlignedBlock::new()?;
    // 填充非零测试样式（避免被当成零区间处理）。
    template.as_mut_slice().fill(0xA5);

    let blocks_total = PROBE_BYTES / DIRECT_BLOCK;
    let f = open_direct_rw(path)?;
    let mut max_us: u64 = 0;
    let started = Instant::now();
    for b in 0..blocks_total {
        let off = (b * DIRECT_BLOCK) as u64;
        let t0 = Instant::now();
        write_all_at(&f, template.as_slice(), off)?;
        let us = t0.elapsed().as_micros() as u64;
        if us > max_us {
            max_us = us;
        }
    }
    let elapsed = started.elapsed();
    let elapsed_secs = elapsed.as_secs_f64().max(1e-6);
    Ok(DirectProbe {
        bytes_per_sec: PROBE_BYTES as f64 / elapsed_secs,
        elapsed_ms: elapsed.as_millis(),
        max_block_ms: (max_us / 1000) as u128,
        bytes: PROBE_BYTES as u64,
        streams: PROBE_STREAMS,
    })
}

/// 探测指定目标文件所在目录的直写能力：在目标同目录创建一个临时稀疏文件，
/// 用与下载相同的 `NO_BUFFERING|WRITE_THROUGH` + 1 MB 对齐块、单线程串行（QD=1）
/// 写 16 MB，测吞吐与最大单块延迟，随后删除探测文件。
///
/// 仅 Windows 支持；其它平台返回 `ErrorKind::Unsupported`。
pub async fn probe_direct_write(dest: &Path) -> io::Result<DirectProbe> {
    #[cfg(not(windows))]
    {
        let _ = dest;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "direct write probe is only supported on Windows",
        ))
    }
    #[cfg(windows)]
    {
        let dir = dest
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."));
        let name = dest
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("download");
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let probe_path = dir.join(format!(
            ".{name}.ldtprobe-{}-{nanos}.tmp",
            std::process::id()
        ));
        let probe_path_task = probe_path.clone();
        let joined = tokio::task::spawn_blocking(move || probe_blocking(&probe_path_task)).await;
        let _ = tokio::fs::remove_file(&probe_path).await;
        match joined {
            Ok(r) => r,
            Err(e) => Err(io::Error::other(format!("disk probe task failed: {e}"))),
        }
    }
}

/// 段写入目标：旧缓冲写（tokio BufWriter，经 Windows 页缓存）或直写
/// （无缓冲 + 写穿）。do_segment 在两种模式间透明切换。
pub enum SegSink {
    Buffered(tokio::io::BufWriter<tokio::fs::File>),
    Direct(DirectWriter),
}

impl SegSink {
    pub fn is_direct(&self) -> bool {
        matches!(self, SegSink::Direct(_))
    }

    pub async fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        match self {
            SegSink::Buffered(w) => w.write_all(buf).await,
            SegSink::Direct(w) => w.write_all(buf).await,
        }
    }

    /// 把已缓冲的数据写到磁盘/页缓存。直写模式下会把不足 1 MB 的残块零填充
    /// 到块边界写出并等待所有在飞写完成——调用后本段不得再写入。
    pub async fn flush(&mut self) -> io::Result<()> {
        match self {
            SegSink::Buffered(w) => w.flush().await,
            SegSink::Direct(w) => w.flush().await,
        }
    }

    pub async fn sync_data(&self) -> io::Result<()> {
        match self {
            SegSink::Buffered(w) => w.get_ref().sync_data().await,
            // 写穿（FILE_FLAG_WRITE_THROUGH）：每次写完成即已落盘，无需额外刷盘。
            SegSink::Direct(_) => Ok(()),
        }
    }

    /// 直写模式下：已被设备确认写入的数据字节数（本次 attempt 相对 base_off）。
    pub fn durable_data_bytes(&self) -> Option<u64> {
        match self {
            SegSink::Buffered(_) => None,
            SegSink::Direct(w) => Some(w.durable_data_bytes()),
        }
    }

    pub fn buffered_file(&self) -> Option<&tokio::fs::File> {
        match self {
            SegSink::Buffered(w) => Some(w.get_ref()),
            SegSink::Direct(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn align_helpers() {
        assert_eq!(align_down(0, DIRECT_BLOCK_I64), 0);
        assert_eq!(align_down(DIRECT_BLOCK_I64 + 123, DIRECT_BLOCK_I64), DIRECT_BLOCK_I64);
        assert_eq!(align_up(DIRECT_BLOCK_I64 + 1, DIRECT_BLOCK_I64), 2 * DIRECT_BLOCK_I64);
        assert_eq!(align_up(0, DIRECT_BLOCK_I64), 0);
        assert_eq!(align_up(DIRECT_BLOCK_I64, DIRECT_BLOCK_I64), DIRECT_BLOCK_I64);
    }

    #[tokio::test]
    async fn direct_writer_roundtrip_with_partial_tail() {
        let dir = std::env::temp_dir().join(format!("ldt-direct-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("roundtrip.bin");
        let total: usize = 2 * DIRECT_BLOCK + 12345;
        let padded: u64 = ((total as i64 + DIRECT_BLOCK_I64 - 1) / DIRECT_BLOCK_I64) as u64
            * DIRECT_BLOCK as u64;
        // 预分配对齐长度
        {
            let f = std::fs::File::create(&path).unwrap();
            f.set_len(padded).unwrap();
        }
        // 模拟 16 KB 分片到达
        let data: Vec<u8> = (0..total).map(|i| (i % 251) as u8).collect();
        let mut w = DirectWriter::open(&path, 0).unwrap();
        for chunk in data.chunks(16 * 1024 + 7) {
            w.write_all(chunk).await.unwrap();
        }
        assert_eq!(w.received_data_bytes(), total as u64);
        w.flush().await.unwrap();
        assert_eq!(w.durable_data_bytes(), total as u64);
        drop(w);
        let got = std::fs::read(&path).unwrap();
        assert_eq!(got.len() as u64, padded);
        assert_eq!(&got[..total], &data[..]);
        assert!(got[total..].iter().all(|&b| b == 0), "tail padding must be zero");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn direct_writer_concurrent_regions_share_pump() {
        // 两个 worker 同时经全局写泵写同一文件的不同对齐区间，模拟多分段并发下载：
        // 泵必须按各自提交顺序写对偏移，互不串扰。
        let dir = std::env::temp_dir().join(format!("ldt-direct-pump-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("two-regions.bin");
        // 区间边界必须是 1MB 对齐（直写契约）；两段各 2 块整。
        let region: usize = 2 * DIRECT_BLOCK;
        let total = region * 2;
        {
            let f = std::fs::File::create(&path).unwrap();
            f.set_len(total as u64).unwrap();
        }
        let data_a: Vec<u8> = (0..region).map(|i| ((i * 7 + 1) % 251) as u8).collect();
        let data_b: Vec<u8> = (0..region).map(|i| ((i * 13 + 5) % 241) as u8).collect();
        let p1 = path.clone();
        let p2 = path.clone();
        let a = data_a.clone();
        let b = data_b.clone();
        let t1 = tokio::spawn(async move {
            let mut w = DirectWriter::open(&p1, 0).unwrap();
            for chunk in a.chunks(9000) {
                w.write_all(chunk).await.unwrap();
            }
            w.flush().await.unwrap();
        });
        let t2 = tokio::spawn(async move {
            let mut w = DirectWriter::open(&p2, region as u64).unwrap();
            for chunk in b.chunks(11000) {
                w.write_all(chunk).await.unwrap();
            }
            w.flush().await.unwrap();
        });
        t1.await.unwrap();
        t2.await.unwrap();
        let got = std::fs::read(&path).unwrap();
        assert_eq!(got.len(), total);
        assert_eq!(&got[..region], &data_a[..]);
        assert_eq!(&got[region..region + region], &data_b[..]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn direct_writer_writes_at_aligned_base_offset() {
        let dir = std::env::temp_dir().join(format!("ldt-direct-off-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("offset.bin");
        let base = 2 * DIRECT_BLOCK_I64 as u64;
        let payload = vec![0x5Au8; DIRECT_BLOCK + 10];
        {
            let f = std::fs::File::create(&path).unwrap();
            f.set_len(base + 2 * DIRECT_BLOCK as u64).unwrap();
        }
        let mut w = DirectWriter::open(&path, base).unwrap();
        w.write_all(&payload).await.unwrap();
        // 写泵在每块写穿后才回 ack：写满的 1MB 块此刻已经落盘确认，残块 10 字节待 flush。
        assert_eq!(w.durable_data_bytes(), DIRECT_BLOCK as u64);
        w.flush().await.unwrap();
        assert_eq!(w.durable_data_bytes(), payload.len() as u64);
        drop(w);
        let got = std::fs::read(&path).unwrap();
        assert!(got[..base as usize].iter().all(|&b| b == 0));
        assert!(got[base as usize..base as usize + payload.len()].iter().all(|&b| b == 0x5A));
        let _ = std::fs::remove_dir_all(&dir);
    }
}