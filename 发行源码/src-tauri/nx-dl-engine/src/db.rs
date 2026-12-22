//! 持久化适配层 —— 上游 SQLite(`sqlx`) `Db` 的 JSON 文件后端等价实现。
//!
//! 与上游的接口契约逐字对齐（方法签名、守卫语义、错误类型），使协调器源码
//! 零改动运行。存储模型：单文件 `accel_state.json`（`config` KV + 每任务的
//! 分段行/validator/range 标记/epoch），每次变更原子落盘（tmp + rename）。
//!
//! 守卫语义对齐上游 SQL：
//! - [`Db::update_segment_progress_bounded`]：epoch 存在性 + `start_byte`
//!   匹配双守卫 + 段长钳制（防旧 spawn 迟到写污染新布局）；
//! - [`Db::update_segments_progress_batch`]：同款守卫 + 单调不回退
//!   （`max(已记录, min(写入值, 段长))`）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Error, Debug)]
pub enum DbError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Other(String),
}

/// 单个分段行 —— 字段与上游 `db::SegmentInfo` 一致。
pub struct SegmentInfo {
    pub index: i32,
    pub start_byte: i64,
    pub end_byte: i64,
    pub downloaded_bytes: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct TaskState {
    #[serde(default)]
    total_bytes: i64,
    #[serde(default)]
    etag: String,
    #[serde(default)]
    last_modified: String,
    /// 缺省 true：与上游「任务不存在/旧库默认视为已验证」一致。
    #[serde(default = "default_true")]
    range_verified: bool,
    #[serde(default)]
    segments_epoch: i64,
    #[serde(default)]
    segments: Vec<SegmentRow>,
    // ── LunathBox 扩展：重启后恢复任务所需的元数据（上游存 tasks 表同款字段）──
    #[serde(default)]
    url: String,
    #[serde(default)]
    save_dir: String,
    #[serde(default)]
    file_name: String,
    /// 浏览器扩展捕获的完整请求规格（方法、Cookie/Referer/额外头与请求体）。
    /// 暂停/继续或重启恢复时必须原样重用，不能退回裸 GET。
    #[serde(default)]
    request_spec: Option<serde_json::Value>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct SegmentRow {
    index: i32,
    start_byte: i64,
    end_byte: i64,
    downloaded_bytes: i64,
}

#[derive(Debug, Serialize, Deserialize, Default)]
struct State {
    #[serde(default)]
    config: HashMap<String, String>,
    #[serde(default)]
    tasks: HashMap<String, TaskState>,
}

/// JSON 后端持久化句柄。Clone 廉价（共享同一内部状态，与上游连接池克隆语义对齐）。
#[derive(Clone)]
pub struct Db {
    inner: Arc<Mutex<DbInner>>,
}

struct DbInner {
    path: PathBuf,
    state: State,
    /// 后台合并写盘器的唤醒/水位信号（见 [`spawn_persist_writer`]）。
    wake: Arc<PersistWake>,
}

/// 后台写盘器的信号量：`dirty_seq` 每次内存变更递增，`flushed_seq` 为最近
/// 一次成功落盘的序号。写盘器只在两者不等时工作，并对突发变更做合并落盘。
struct PersistWake {
    state: Mutex<PersistWakeState>,
    cv: Condvar,
}

struct PersistWakeState {
    dirty_seq: u64,
    flushed_seq: u64,
    failed_attempts: u64,
}

/// 进程级 Db 注册表：同一条 accel_state.json 只允许存在一个内存状态。
///
/// v1.3.1 之前每次 Db::open 都会新建一份独立快照；同一进程里两个任务
/// （或任务 + 设置读取）各自整文件读改写，后落盘者会把前者的分段进度整体
/// 覆盖，还会因为在同一时刻用同一个 accel_state.json.tmp 做 rename 而
/// 直接报 IO 错误 —— 表现为「同 URL 第二次下载 0 字节」。
static DB_REGISTRY: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<DbInner>>>>> = OnceLock::new();
/// 落盘临时文件序号：多实例/多线程同时写也不再抢同一个 tmp 文件名。
static DB_PERSIST_SEQ: AtomicU64 = AtomicU64::new(0);

fn registry() -> &'static Mutex<HashMap<PathBuf, Arc<Mutex<DbInner>>>> {
    DB_REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

impl Db {
    /// 打开（或创建）位于 `dir` 下的状态库。与上游 `Db::open` 同名同形。
    pub async fn open(dir: &Path) -> Result<Self, DbError> {
        let dir = dir.to_path_buf();
        tokio::task::spawn_blocking(move || Self::open_sync(&dir))
            .await
            .map_err(|e| DbError::Other(format!("join error: {e}")))?
    }

    fn open_sync(dir: &Path) -> Result<Self, DbError> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join("accel_state.json");
        // 注册表键用规范路径，避免同一目录的不同写法各打开一份。
        let key = dir
            .canonicalize()
            .unwrap_or_else(|_| dir.to_path_buf())
            .join("accel_state.json");

        // 快路径：已有实例直接克隆 Arc（与上游连接池克隆语义一致）。
        if let Some(inner) = registry()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
        {
            return Ok(Self {
                inner: Arc::clone(inner),
            });
        }

        let state = if path.exists() {
            let raw = std::fs::read_to_string(&path)?;
            serde_json::from_str(&raw)?
        } else {
            State::default()
        };
        let wake = Arc::new(PersistWake {
            state: Mutex::new(PersistWakeState {
                dirty_seq: 0,
                flushed_seq: 0,
                failed_attempts: 0,
            }),
            cv: Condvar::new(),
        });
        let inner = Arc::new(Mutex::new(DbInner {
            path,
            state,
            wake: Arc::clone(&wake),
        }));

        // 双检：读取文件期间可能有别的线程先注册，保留先注册的那份。
        let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = reg.get(&key) {
            return Ok(Self {
                inner: Arc::clone(existing),
            });
        }
        reg.insert(key, Arc::clone(&inner));
        drop(reg);
        // 仅在确认注册了本实例后才启动后台写盘线程（避免失败分支泄漏线程）。
        spawn_persist_writer(Arc::clone(&inner), wake);
        Ok(Self { inner })
    }

    // -----------------------------------------------------------------------
    // Config KV store
    // -----------------------------------------------------------------------

    /// Get a single config value by key.
    pub async fn get_config(&self, key: &str) -> Result<Option<String>, DbError> {
        let db = self.lock();
        Ok(db.state.config.get(key).cloned())
    }

    /// Set a config value (insert or update).
    pub async fn set_config(&self, key: &str, value: &str) -> Result<(), DbError> {
        let mut db = self.lock();
        db.state.config.insert(key.to_string(), value.to_string());
        db.persist()
    }

    /// Delete a config entry by key.
    #[allow(dead_code)]
    pub async fn delete_config(&self, key: &str) -> Result<(), DbError> {
        let mut db = self.lock();
        db.state.config.remove(key);
        db.persist()
    }

    // -----------------------------------------------------------------------
    // Segments
    // -----------------------------------------------------------------------

    /// 全量替换任务分段行（上游为事务内逐条 INSERT；协调器仅在空表新建或
    /// 先 delete 再重建时调用，replace 语义对两种调用模式均安全幂等）。
    pub async fn insert_segments(
        &self,
        task_id: &str,
        segments: &[(i32, i64, i64)],
    ) -> Result<(), DbError> {
        let mut db = self.lock();
        let task = db.task_mut(task_id);
        task.segments = segments
            .iter()
            .map(|(index, start, end)| SegmentRow {
                index: *index,
                start_byte: *start,
                end_byte: *end,
                downloaded_bytes: 0,
            })
            .collect();
        db.persist()
    }

    pub async fn load_segments(&self, task_id: &str) -> Result<Vec<SegmentInfo>, DbError> {
        let db = self.lock();
        Ok(db
            .state
            .tasks
            .get(task_id)
            .map(|t| {
                t.segments
                    .iter()
                    .map(|s| SegmentInfo {
                        index: s.index,
                        start_byte: s.start_byte,
                        end_byte: s.end_byte,
                        downloaded_bytes: s.downloaded_bytes,
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    /// 写入当前 spawn 的段行布局属主令牌。
    pub async fn set_segments_epoch(&self, task_id: &str, epoch: i64) -> Result<(), DbError> {
        let mut db = self.lock();
        db.task_mut(task_id).segments_epoch = epoch;
        db.persist()
    }

    /// worker 侧段进度写入：epoch 存在性 + `start_byte` 匹配双守卫 + 段长钳制。
    /// 任一守卫不过即为 0 行受影响的静默 no-op（对齐上游 UPDATE ... WHERE）。
    pub async fn update_segment_progress_bounded(
        &self,
        task_id: &str,
        segment_index: i32,
        downloaded_bytes: i64,
        start_byte: i64,
        epoch: i64,
    ) -> Result<(), DbError> {
        let mut db = self.lock();
        let Some(task) = db.state.tasks.get_mut(task_id) else {
            return Ok(());
        };
        if task.segments_epoch != epoch {
            return Ok(());
        }
        if let Some(seg) = task.segments.iter_mut().find(|s| s.index == segment_index) {
            if seg.start_byte != start_byte {
                return Ok(());
            }
            let cap = seg.end_byte - seg.start_byte + 1;
            seg.downloaded_bytes = downloaded_bytes.min(cap);
        }
        db.persist()
    }

    /// 批量段进度写入：逐行复用 bounded 守卫 + 单调不回退。
    /// `rows` 为 `(segment_index, downloaded_bytes, start_byte)`；空切片 no-op。
    pub(crate) async fn update_segments_progress_batch(
        &self,
        task_id: &str,
        epoch: i64,
        rows: &[(i32, i64, i64)],
    ) -> Result<(), DbError> {
        if rows.is_empty() {
            return Ok(());
        }
        let mut db = self.lock();
        let Some(task) = db.state.tasks.get_mut(task_id) else {
            return Ok(());
        };
        if task.segments_epoch != epoch {
            return Ok(());
        }
        for (seg_idx, dl_bytes, start_byte) in rows {
            if let Some(seg) = task.segments.iter_mut().find(|s| s.index == *seg_idx) {
                if seg.start_byte != *start_byte {
                    continue;
                }
                let capped = (*dl_bytes).min(seg.end_byte - seg.start_byte + 1);
                seg.downloaded_bytes = seg.downloaded_bytes.max(capped);
            }
        }
        db.persist()
    }

    /// Flush final downloaded_bytes for all segments（权威终态覆写，钳制段长）。
    pub async fn flush_segments_progress(
        &self,
        task_id: &str,
        updates: Vec<(i32, i64)>,
    ) -> Result<(), DbError> {
        let mut db = self.lock();
        if let Some(task) = db.state.tasks.get_mut(task_id) {
            for (seg_idx, dl_bytes) in updates {
                if let Some(seg) = task.segments.iter_mut().find(|s| s.index == seg_idx) {
                    seg.downloaded_bytes = dl_bytes.min(seg.end_byte - seg.start_byte + 1);
                }
            }
        }
        db.persist()
    }

    pub async fn delete_segments(&self, task_id: &str) -> Result<(), DbError> {
        let mut db = self.lock();
        if let Some(task) = db.state.tasks.get_mut(task_id) {
            task.segments.clear();
            db.persist()?;
        }
        Ok(())
    }

    /// 彻底移除任务行（取消/完成时使用）；保留其它任务与全局 config。
    pub async fn remove_task(&self, task_id: &str) -> Result<(), DbError> {
        let mut db = self.lock();
        if db.state.tasks.remove(task_id).is_some() {
            db.persist()?;
        }
        Ok(())
    }

    pub async fn reset_segments_progress(&self, task_id: &str) -> Result<(), DbError> {
        let mut db = self.lock();
        if let Some(task) = db.state.tasks.get_mut(task_id) {
            for seg in &mut task.segments {
                seg.downloaded_bytes = 0;
            }
            db.persist()?;
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Task metadata
    // -----------------------------------------------------------------------

    /// 原子 upsert 单段（DELETE + INSERT 等价）。
    pub async fn upsert_segment(
        &self,
        task_id: &str,
        segment_index: i32,
        start_byte: i64,
        end_byte: i64,
        downloaded_bytes: i64,
    ) -> Result<(), DbError> {
        let mut db = self.lock();
        let task = db.task_mut(task_id);
        task.segments.retain(|s| s.index != segment_index);
        task.segments.push(SegmentRow {
            index: segment_index,
            start_byte,
            end_byte,
            downloaded_bytes,
        });
        task.segments.sort_by_key(|s| s.index);
        db.persist()
    }

    /// Atomically persist a segment split: upsert the new child segment **and**
    /// shrink the parent's `end_byte` in a single transaction.
    ///
    /// This prevents the scenario where the process crashes between the two
    /// operations, leaving overlapping byte ranges that `validate_coverage`
    /// would have to reset.
    #[allow(clippy::too_many_arguments)]
    pub async fn persist_split(
        &self,
        task_id: &str,
        child_index: i32,
        child_start: i64,
        child_end: i64,
        child_downloaded: i64,
        parent_index: i32,
        parent_new_end: i64,
    ) -> Result<(), DbError> {
        let mut db = self.lock();
        let Some(task) = db.state.tasks.get_mut(task_id) else {
            return Ok(());
        };
        // 1. Upsert child segment (DELETE + INSERT).
        task.segments.retain(|s| s.index != child_index);
        task.segments.push(SegmentRow {
            index: child_index,
            start_byte: child_start,
            end_byte: child_end,
            downloaded_bytes: child_downloaded,
        });
        // 2. Shrink parent's end_byte.
        if let Some(parent) = task.segments.iter_mut().find(|s| s.index == parent_index) {
            parent.end_byte = parent_new_end;
        }
        task.segments.sort_by_key(|s| s.index);
        db.persist()
    }

    /// 原子持久化【开放式首段合并】：延长父段 `end_byte` 并删除全部被吸收的
    /// Pending 段行，单事务提交（与 `persist_split` 对称——防止崩溃残留
    /// 重叠/缺口区间，否则 resume 时 `validate_coverage` 会整体重置进度）。
    pub async fn persist_merge(
        &self,
        task_id: &str,
        parent_index: i32,
        parent_new_end: i64,
        absorbed: &[i32],
    ) -> Result<(), DbError> {
        let mut db = self.lock();
        let Some(task) = db.state.tasks.get_mut(task_id) else {
            return Ok(());
        };
        if let Some(parent) = task.segments.iter_mut().find(|s| s.index == parent_index) {
            parent.end_byte = parent_new_end;
        }
        task.segments.retain(|s| !absorbed.contains(&s.index));
        db.persist()
    }

    /// Update the total_bytes for a task.
    pub async fn update_task_total_bytes(&self, id: &str, total_bytes: i64) -> Result<(), DbError> {
        let mut db = self.lock();
        db.task_mut(id).total_bytes = total_bytes;
        db.persist()
    }

    /// 记录首次下载 probe 看到的原始版本标识（ETag / Last-Modified）。
    pub async fn set_task_validator(
        &self,
        id: &str,
        etag: &str,
        last_modified: &str,
    ) -> Result<(), DbError> {
        let mut db = self.lock();
        let task = db.task_mut(id);
        task.etag = etag.to_string();
        task.last_modified = last_modified.to_string();
        db.persist()
    }

    /// 读取首次下载记录的原始版本标识，返回 `(orig_etag, orig_last_modified)`。
    #[allow(dead_code)]
    pub async fn get_task_validator(&self, id: &str) -> Result<(String, String), DbError> {
        let db = self.lock();
        match db.state.tasks.get(id) {
            Some(t) => Ok((t.etag.clone(), t.last_modified.clone())),
            None => Ok((String::new(), String::new())),
        }
    }

    /// 设置任务的 Range 能力验证标记。
    pub async fn set_task_range_verified(&self, id: &str, verified: bool) -> Result<(), DbError> {
        let mut db = self.lock();
        db.task_mut(id).range_verified = verified;
        db.persist()
    }

    /// 保存任务元数据（URL/目录/文件名）——断电续传的恢复依据。
    pub async fn set_task_meta(
        &self,
        id: &str,
        url: &str,
        save_dir: &str,
        file_name: &str,
    ) -> Result<(), DbError> {
        let mut db = self.lock();
        let task = db.task_mut(id);
        task.url = url.to_string();
        task.save_dir = save_dir.to_string();
        task.file_name = file_name.to_string();
        db.persist()
    }

    /// 读取任务元数据。任务不存在返回 None。
    #[allow(dead_code)]
    pub async fn get_task_meta(
        &self,
        id: &str,
    ) -> Result<Option<(String, String, String)>, DbError> {
        let db = self.lock();
        Ok(db
            .state
            .tasks
            .get(id)
            .map(|t| (t.url.clone(), t.save_dir.clone(), t.file_name.clone())))
    }

    /// 保存任务原始请求规格（由宿主层序列化；数据库层不解释字段，避免凭据进入日志）。
    pub async fn set_task_request(
        &self,
        id: &str,
        request_spec: serde_json::Value,
    ) -> Result<(), DbError> {
        let mut db = self.lock();
        db.task_mut(id).request_spec = Some(request_spec);
        db.persist()
    }

    /// 读取任务原始请求规格。旧库没有该字段时返回 None，由调用方安全回退到空 GET。
    pub async fn get_task_request(
        &self,
        id: &str,
    ) -> Result<Option<serde_json::Value>, DbError> {
        let db = self.lock();
        Ok(db
            .state
            .tasks
            .get(id)
            .and_then(|t| t.request_spec.clone()))
    }

    /// 清空历史记录时移除已完成任务及无分段行的终态残留，保留未完成任务供续传。
    /// 返回移除的任务数。
    pub async fn clear_completed_tasks(&self) -> Result<usize, DbError> {
        let mut db = self.lock();
        let before = db.state.tasks.len();
        db.state.tasks.retain(|_, task| {
            if task.segments.is_empty() {
                return false;
            }
            task.segments.iter().any(|seg| {
                let len = seg.end_byte.saturating_sub(seg.start_byte).saturating_add(1);
                seg.downloaded_bytes < len
            })
        });
        let removed = before.saturating_sub(db.state.tasks.len());
        if removed > 0 {
            db.persist()?;
        }
        Ok(removed)
    }

    /// 列出所有含分段行且未完成的任务（供重启后扫描可续传任务）。
    /// 返回 `(task_id, url, save_dir, file_name, total_bytes, downloaded_bytes)`。
    pub async fn list_unfinished_tasks(
        &self,
    ) -> Result<Vec<(String, String, String, String, i64, i64)>, DbError> {
        let db = self.lock();
        let mut out = Vec::new();
        for (id, t) in &db.state.tasks {
            if t.segments.is_empty() || t.url.is_empty() {
                continue;
            }
            let total_len = |s: &SegmentRow| s.end_byte - s.start_byte + 1;
            let done: i64 = t
                .segments
                .iter()
                .map(|s| s.downloaded_bytes.min(total_len(s)).max(0))
                .sum();
            let complete = t
                .segments
                .iter()
                .all(|s| s.downloaded_bytes >= total_len(s));
            if complete {
                continue;
            }
            out.push((
                id.clone(),
                t.url.clone(),
                t.save_dir.clone(),
                t.file_name.clone(),
                t.total_bytes,
                done,
            ));
        }
        Ok(out)
    }

    /// 读取任务的 Range 能力验证标记。任务不存在视为已验证（true）。
    #[allow(dead_code)]
    pub async fn get_task_range_verified(&self, id: &str) -> Result<bool, DbError> {
        let db = self.lock();
        Ok(db
            .state
            .tasks
            .get(id)
            .map(|t| t.range_verified)
            .unwrap_or(true))
    }

    // -----------------------------------------------------------------------

    /// 落盘屏障：等待后台写盘器把调用时刻之前的所有内存变更原子写入磁盘。
    /// 用于暂停/取消收尾、任务完成收尾等必须保证持久性的关键点；下载热路径
    /// 不调用它（热路径只做非阻塞的标记）。
    pub async fn flush_pending(&self) {
        let wake = match self.inner.lock() {
            Ok(g) => Arc::clone(&g.wake),
            Err(poisoned) => Arc::clone(&poisoned.into_inner().wake),
        };
        let _ = tokio::task::spawn_blocking(move || {
            let mut w = wake.state.lock().unwrap_or_else(|e| e.into_inner());
            let target = w.dirty_seq;
            while w.flushed_seq < target {
                w = wake.cv.wait(w).unwrap_or_else(|e| e.into_inner());
            }
        })
        .await;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, DbInner> {
        match self.inner.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

impl DbInner {
    fn task_mut(&mut self, task_id: &str) -> &mut TaskState {
        self.state.tasks.entry(task_id.to_string()).or_default()
    }

    /// 标记状态已变更并唤醒后台写盘线程（**不再在调用线程做文件 I/O**）。
    ///
    /// 旧实现持 Db 锁在调用线程同步执行 `std::fs::write(tmp) + ReplaceFileW`：
    /// 在 Windows 上 ReplaceFileW 实测可被磁盘写回/杀软拖到 0.3–14 s，而调用
    /// 方多为协调器事件循环（每次拆分 Done 都写一次），一旦卡住整条下载流即
    /// 冻结（"突然卡死、速度骤降"）。现在调用线程只增加脏序号并 notify，
    /// 由专用写盘线程合并突发变更后原子落盘；需要落盘屏障的收尾路径调用
    /// [`Db::flush_pending`]。
    fn persist(&self) -> Result<(), DbError> {
        let mut w = self.wake.state.lock().unwrap_or_else(|e| e.into_inner());
        w.dirty_seq = w.dirty_seq.wrapping_add(1);
        self.wake.cv.notify_all();
        Ok(())
    }
}

/// 启动后台写盘线程：等待脏信号 → 合并窗口（120ms 内的多次变更只落盘最新
/// 快照）→ 序列化快照（持锁极短）→ 锁外写 tmp + 原子替换。失败按 200ms
/// 退避重试，不丢脏标记。
fn spawn_persist_writer(inner: Arc<Mutex<DbInner>>, wake: Arc<PersistWake>) {
    let spawn_res = std::thread::Builder::new()
        .name("ldt-db-writer".to_string())
        .spawn(move || persist_writer_loop(inner, wake));
    if let Err(e) = spawn_res {
        crate::logger::log_info!("[db] 后台写盘线程启动失败: {e}");
    }
}

fn persist_writer_loop(inner: Arc<Mutex<DbInner>>, wake: Arc<PersistWake>) {
    const COALESCE_MS: u64 = 120;
    loop {
        {
            let mut w = wake.state.lock().unwrap_or_else(|e| e.into_inner());
            while w.dirty_seq == w.flushed_seq {
                w = wake.cv.wait(w).unwrap_or_else(|e| e.into_inner());
            }
        }
        std::thread::sleep(Duration::from_millis(COALESCE_MS));
        let (seq, path, json_res) = {
            let g = inner.lock().unwrap_or_else(|e| e.into_inner());
            let seq = wake
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .dirty_seq;
            (seq, g.path.clone(), serde_json::to_vec_pretty(&g.state))
        };
        let json = match json_res {
            Ok(v) => v,
            Err(e) => {
                crate::logger::log_info!("[db] persist serialize failed: {e}");
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
        };
        let t0 = Instant::now();
        let len = json.len();
        let pseq = DB_PERSIST_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("json.{}.{}.tmp", std::process::id(), pseq));
        let res = std::fs::write(&tmp, json)
            .map_err(DbError::Io)
            .and_then(|_| replace_atomic(&tmp, &path).map_err(DbError::Io));
        match res {
            Ok(()) => {
                let mut w = wake.state.lock().unwrap_or_else(|e| e.into_inner());
                if seq > w.flushed_seq {
                    w.flushed_seq = seq;
                }
                w.failed_attempts = 0;
                wake.cv.notify_all();
                let total_ms = t0.elapsed().as_millis();
                if total_ms >= 150 {
                    crate::logger::log_info!(
                        "[db] persist slow (bg): total={}ms bytes={}",
                        total_ms,
                        len
                    );
                }
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                let mut w = wake.state.lock().unwrap_or_else(|e| e.into_inner());
                w.failed_attempts += 1;
                let n = w.failed_attempts;
                if n <= 3 || n % 20 == 0 {
                    crate::logger::log_info!("[db] persist failed (attempt {}): {}", n, e);
                }
                drop(w);
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
}

fn replace_atomic(temp: &Path, target: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        if target.exists() {
            use std::os::windows::ffi::OsStrExt;
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn ReplaceFileW(
                    replaced: *const u16,
                    replacement: *const u16,
                    backup: *const u16,
                    flags: u32,
                    exclude: *mut std::ffi::c_void,
                    reserved: *mut std::ffi::c_void,
                ) -> i32;
            }
            let replaced: Vec<u16> = target
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let replacement: Vec<u16> = temp
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let ok = unsafe {
                ReplaceFileW(
                    replaced.as_ptr(),
                    replacement.as_ptr(),
                    std::ptr::null(),
                    0,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(std::io::Error::last_os_error());
            }
            return Ok(());
        }
    }
    std::fs::rename(temp, target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "nx-db-{name}-{}-{nanos}",
            std::process::id()
        ))
    }

    #[tokio::test]
    async fn repeated_persist_overwrites_atomically_and_roundtrips_request() {
        let dir = temp_dir("persist");
        let db = Db::open(&dir).await.unwrap();
        db.set_task_meta("a", "https://example.test/a", r"C:\tmp", "a.bin")
            .await
            .unwrap();
        db.set_task_request("a", serde_json::json!({"dpapi": "ciphertext"}))
            .await
            .unwrap();
        db.set_task_validator("a", "etag", "last-modified")
            .await
            .unwrap();
        assert_eq!(
            db.get_task_request("a").await.unwrap(),
            Some(serde_json::json!({"dpapi": "ciphertext"}))
        );
        assert_eq!(
            db.get_task_meta("a").await.unwrap().unwrap().2,
            "a.bin".to_string()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn clear_completed_keeps_unfinished_resume_state() {
        let dir = temp_dir("clear");
        let db = Db::open(&dir).await.unwrap();
        db.set_task_meta("done", "https://example.test/done", r"C:\tmp", "done.bin")
            .await
            .unwrap();
        db.insert_segments("done", &[(0, 0, 99)]).await.unwrap();
        db.flush_segments_progress("done", vec![(0, 100)])
            .await
            .unwrap();
        db.set_task_meta("open", "https://example.test/open", r"C:\tmp", "open.bin")
            .await
            .unwrap();
        db.insert_segments("open", &[(0, 0, 99)]).await.unwrap();
        db.flush_segments_progress("open", vec![(0, 40)])
            .await
            .unwrap();
        assert_eq!(db.clear_completed_tasks().await.unwrap(), 1);
        assert!(db.get_task_meta("done").await.unwrap().is_none());
        assert_eq!(db.list_unfinished_tasks().await.unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }
}
