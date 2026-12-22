// ===========================================================================
// AGPL-3.0 SOURCE PORT NOTICE
// 本文件与 nx-dl-engine 其余文件同属 LunathBox 下载引擎（源自 FluxDown,
// AGPL-3.0, https://github.com/zerx-lab/FluxDown）；依 GPL-3.0 第 13 条并入
// LunathBox(GPL-3.0), 对本文件的修改须继续以 AGPL-3.0 授权并保留本声明。
// ===========================================================================
//! 下载引擎分段性能探针（诊断用，默认关闭）。
//!
//! 目的：把「哪一段慢、并发多少、瞬时速率多少」变成可观测数据，避免只能靠
//! 总吞吐猜测瓶颈。探针**只在显式开启时**采集（环境变量
//! `LUNATH_DL_PERF=1`），关闭时零开销（一次环境变量读取 + 原子标志）。
//!
//! 输出格式（每条一行，便于 grep）：
//! ```text
//! [dl-perf] seg=3 start=123456 end=234567 bytes=111111 rate=12.3MB/s dur=9.0s
//! [dl-perf] ramp alive=16 allowed=16 cap=16 thr=150.8MB/s
//! [dl-perf] stall seg=3 idle=5.1s
//! ```
//!
//! 速率统一以 **MB/s（十进制 1e6）** 标注，与用户可见的下载速度单位一致。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use crate::logger::log_info;

/// 探针是否开启（进程级一次性求值）。
static ENABLED: OnceLock<bool> = OnceLock::new();

/// 进程级累计下载字节（供探针做全局速率采样）。
static TOTAL_BYTES: AtomicU64 = AtomicU64::new(0);

/// 探针开关。开启时返回 true。
#[must_use]
pub fn enabled() -> bool {
    *ENABLED.get_or_init(|| {
        let v = std::env::var("LUNATH_DL_PERF")
            .map(|s| {
                let s = s.trim().to_ascii_lowercase();
                s == "1" || s == "true" || s == "on" || s == "yes"
            })
            .unwrap_or(false);
        if v {
            log_info!("[dl-perf] 引擎性能探针已开启");
        }
        v
    })
}

/// 累加进程级下载字节（供全局速率探针使用）。
pub fn add_bytes(n: u64) {
    if enabled() {
        TOTAL_BYTES.fetch_add(n, Ordering::Relaxed);
    }
}

/// 读取进程级累计下载字节。
#[must_use]
pub fn total_bytes() -> u64 {
    TOTAL_BYTES.load(Ordering::Relaxed)
}

/// 单段的采样记录。
#[derive(Debug, Clone)]
pub struct SegSample {
    pub seg_index: i32,
    pub start_byte: i64,
    pub end_byte: i64,
    pub bytes: u64,
    pub elapsed_secs: f64,
}

impl SegSample {
    /// 平均速率（MB/s，十进制）。
    #[must_use]
    pub fn rate_mbps(&self) -> f64 {
        if self.elapsed_secs <= 0.0 {
            return 0.0;
        }
        (self.bytes as f64 / 1_000_000.0) / self.elapsed_secs
    }
}

/// 段的实时速率探针：worker 在段开始/结束时调用，累计字节并计算平均速率。
///
/// 只保留一个可变状态（字节数 + 起始时刻），不参与任何调度决策——
/// 纯观测，探针关闭时全部短路。
pub struct SegProbe {
    seg_index: i32,
    start_byte: i64,
    end_byte: i64,
    started: Instant,
    bytes: AtomicU64,
}

impl SegProbe {
    /// 段开始时创建。探针关闭时仍返回对象，但所有记账短路。
    #[must_use]
    pub fn start(seg_index: i32, start_byte: i64, end_byte: i64) -> Self {
        Self {
            seg_index,
            start_byte,
            end_byte,
            started: Instant::now(),
            bytes: AtomicU64::new(0),
        }
    }

    /// 累加本段已写入字节。
    pub fn add(&self, n: u64) {
        if enabled() {
            self.bytes.fetch_add(n, Ordering::Relaxed);
            add_bytes(n);
        }
    }

    /// 段结束：返回样本（探针关闭时返回 None，避免无谓格式化开销）。
    pub fn finish(&self) -> Option<SegSample> {
        if !enabled() {
            return None;
        }
        Some(SegSample {
            seg_index: self.seg_index,
            start_byte: self.start_byte,
            end_byte: self.end_byte,
            bytes: self.bytes.load(Ordering::Relaxed),
            elapsed_secs: self.started.elapsed().as_secs_f64(),
        })
    }
}

/// 段探针在离开作用域时自动打印一行样本日志。
///
/// 用 Drop 而非在每个返回点显式收尾：`do_segment` 有取消/停滞/流错误/截断/
/// 正常完成 五条返回路径，Drop 保证**任何**退出都会留下速率记录，且不漏记。
impl Drop for SegProbe {
    fn drop(&mut self) {
        if let Some(sample) = self.finish() {
            let line = format_seg(&sample);
            log_info!("{line}");
            record_event(line);
        }
    }
}

/// 把样本打成一行日志（调用方决定何时打印）。
#[must_use]
pub fn format_seg(sample: &SegSample) -> String {
    format!(
        "[dl-perf] seg={} start={} end={} bytes={} rate={:.1}MB/s dur={:.2}s",
        sample.seg_index,
        sample.start_byte,
        sample.end_byte,
        sample.bytes,
        sample.rate_mbps(),
        sample.elapsed_secs
    )
}

/// ramp（自适应连接调度）窗口采样。
#[derive(Debug, Clone)]
pub struct RampSample {
    pub alive: usize,
    pub allowed: usize,
    pub cap: usize,
    pub window_mbps: f64,
    pub total_mbps: f64,
}

impl RampSample {
    #[must_use]
    pub fn format(&self) -> String {
        format!(
            "[dl-perf] ramp alive={} allowed={} cap={} win={:.1}MB/s total={:.1}MB/s",
            self.alive, self.allowed, self.cap, self.window_mbps, self.total_mbps
        )
    }
}

/// 段停滞事件（某段时间内该段没有任何字节到达）。
#[derive(Debug, Clone)]
pub struct StallSample {
    pub seg_index: i32,
    pub idle_secs: f64,
    pub bytes_in_window: u64,
}

impl StallSample {
    #[must_use]
    pub fn format(&self) -> String {
        format!(
            "[dl-perf] stall seg={} idle={:.1}s bytes_in_window={}",
            self.seg_index, self.idle_secs, self.bytes_in_window
        )
    }
}

/// 写路径各阶段的累计耗时（微秒）——用于定位「哪一步在阻塞整个流水线」。
///
/// 分四类：`net`（等网络 chunk）、`write`（BufWriter 写入）、`flush`
/// （BufWriter→文件）、`sync`（fdatasync 合并闸）。哪一项占满了墙钟时间，
/// 瓶颈就在那一项。
#[derive(Debug, Default, Clone, Copy)]
pub struct PhaseTimers {
    pub net_us: u64,
    pub write_us: u64,
    pub flush_us: u64,
    pub sync_us: u64,
    pub loop_us: u64,
    pub body_us: u64,
}

impl PhaseTimers {
    /// 把本段的相位耗时并入全局累加器。
    pub fn merge(&self, global: &mut PhaseTimers) {
        global.net_us = global.net_us.saturating_add(self.net_us);
        global.write_us = global.write_us.saturating_add(self.write_us);
        global.flush_us = global.flush_us.saturating_add(self.flush_us);
        global.sync_us = global.sync_us.saturating_add(self.sync_us);
        global.loop_us = global.loop_us.saturating_add(self.loop_us);
        global.body_us = global.body_us.saturating_add(self.body_us);
    }

    #[must_use]
    pub fn format(&self, label: &str) -> String {
        let total = self.net_us + self.write_us + self.flush_us + self.sync_us;
        let loop_total = self.loop_us;
        let pct = |v: u64| -> f64 {
            if total == 0 {
                0.0
            } else {
                v as f64 * 100.0 / total as f64
            }
        };
        format!(
            "[dl-perf] phase {} net={:.1}%({}ms) write={:.1}%({}ms) flush={:.1}%({}ms) sync={:.1}%({}ms) body={:.1}%({}ms) | loop={}ms chunks={} avg_chunk={}KB",
            label,
            pct(self.net_us),
            self.net_us / 1000,
            pct(self.write_us),
            self.write_us / 1000,
            pct(self.flush_us),
            self.flush_us / 1000,
            pct(self.sync_us),
            self.sync_us / 1000,
            pct(self.body_us),
            self.body_us / 1000,
            loop_total / 1000,
            chunk_count(),
            if chunk_count() == 0 {
                0
            } else {
                (total_bytes() / chunk_count() / 1024) as u64
            }
        )
    }
}

/// 全局相位耗时累加器（进程级，原子计数——段未结束时也能看到累计值）。
static PHASE_NET_US: AtomicU64 = AtomicU64::new(0);
static PHASE_WRITE_US: AtomicU64 = AtomicU64::new(0);
static PHASE_FLUSH_US: AtomicU64 = AtomicU64::new(0);
static PHASE_SYNC_US: AtomicU64 = AtomicU64::new(0);
static PHASE_LOOP_US: AtomicU64 = AtomicU64::new(0);
static PHASE_BODY_US: AtomicU64 = AtomicU64::new(0);
static CHUNK_COUNT: AtomicU64 = AtomicU64::new(0);

/// 累加一个 chunk 计数。
pub fn add_chunk() {
    if enabled() {
        CHUNK_COUNT.fetch_add(1, Ordering::Relaxed);
    }
}

/// 读取累计 chunk 数。
#[must_use]
pub fn chunk_count() -> u64 {
    CHUNK_COUNT.load(Ordering::Relaxed)
}

/// 记录某相位的一次耗时（微秒）到全局累加器。
pub fn add_phase(kind: PhaseKind, micros: u64) {
    if !enabled() {
        return;
    }
    match kind {
        PhaseKind::Net => PHASE_NET_US.fetch_add(micros, Ordering::Relaxed),
        PhaseKind::Write => PHASE_WRITE_US.fetch_add(micros, Ordering::Relaxed),
        PhaseKind::Flush => PHASE_FLUSH_US.fetch_add(micros, Ordering::Relaxed),
        PhaseKind::Sync => PHASE_SYNC_US.fetch_add(micros, Ordering::Relaxed),
        PhaseKind::Loop => PHASE_LOOP_US.fetch_add(micros, Ordering::Relaxed),
        PhaseKind::Body => PHASE_BODY_US.fetch_add(micros, Ordering::Relaxed),
    };
}

/// 相位种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhaseKind {
    /// 等网络 chunk。
    Net,
    /// 写入 BufWriter。
    Write,
    /// BufWriter → 文件（flush）。
    Flush,
    /// fdatasync（合并闸）。
    Sync,
    /// 整个写循环迭代（net+write+flush+其余开销的总和）。
    Loop,
    /// 循环体本身（拿到 chunk 之后的全部处理：写盘/落库/锁等）。
    Body,
}

/// 全局相位耗时累加器（进程级）。
static PHASE: OnceLock<Mutex<PhaseTimers>> = OnceLock::new();

/// 取得全局相位累加器（原子读，随时可用——段未结束时也能看到累计值）。
#[must_use]
pub fn phase_totals() -> PhaseTimers {
    PhaseTimers {
        net_us: PHASE_NET_US.load(Ordering::Relaxed),
        write_us: PHASE_WRITE_US.load(Ordering::Relaxed),
        flush_us: PHASE_FLUSH_US.load(Ordering::Relaxed),
        sync_us: PHASE_SYNC_US.load(Ordering::Relaxed),
        loop_us: PHASE_LOOP_US.load(Ordering::Relaxed),
        body_us: PHASE_BODY_US.load(Ordering::Relaxed),
    }
}

/// 把本段相位耗时并入全局累加器并返回一行摘要。
#[must_use]
pub fn record_phase(local: &PhaseTimers, label: &str) -> String {
    if !enabled() {
        return String::new();
    }
    {
        let mut g = PHASE
            .get_or_init(|| Mutex::new(PhaseTimers::default()))
            .lock()
            .unwrap();
        local.merge(&mut g);
    }
    let line = local.format(label);
    log_info!("{line}");
    record_event(line.clone());
    line
}

/// 进程内统一的单调时间轴起点（首次调用时确定）。
static T0: OnceLock<Instant> = OnceLock::new();

/// 当前时刻相对时间轴起点的毫秒数（跨线程一致）。
#[must_use]
pub fn now_ms() -> u64 {
    let t0 = T0.get_or_init(Instant::now);
    t0.elapsed().as_millis() as u64
}

/// 记录一次【段派工】事件（worker 领到一段）。
pub fn record_assign(seg_index: i32, start: i64, end: i64, alive: usize, node: &str) {
    if !enabled() {
        return;
    }
    let line = format!(
        "[dl-perf] t={}ms assign seg={} range=[{},{}] worker={} node={}",
        now_ms(),
        seg_index,
        start,
        end,
        alive,
        node
    );
    log_info!("{line}");
    record_event(line);
}

/// 记录一次【段完成】事件。
pub fn record_done(seg_index: i32, bytes: i64, alive: usize) {
    if !enabled() {
        return;
    }
    let line = format!(
        "[dl-perf] t={}ms done seg={} bytes={} alive={}",
        now_ms(),
        seg_index,
        bytes,
        alive
    );
    log_info!("{line}");
    record_event(line);
}

/// 记录一次探测事件（集中收集，便于测试与后续扩展）。
static EVENTS: OnceLock<Mutex<Vec<String>>> = OnceLock::new();

/// 追加一条事件（仅探针开启时）。
pub fn record_event(line: String) {
    if !enabled() {
        return;
    }
    if let Ok(mut ev) = EVENTS.get_or_init(|| Mutex::new(Vec::new())).lock()
        && ev.len() < 4096
    {
        ev.push(line);
    }
}

/// 取出已记录的事件（测试用）。
#[must_use]
pub fn events() -> Vec<String> {
    EVENTS
        .get()
        .map(|e| e.lock().map(|v| v.clone()).unwrap_or_default())
        .unwrap_or_default()
}
