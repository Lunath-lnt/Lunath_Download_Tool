//! 内置下载加速器 —— 多线程动态分段下载（IDM 式）。
//!
//! 核心引擎为 `nx-dl-engine` crate。本模块是宿主驱动层：探测 → 分段规划 →`r`n//! 协调器下载 → 单流回退 → 落盘改名，经 Tauri 命令与事件向前端暴露。
//!
//! 状态码语义（对齐上游）：0=等待 1=下载中 2=暂停 3=完成 4=错误 5=准备中。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};
use tokio_util::sync::CancellationToken;

use nx_dl_engine::cdn::NodePool;
use nx_dl_engine::db::Db;
use nx_dl_engine::downloader::{
    build_client, dedup_filename, resolve_file_info, DownloadError, ProgressUpdate, RequestSpec,
    TEMP_EXT,
};
use nx_dl_engine::events::{EngineEvent, EventSink};
use nx_dl_engine::proxy_config::ProxyConfig;
use nx_dl_engine::segment_advisor::{advise_static, AdvisorInput};
use nx_dl_engine::segment_coordinator::{
    load_domain_conn_caps, run_coordinated_download, ReportScope,
};
use nx_dl_engine::speed_limiter::SpeedLimiter;

/// 引擎状态目录（域名连接策略学习缓存等持久化位置）。
fn engine_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("LunathDownloadTool")
        .join("accel-engine")
}

/// 状态码（对齐上游）：0=等待 1=下载中 2=暂停 3=完成 4=错误 5=准备中。
const STATUS_PAUSED: i32 = 2;
const STATUS_COMPLETED: i32 = 3;
const STATUS_ERROR: i32 = 4;

// ---------------------------------------------------------------------------
// 任务注册表
// ---------------------------------------------------------------------------

pub struct TaskEntry {
    pub id: String,
    pub url: String,
    pub file_name: String,
    pub save_dir: PathBuf,
    /// 最终落盘路径（不含 .fdownloading 后缀）。
    pub final_path: PathBuf,
    pub temp_path: PathBuf,
    pub total_bytes: AtomicI64,
    pub downloaded_bytes: AtomicI64,
    /// 0=pending 1=downloading 2=paused 3=completed 4=error 5=preparing
    pub status: AtomicI32,
    pub error_message: Mutex<String>,
    /// 创建序号（任务注册表裁剪时用作新旧排序，值仅在同锁访问下读写）
    pub created_seq: u64,
    /// 任务开始时间（用于历史记录的耗时统计）
    pub started_at: Instant,
    /// 用户是否点了「移除任务」：用于把「取消」和「暂停」区分开，
    /// 只有真正的取消才写一条历史记录。
    pub explicit_cancel: AtomicBool,
    cancel: Mutex<CancellationToken>,
    /// 用户已请求暂停。只 cancel 令牌的话，探测阶段发起的暂停会被随后的
    /// spawn_runner（它 swap 出一枚新令牌）静默吞掉——任务照下、状态还是
    /// 「下载中」，用户再点继续就会被拒。这里单独记意图，跨令牌/跨重注册保留。
    pause_requested: AtomicBool,
    /// 本任务当前 runner 代次：每次 spawn_runner 加一。被取代的旧 runner 据此
    /// 作废自己的终态写入，不会把「继续」刚拉起的新任务又改回暂停/失败。
    runner_gen: AtomicI64,
    /// 是否有 runner 正在跑/正在收尾。继续前要等它退出，避免两拨 worker
    /// 同时写同一个临时文件。
    runner_active: AtomicBool,
    /// 是否还在探测准备阶段（占位任务 status=5，还没 spawn runner）。
    /// 这个窗口期内「继续」只需取消暂停意图，由 prepare_and_launch 接着启动。
    preparing: AtomicBool,
}

impl TaskEntry {
    fn swap_token(&self) -> CancellationToken {
        let mut g = self.cancel.lock().unwrap();
        let t = CancellationToken::new();
        *g = t.clone();
        t
    }
    fn token(&self) -> CancellationToken {
        self.cancel.lock().unwrap().clone()
    }
    /// 本 entry 的 runner 代次是否仍是给定的那一代（否则该 runner 已过期）。
    fn is_current(&self, gen: i64) -> bool {
        self.runner_gen.load(Ordering::SeqCst) == gen
    }
    /// 记下「暂停」意图并立刻广播暂停态（不等 worker 收尾）。
    fn mark_paused(&self, app: &AppHandle) {
        self.pause_requested.store(true, Ordering::SeqCst);
        self.status.store(STATUS_PAUSED, Ordering::Relaxed);
        emit_snapshot(app, self, 0, Vec::new());
    }
}

static TASKS: LazyLock<Mutex<HashMap<String, Arc<TaskEntry>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
/// 会话内任务创建序号，用于注册表裁剪时保留最近项
static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
/// 注册表内存里最多保留的终态（完成/错误）条目数，防止长会话内无界增长。
/// 活跃/进行中任务永远保留；超出部分仅从内存移除，历史仍可从持久层恢复。
const MAX_FINISHED_TASKS: usize = 50;
static SPAWN_GEN: AtomicI64 = AtomicI64::new(1);
/// 全局限速器（v1 不限速；后续接设置面板 set_limit 即可生效于所有任务）。
static LIMITER: LazyLock<SpeedLimiter> = LazyLock::new(|| SpeedLimiter::new(0));

fn tasks() -> &'static Mutex<HashMap<String, Arc<TaskEntry>>> {
    &TASKS
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentDto {
    pub index: i32,
    pub start_byte: i64,
    pub end_byte: i64,
    pub downloaded_bytes: i64,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccelTaskSnapshot {
    pub id: String,
    pub url: String,
    pub file_name: String,
    pub save_dir: String,
    pub total_bytes: i64,
    pub downloaded_bytes: i64,
    /// 字节/秒
    pub speed_bps: i64,
    pub status: i32,
    pub error_message: String,
    pub segments: Vec<SegmentDto>,
}

// ---------------------------------------------------------------------------
// 历史下载记录（持久化到客户端数据目录 %LOCALAPPDATA%\LunathDownloadTool\download-history.json）
// ---------------------------------------------------------------------------

/// 历史记录最多保留条数（超出后丢弃最旧的）。
const MAX_HISTORY_ROWS: usize = 200;

/// 历史记录状态：completed=已完成，cancelled=已取消，failed=失败。
pub const HISTORY_STATUS_COMPLETED: &str = "completed";
pub const HISTORY_STATUS_CANCELLED: &str = "cancelled";
pub const HISTORY_STATUS_FAILED: &str = "failed";

/// 一条历史下载记录（序列化给前端，字段 camelCase）。
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadHistoryItem {
    /// 任务 id（文件名）。
    pub id: String,
    /// 文件名。
    pub file_name: String,
    /// 来源 URL。
    pub url: String,
    /// 文件大小（字节；未知时为 0）。
    pub size: i64,
    /// 耗时（秒）。
    pub elapsed_sec: u64,
    /// 完成时间（Unix 毫秒）。
    pub finished_at: i64,
    /// 终态：completed / cancelled / failed。
    pub status: String,
    /// 保存目录（用于「打开所在文件夹」）。
    pub save_dir: String,
}

/// 历史记录文件所在目录：%LOCALAPPDATA%\LunathDownloadTool
fn history_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("LunathDownloadTool")
}

/// 历史记录文件：%LOCALAPPDATA%\LunathDownloadTool\download-history.json
fn history_path() -> PathBuf {
    history_dir().join("download-history.json")
}

/// 当前 Unix 毫秒时间戳。
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 读取全部历史记录。文件缺失或损坏时返回空列表（不 panic）。
fn read_history() -> Vec<DownloadHistoryItem> {
    let Ok(text) = std::fs::read_to_string(history_path()) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<DownloadHistoryItem>>(&text).unwrap_or_default()
}

/// 把一条历史记录并入已有列表：同 id 覆盖，新记录排最前，最多保留 MAX_HISTORY_ROWS 条。
///
/// 抽成纯函数是为了能直接测「去重 / 排序 / 截断」这三件事，
/// 不必真的往磁盘上写。
fn merge_history_item(
    mut rows: Vec<DownloadHistoryItem>,
    item: DownloadHistoryItem,
) -> Vec<DownloadHistoryItem> {
    // 同 id 的记录覆盖（任务重试/重名时不要出现两条一样的）
    rows.retain(|r| r.id != item.id);
    rows.insert(0, item);
    if rows.len() > MAX_HISTORY_ROWS {
        rows.truncate(MAX_HISTORY_ROWS);
    }
    rows
}

/// 把一条历史记录写入磁盘（最新在前，保留最近 MAX_HISTORY_ROWS 条）。
///
/// 写盘失败只记日志，不 panic —— 历史记录是辅助信息，不能因为它把下载流程带崩。
fn write_history_item(item: DownloadHistoryItem) {
    let dir = history_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        log::info!("[accel] 创建历史目录失败，跳过历史记录写入");
        return;
    }
    let rows = merge_history_item(read_history(), item);
    let Ok(text) = serde_json::to_string_pretty(&rows) else {
        return;
    };
    if let Err(e) = std::fs::write(history_path(), text) {
        log::info!("[accel] 写入下载历史失败: {e}");
    }
}

/// 任务结束时记一条历史（完成 / 取消 / 失败都走这里）。
fn record_history(entry: &TaskEntry, status: &str, size: i64) {
    let elapsed = entry.started_at.elapsed().as_secs();
    write_history_item(DownloadHistoryItem {
        id: entry.id.clone(),
        file_name: entry.file_name.clone(),
        url: entry.url.clone(),
        size: size.max(0),
        elapsed_sec: elapsed,
        finished_at: now_ms(),
        status: status.to_string(),
        save_dir: entry.save_dir.to_string_lossy().into_owned(),
    });
}

/// 读取历史记录（按完成时间倒序，最多 limit 条）。
#[tauri::command]
pub async fn accel_history(limit: Option<usize>) -> Vec<DownloadHistoryItem> {
    let mut rows = read_history();
    rows.sort_by(|a, b| b.finished_at.cmp(&a.finished_at));
    match limit {
        Some(n) => rows.into_iter().take(n).collect(),
        None => rows,
    }
}

/// 清空历史记录。
#[tauri::command]
pub async fn accel_history_clear() -> Result<(), String> {
    let dir = history_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = history_path();
    if path.exists() {
        std::fs::remove_file(&path).map_err(|e| format!("清空下载历史失败: {e}"))?;
    }
    Ok(())
}

/// 进度速度平滑时间常数（秒）。
///
/// 用户实测反馈：选 32 线程后界面速度在 40 多到 160 MB/s 之间来回跳，用户要的是「稳」。
/// 原实现是固定 α=0.3 的 EMA（等效时间常数 ≈0.67s），压不住 200ms 上报粒度下的
/// 突发抖动（32 条连接的到达分布本身就不均匀）。改为按实际 dt 计算系数的指数滑动
/// 平均，时间常数 1.5s：真实吞吐发生阶跃时显示值仍在 ~1.5s 内跟上（ETA 不失真），
/// 而 200ms 级的窗口抖动被平均掉。
const SPEED_EMA_TAU_SECS: f64 = 1.5;

/// 按真实经过时间推进速度 EMA（与上报节奏解耦：dt 越大，本帧权重越高）。
/// 首帧（ema 尚未建立）直接取瞬时值，避免从 0 缓慢爬升造成「起步很慢」的观感。
fn speed_ema_step(ema: f64, inst: f64, dt: f64) -> f64 {
    if !inst.is_finite() {
        return ema.max(0.0);
    }
    let inst = inst.max(0.0);
    if ema <= 0.0 || !ema.is_finite() {
        return inst;
    }
    let alpha = (dt / SPEED_EMA_TAU_SECS).clamp(0.0, 1.0);
    ema * (1.0 - alpha) + inst * alpha
}
fn snapshot(entry: &TaskEntry, speed_bps: i64, segments: Vec<SegmentDto>) -> AccelTaskSnapshot {
    AccelTaskSnapshot {
        id: entry.id.clone(),
        url: entry.url.clone(),
        file_name: entry.file_name.clone(),
        save_dir: entry.save_dir.to_string_lossy().into_owned(),
        total_bytes: entry.total_bytes.load(Ordering::Relaxed),
        downloaded_bytes: entry.downloaded_bytes.load(Ordering::Relaxed),
        speed_bps,
        status: entry.status.load(Ordering::Relaxed),
        error_message: entry.error_message.lock().unwrap().clone(),
        segments,
    }
}

// ---------------------------------------------------------------------------
// 事件
// ---------------------------------------------------------------------------

struct TauriSink {
    app: AppHandle,
    task_id: String,
}

impl EventSink for TauriSink {
    fn emit(&self, event: EngineEvent) {
        if let EngineEvent::SegmentSplit {
            parent_index,
            parent_new_end,
            child_index,
            child_start,
            child_end,
            is_proactive,
            total_segments,
            ..
        } = event
        {
            let _ = self.app.emit(
                "accel-segment-split",
                serde_json::json!({
                    "taskId": self.task_id,
                    "parentIndex": parent_index,
                    "parentNewEnd": parent_new_end,
                    "childIndex": child_index,
                    "childStart": child_start,
                    "childEnd": child_end,
                    "isProactive": is_proactive,
                    "totalSegments": total_segments,
                }),
            );
        }
    }
}

const PROGRESS_EVENT: &str = "accel-progress";

// ---------------------------------------------------------------------------
// Tauri 命令
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn accel_start(
    app: AppHandle,
    url: String,
    file_name: Option<String>,
    save_dir: Option<String>,
    max_segments: Option<i32>,
) -> Result<AccelTaskSnapshot, String> {
    accel_start_impl(app, url, file_name, save_dir, max_segments, "app").await
}

/// 实际启动逻辑；source 标记任务来源："app"（界面手动）或 "bridge"（浏览器扩展）。
/// 弹窗策略见 dl_popup：桥接任务自动弹独立下载窗，主窗口保持不动。
pub async fn accel_start_impl(
    app: AppHandle,
    url: String,
    file_name: Option<String>,
    save_dir: Option<String>,
    max_segments: Option<i32>,
    source: &str,
) -> Result<AccelTaskSnapshot, String> {
    let url = crate::url_norm::normalize_url(&url);
    if url.is_empty() {
        return Err("URL 不能为空".into());
    }

    // 保存目录优先级：调用方显式指定 > 应用内「下载位置」设置 > 系统下载目录
    // （同步段就定下来，占位任务立刻有落点；探测挪进异步段不再阻塞弹窗）
    let dir: PathBuf = match save_dir.filter(|s| !s.trim().is_empty()) {
        Some(s) => PathBuf::from(s),
        None => {
            let configured = crate::settings::read_settings_value(&app, "accel_save_dir")
                .and_then(|v| v.as_str().map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty());
            configured
                .map(PathBuf::from)
                .unwrap_or_else(|| dirs::download_dir().unwrap_or_else(std::env::temp_dir))
        }
    };
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| format!("创建目录失败：{e}"))?;

    // 占位文件名：调用方指定 > URL 末段。探测成功后如发现真实文件名不同（Content-Disposition
    // 或重定向路径），异步段里重注册任务。占位名必须先过引擎清洗。
    let url_last = url
        .split(['?', '#']).next().unwrap_or("")
        .rsplit('/')
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    let placeholder_name = Some(file_name.clone().filter(|s| !s.trim().is_empty()))
        .flatten()
        .or(if url_last.is_empty() { None } else { Some(url_last) })
        .unwrap_or_else(|| "download.bin".to_string());
    let placeholder_name = nx_dl_engine::downloader::sanitize_filename(&placeholder_name);
    let avoid_ids: HashSet<String> = tasks()
        .lock()
        .unwrap()
        .keys()
        .map(|k| k.to_lowercase())
        .collect();
    let name = dedup_filename(&dir, &placeholder_name, &HashSet::new(), &avoid_ids, false).await;

    let final_path = dir.join(&name);
    let temp_path = PathBuf::from(format!("{}{}", final_path.display(), TEMP_EXT));

    // 占位任务：status=5 准备中、total=0。弹窗与界面立刻可见，探测在后台跑。
    let entry = Arc::new(TaskEntry {
        id: name.clone(),
        url: url.clone(),
        file_name: name.clone(),
        save_dir: dir,
        final_path,
        temp_path,
        total_bytes: AtomicI64::new(0),
        downloaded_bytes: AtomicI64::new(0),
        status: AtomicI32::new(5),
        error_message: Mutex::new(String::new()),
        created_seq: SEQ.fetch_add(1, Ordering::Relaxed),
        started_at: Instant::now(),
        explicit_cancel: AtomicBool::new(false),
        cancel: Mutex::new(CancellationToken::new()),
        pause_requested: AtomicBool::new(false),
        runner_gen: AtomicI64::new(0),
        runner_active: AtomicBool::new(false),
        preparing: AtomicBool::new(true),
    });
    tasks().lock().unwrap().insert(entry.id.clone(), entry.clone());

    // 下载开始即弹独立下载窗（NDM 式）：占位任务一注册就弹，转圈时间不再挡住弹窗
    crate::dl_popup::show_task_popup(&app, &entry.id, &entry.file_name, &entry.url, source);

    // 异步段：探测 + 规划 + 重注册 + 启动下载。占位任务取消后这里要能感知并退出。
    let spawn_app = app.clone();
    let spawn_entry = entry.clone();
    let spawn_url = url.clone();
    let spawn_source = source.to_string();
    let spawn_segments = max_segments.unwrap_or(0);
    tokio::spawn(async move {
        if let Err(e) = prepare_and_launch(
            spawn_app, spawn_entry, spawn_url, spawn_source, spawn_segments, file_name,
        )
        .await
        {
            log::warn!("[accel] prepare failed: {e}");
        }
    });

    let snap = {
        let map = tasks().lock().unwrap();
        snapshot(map.get(&entry.id).unwrap(), 0, Vec::new())
    };
    Ok(snap)
}

/// 异步准备段：探测（最长 ~20s）→ 磁盘预检 → 真实文件名重注册 → 交给 spawn_runner。
/// 占位任务在探测期间被取消/移除时直接退出，不再复活。
#[allow(clippy::too_many_arguments)]
async fn prepare_and_launch(
    app: AppHandle,
    placeholder: Arc<TaskEntry>,
    url: String,
    source: String,
    max_segments: i32,
    file_name_hint: Option<String>,
) -> Result<(), String> {
    // 探测前先看占位任务是否还活着（用户可能瞬间取消了）
    let alive = tasks().lock().unwrap().contains_key(&placeholder.id);
    if !alive {
        return Err("任务已取消".into());
    }

    let proxy = ProxyConfig {
        mode: nx_dl_engine::proxy_config::ProxyMode::System,
        ..Default::default()
    };
    let client = build_client(&proxy, "").map_err(|e| e.to_string())?;
    let spec = RequestSpec::empty_get();
    let info = match resolve_file_info(&client, &url, &spec).await {
        Ok(i) => i,
        Err(e) => {
            // 探测失败：占位任务转错误态并写历史（界面显示失败原因，可重试）
            let removed = tasks().lock().unwrap().remove(&placeholder.id);
            if let Some(entry) = removed {
                entry.token().cancel();
                entry.status.store(4, Ordering::Relaxed);
                *entry.error_message.lock().unwrap() = format!("探测失败：{e}");
                record_history(&entry, HISTORY_STATUS_FAILED, 0);
                crate::dl_popup::emit_task_removed(&app, &entry.id);
            }
            return Err(format!("探测失败：{e}"));
        }
    };

    // 占位任务在探测期间被取消？
    let alive = tasks().lock().unwrap().contains_key(&placeholder.id);
    if !alive {
        return Err("任务已取消".into());
    }

    // 真实文件名：探测结果优先（服务器 Content-Disposition / 重定向路径），
    // 调用方显式指定 > 探测 > 占位名。一律过引擎清洗。
    let raw_name = file_name_hint
        .filter(|s| !s.trim().is_empty())
        .or(Some(info.file_name.clone()))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| placeholder.file_name.clone());
    let raw_name = nx_dl_engine::downloader::sanitize_filename(&raw_name);

    // 磁盘空间预检（上游 disk_space 同语义：预分配前确认可用空间）
    if info.total_bytes > 0 {
        let needed = info.total_bytes as u64 + 256 * 1024 * 1024;
        if let Some(free) = free_disk_bytes(&placeholder.save_dir) {
            if free < needed {
                let msg = format!(
                    "磁盘空间不足：需要 {}，剩余 {}",
                    format_bytes_cn(info.total_bytes as u64),
                    format_bytes_cn(free)
                );
                let removed = tasks().lock().unwrap().remove(&placeholder.id);
                if let Some(entry) = removed {
                    entry.token().cancel();
                    entry.status.store(4, Ordering::Relaxed);
                    *entry.error_message.lock().unwrap() = msg.clone();
                    record_history(&entry, HISTORY_STATUS_FAILED, 0);
                    crate::dl_popup::emit_task_removed(&app, &entry.id);
                }
                return Err(msg);
            }
        }
    }

    // 真实文件名去重（内存现役 id 全部避开；但排除占位任务自身——否则真实名与
    // 占位名相同时会被去重成 "(1)"，多注册一个任务、多弹一个窗）
    let placeholder_id_lc = placeholder.id.to_lowercase();
    let avoid_ids: HashSet<String> = tasks()
        .lock()
        .unwrap()
        .keys()
        .filter(|k| k.to_lowercase() != placeholder_id_lc)
        .map(|k| k.to_lowercase())
        .collect();
    // 磁盘上已存在的同名文件也避开（finalize 直接改名时才允许覆盖语义由引擎管）
    let name = dedup_filename(&placeholder.save_dir, &raw_name, &HashSet::new(), &avoid_ids, false).await;
    let _ = avoid_ids;

    let final_path = placeholder.save_dir.join(&name);
    let temp_path = PathBuf::from(format!("{}{}", final_path.display(), TEMP_EXT));

    let db = Db::open(&engine_dir()).await.map_err(|e| e.to_string())?;
    load_domain_conn_caps(&db).await;
    if !info.etag.is_empty() || !info.last_modified.is_empty() {
        let _ = db.set_task_validator(&name, &info.etag, &info.last_modified).await;
    }
    let _ = db.set_task_range_verified(&name, info.supports_range).await;
    let _ = db
        .set_task_meta(&name, &url, &placeholder.save_dir.to_string_lossy(), &name)
        .await;

    // 重注册：探测出的真实名与占位名不同时，换 id/路径重建 entry；
    // 相同时复用占位 entry（沿用同一 cancel 令牌与 explicit_cancel 状态）。
    let entry = if name == placeholder.id {
        placeholder.total_bytes.store(info.total_bytes as i64, Ordering::Relaxed);
        placeholder.clone()
    } else {
        let removed = tasks().lock().unwrap().remove(&placeholder.id);
        let keep_explicit_cancel = removed
            .as_ref()
            .map(|e| e.explicit_cancel.load(Ordering::Relaxed))
            .unwrap_or(false);
        let keep_pause_requested = removed
            .as_ref()
            .map(|e| e.pause_requested.load(Ordering::SeqCst))
            .unwrap_or(false);
        let cancelled = removed
            .as_ref()
            .map(|e| e.token().is_cancelled())
            .unwrap_or(false);
        let fresh = Arc::new(TaskEntry {
            id: name.clone(),
            url: url.clone(),
            file_name: name.clone(),
            save_dir: placeholder.save_dir.clone(),
            final_path: final_path.clone(),
            temp_path: temp_path.clone(),
            total_bytes: AtomicI64::new(info.total_bytes as i64),
            downloaded_bytes: AtomicI64::new(0),
            status: AtomicI32::new(5),
            error_message: Mutex::new(String::new()),
            created_seq: SEQ.fetch_add(1, Ordering::Relaxed),
            started_at: Instant::now(),
            explicit_cancel: AtomicBool::new(keep_explicit_cancel),
            cancel: Mutex::new(CancellationToken::new()),
            // 暂停意图必须跟着一起搬到新 entry：否则探测期点的暂停到此为止，
            // 新 entry 会照常下载，用户看到「暂停没反应」，之后再点继续还被拒。
            pause_requested: AtomicBool::new(keep_pause_requested),
            runner_gen: AtomicI64::new(0),
            runner_active: AtomicBool::new(false),
            preparing: AtomicBool::new(true),
        });
        if cancelled {
            fresh.token().cancel();
        }
        tasks().lock().unwrap().insert(fresh.id.clone(), fresh.clone());
        // 占位弹窗的 id 已失效：发移除事件让旧弹窗自关，新 id 会再弹一个
        crate::dl_popup::emit_task_removed(&app, &placeholder.id);
        fresh
    };

    // 准备阶段结束（无论后面是否真的启动 runner）
    placeholder.preparing.store(false, Ordering::SeqCst);
    if entry.id != placeholder.id {
        entry.preparing.store(false, Ordering::SeqCst);
    }

    // 正式任务就绪：弹窗（新 id）+ 启动下载
    crate::dl_popup::show_task_popup(&app, &entry.id, &entry.file_name, &entry.url, &source);

    // 探测期间用户点过暂停：占位任务还停在「已暂停」，此时不能启动下载，
    // 否则暂停被吞（历史 BUG）。分段/元数据都已落库，继续时直接从断点续传。
    if entry.pause_requested.load(Ordering::SeqCst) {
        entry.status.store(STATUS_PAUSED, Ordering::Relaxed);
        emit_snapshot(&app, &entry, 0, Vec::new());
        return Ok(());
    }
    // 双保险：极短时间内「暂停→继续」时，继续走的是恢复分支（preparing 期只清
    // 意图不重启 runner），这里不该再有活跃 runner；真有则让位，避免双写临时文件。
    if entry.runner_active.load(Ordering::SeqCst) {
        return Ok(());
    }
    spawn_runner(app, entry.clone(), client, info, spec, db, max_segments);
    Ok(())
}

/// 暂停任务。三步都要做，缺一不可：
///   1) 记下「用户要暂停」的意图（跨探测阶段/spawn 换令牌保留）；
///   2) 立刻置 status=2 并广播 —— 旧实现只 cancel 令牌，状态要等 worker
///      自己发现取消才写，网络慢/正在重试时用户点了没反应；
///   3) cancel 令牌停 worker（分段进度已在持久层，字节保留、可续传）。
#[tauri::command]
pub async fn accel_pause(app: AppHandle, id: String) -> Result<(), String> {
    let entry = tasks().lock().unwrap().get(&id).cloned();
    let Some(t) = entry else {
        return Err("任务已结束或已被移除，无法暂停".into());
    };
    if t.status.load(Ordering::Relaxed) == STATUS_COMPLETED {
        return Err("任务已完成，无需暂停".into());
    }
    t.mark_paused(&app);
    set_paused_flag(&app, &id, true);
    t.token().cancel();
    Ok(())
}

#[tauri::command]
pub async fn accel_resume(app: AppHandle, id: String) -> Result<(), String> {
    // 内存注册表优先；未命中（应用重启后）从 DB 元数据重建
    let entry = {
        let map = tasks().lock().unwrap();
        map.get(&id).cloned()
    };
    let db = Db::open(&engine_dir()).await.map_err(|e| e.to_string())?;

    let entry = match entry {
        Some(entry) => entry,
        None => {
            let Some(total) = db
                .list_unfinished_tasks()
                .await
                .map_err(|e| e.to_string())?
                .into_iter()
                .find(|(tid, ..)| *tid == id)
                .map(|(_, _, _, _, total, _)| total)
            else {
                return Err(format!("任务不存在或已完成: {id}"));
            };
            let (url, save_dir, file_name) = db
                .get_task_meta(&id)
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("任务元数据缺失: {id}"))?;
            let dir = PathBuf::from(&save_dir);
            let final_path = dir.join(&file_name);
            let temp_path = PathBuf::from(format!("{}{}", final_path.display(), TEMP_EXT));
            let entry = Arc::new(TaskEntry {
                id: id.clone(),
                url,
                file_name,
                save_dir: dir,
                final_path,
                temp_path,
                total_bytes: AtomicI64::new(total),
                downloaded_bytes: AtomicI64::new(0),
                status: AtomicI32::new(5),
                error_message: Mutex::new(String::new()),
                created_seq: SEQ.fetch_add(1, Ordering::Relaxed),
                started_at: Instant::now(),
                explicit_cancel: AtomicBool::new(false),
                cancel: Mutex::new(CancellationToken::new()),
                pause_requested: AtomicBool::new(false),
                runner_gen: AtomicI64::new(0),
                runner_active: AtomicBool::new(false),
                preparing: AtomicBool::new(false),
            });
            tasks().lock().unwrap().insert(entry.id.clone(), entry.clone());
            entry
        }
    };

    // 状态门槛：只拒绝「已完成」。暂停/失败/准备中/下载中都允许继续 ——
    // 旧实现要求 status 必须是 2 或 4，而暂停态是 worker 收尾后才写的，
    // 用户手快一点就会被「仅暂停/失败的任务可以继续」这种内部话术挡住（历史 BUG）。
    let status = entry.status.load(Ordering::Relaxed);
    if status == STATUS_COMPLETED {
        return Err("任务已完成，无需继续".into());
    }
    // 已在下载且没被要求暂停：幂等返回，避免叠出第二个 runner。
    if status == 1 && !entry.pause_requested.load(Ordering::SeqCst) {
        return Ok(());
    }
    // 探测准备阶段点的暂停：不重启 runner，交给还在跑的 prepare_and_launch
    // 顺着往下启动（那里会重新检查暂停意图），避免两个 runner 抢同一个临时文件。
    if entry.preparing.load(Ordering::SeqCst) && !entry.runner_active.load(Ordering::SeqCst) {
        entry.pause_requested.store(false, Ordering::SeqCst);
        entry.status.store(5, Ordering::Relaxed);
        emit_snapshot(&app, &entry, 0, Vec::new());
        return Ok(());
    }

    // 从这里开始真的要重启 runner：先清暂停意图
    entry.pause_requested.store(false, Ordering::SeqCst);
    set_paused_flag(&app, &id, false);

    // 旧 runner 可能还在收尾（取消要等下个 chunk 边界）。等它退出再启动，
    // 否则两拨 worker 会同时写同一个临时文件。
    let mut waited_ms = 0u32;
    while entry.runner_active.load(Ordering::SeqCst) && waited_ms < 3000 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        waited_ms += 50;
    }
    if entry.runner_active.load(Ordering::SeqCst) {
        // 等待期间仍然没退出：把暂停意图放回去，界面保持「已暂停」，用户可再点
        entry.pause_requested.store(true, Ordering::SeqCst);
        return Err("任务正在停止，请稍候再点继续".into());
    }

    let proxy = ProxyConfig {
        mode: nx_dl_engine::proxy_config::ProxyMode::System,
        ..Default::default()
    };
    let client = build_client(&proxy, "").map_err(|e| e.to_string())?;
    let spec = RequestSpec::empty_get();

    let total = entry.total_bytes.load(Ordering::Relaxed);
    let range_verified = db.get_task_range_verified(&id).await.unwrap_or(true);
    let (etag, last_modified) = db.get_task_validator(&id).await.unwrap_or_default();
    let info = nx_dl_engine::downloader::FileInfo {
        file_name: entry.file_name.clone(),
        total_bytes: total,
        supports_range: if total > 0 { range_verified } else { false },
        content_type: String::new(),
        etag,
        last_modified,
        content_encoding_compressed: false,
    };
    entry.status.store(5, Ordering::Relaxed);
    emit_snapshot(&app, &entry, 0, Vec::new());
    spawn_runner(app, entry, client, info, spec, db, 0);
    Ok(())
}

/// 移除任务：退出注册表 + 清持久层分段/元数据 + 延迟删除临时文件。
/// 下载中移除同样生效（先取消令牌，worker 逐 chunk 检查取消后很快退出，
/// 延迟删除避开 Windows 上句柄未释放导致的删除失败）。
#[tauri::command]
pub async fn accel_cancel(app: AppHandle, id: String) -> Result<(), String> {
    let removed = tasks().lock().unwrap().remove(&id);
    match removed {
        Some(entry) => {
            entry.token().cancel();
            entry.status.store(4, Ordering::Relaxed);
            // 标记为「用户主动取消」：worker 的暂停分支据此不写历史记录
            entry.explicit_cancel.store(true, Ordering::Relaxed);
            set_paused_flag(&app, &id, false);
            // 写一条「已取消」历史（写盘失败不影响取消流程）
            let done = entry.downloaded_bytes.load(Ordering::Relaxed);
            record_history(&entry, HISTORY_STATUS_CANCELLED, done);
            // 持久层立即清理：worker 后续的段进度写入因行不存在静默失效
            // （与 epoch 守卫同语义），不会复活已删除任务。
            let _ = remove_state_rows(&entry.id).await;
            let temp = entry.temp_path.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(1500)).await;
                let _ = tokio::fs::remove_file(&temp).await;
            });
            // 任务已移除：通知所有窗口（下载弹窗据此关闭自己）
            crate::dl_popup::emit_task_removed(&app, &id);
            Ok(())
        }
        None => Err(format!("任务不存在: {id}")),
    }
}

#[tauri::command]
pub async fn accel_list() -> Vec<AccelTaskSnapshot> {
    let map = tasks().lock().unwrap();
    map.values()
        .map(|t| snapshot(t, 0, Vec::new()))
        .collect()
}

/// 清除域名连接策略学习缓存（正面 hint + 负面 cap，24h TTL）。
/// 用于服务器行为变化或缓存被历史高并发记录污染后手动复位。
#[tauri::command]
pub async fn accel_clear_learned() -> Result<(), String> {
    let db = Db::open(&engine_dir()).await.map_err(|e| e.to_string())?;
    nx_dl_engine::segment_coordinator::clear_domain_conn_caps(&db);
    Ok(())
}

/// 用系统默认程序打开已下载的文件（ShellExecuteW，与启动安装器同模式）。
#[tauri::command]
pub fn accel_open_file(path: String) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        if !std::path::Path::new(&path).exists() {
            return Err(format!("文件不存在: {path}"));
        }
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        let path_wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let verb: Vec<u16> = "open\0".encode_utf16().collect();
        let hinst = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                path_wide.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        if hinst as isize <= 32 {
            return Err(format!("打开失败（错误码 {}）", hinst as isize));
        }
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = path;
        Err("仅支持 Windows".into())
    }
}

/// 在资源管理器中定位并选中文件（explorer /select）。
#[tauri::command]
pub fn accel_reveal_file(path: String) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        if !std::path::Path::new(&path).exists() {
            return Err(format!("文件不存在: {path}"));
        }
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        use std::os::windows::process::CommandExt;
        std::process::Command::new("explorer.exe")
            .raw_arg(format!("/select,\"{}\"", path))
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("打开目录失败: {e}"))?;
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = path;
        Err("仅支持 Windows".into())
    }
}

/// 下载完成后按设置决定是否关闭主窗口。
///
/// 「下载后不关闭」开着（默认）时什么都不做；
/// 关掉时，等**所有**任务都结束后关主窗口（窗口里还有一个在下的就不关）。
fn maybe_close_main_window_after_download(app: &tauri::AppHandle) {
    // 设置：accel_keep_window_open = true 表示保留主窗口
    let keep_open = crate::settings::read_settings_value(app, "accel_keep_window_open")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    if keep_open {
        return;
    }
    // 还有任务没到终态就不关（终态只有「完成」与「错误」）
    let still_running = tasks()
        .lock()
        .unwrap()
        .values()
        .any(|t| {
            let s = t.status.load(Ordering::Relaxed);
            s != STATUS_COMPLETED && s != STATUS_ERROR
        });
    if still_running {
        return;
    }
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.close();
    }
}

/// 全局限速（字节/秒，0 = 不限速）。Token bucket 对所有并发任务生效。
#[tauri::command]
pub async fn accel_set_speed_limit(limit_bps: u64) -> Result<(), String> {
    LIMITER.set_limit(limit_bps);
    Ok(())
}

/// 读取当前全局限速（bytes/sec；0 = 不限速）。前端设置页用它回显当前值。
#[tauri::command]
pub async fn accel_get_speed_limit() -> u64 {
    LIMITER.limit()
}

/// 重启后扫描可续传任务：DB 有分段行、未完成、临时文件仍在。
#[tauri::command]
pub async fn accel_scan_unfinished() -> Vec<AccelTaskSnapshot> {
    let Ok(db) = Db::open(&engine_dir()).await else {
        return Vec::new();
    };
    let Ok(rows) = db.list_unfinished_tasks().await else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (id, url, save_dir, file_name, total, done) in rows {
        let dir = PathBuf::from(&save_dir);
        let final_path = dir.join(&file_name);
        if final_path.exists() {
            continue;
        }
        let temp_path = PathBuf::from(format!("{}{}", final_path.display(), TEMP_EXT));
        if !temp_path.exists() {
            continue;
        }
        // 注册表里活跃的同名任务以内存态为准
        if tasks().lock().unwrap().contains_key(&id) {
            continue;
        }
        out.push(AccelTaskSnapshot {
            id,
            url,
            file_name,
            save_dir,
            total_bytes: total,
            downloaded_bytes: done,
            speed_bps: 0,
            status: STATUS_PAUSED,
            error_message: String::new(),
            segments: Vec::new(),
        });
    }
    out
}

async fn remove_state_rows(task_id: &str) -> Result<(), String> {
    let db = Db::open(&engine_dir()).await.map_err(|e| e.to_string())?;
    db.delete_segments(task_id).await.map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// 跨重启续传
// ---------------------------------------------------------------------------

/// 记录「用户主动暂停」的任务 id（settings.json 的 `paused_tasks`）。
///
/// 自动续传只跳过这里列出的任务：暂停是用户意图，重启后不该自作主张继续；
/// 崩溃/关机留下的未完成任务则直接接着下（断点续传的"被动"语义）。
fn set_paused_flag<R: tauri::Runtime>(app: &tauri::AppHandle<R>, id: &str, paused: bool) {
    let mut list: Vec<String> = crate::settings::read_settings_value(app, "paused_tasks")
        .and_then(|v| v.as_array().cloned())
        .map(|arr| {
            arr.into_iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let has = list.iter().any(|x| x == id);
    if paused && !has {
        list.push(id.to_string());
    } else if !paused && has {
        list.retain(|x| x != id);
    } else {
        return;
    }
    crate::settings::save_settings_value(
        app,
        "paused_tasks",
        serde_json::json!(list),
    );
}

/// 启动后自动接续上次未完成的下载。
///
/// 触发条件：持久层有分段行 + 临时文件仍在 + 不是用户主动暂停。
/// 这是"被动功能"：没有开关，用户不用先打开下载器页面。
pub async fn auto_resume_unfinished(app: AppHandle) {
    let Ok(db) = Db::open(&engine_dir()).await else {
        return;
    };
    let Ok(rows) = db.list_unfinished_tasks().await else {
        return;
    };
    for (id, _url, save_dir, file_name, total, _done) in rows {
        let final_path = PathBuf::from(&save_dir).join(&file_name);
        if final_path.exists() {
            continue;
        }
        let temp_path = PathBuf::from(format!("{}{}", final_path.display(), TEMP_EXT));
        if !temp_path.exists() {
            continue;
        }
        if tasks().lock().unwrap().contains_key(&id) {
            continue;
        }
        let paused = crate::settings::read_settings_value(&app, "paused_tasks")
            .and_then(|v| v.as_array().cloned())
            .map(|arr| arr.iter().any(|x| x.as_str() == Some(id.as_str())))
            .unwrap_or(false);
        if paused {
            log::info!("[accel] 自动续传跳过（用户暂停过）: {id} total={total}");
            continue;
        }
        match accel_resume(app.clone(), id.clone()).await {
            Ok(()) => log::info!("[accel] 自动续传已启动: {id}"),
            Err(e) => log::info!("[accel] 自动续传失败 {id}: {e}"),
        }
        // 逐个启动，避免开机瞬间同时打满连接
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
}

// ---------------------------------------------------------------------------
// 下载执行
// ---------------------------------------------------------------------------

fn spawn_runner(
    app: AppHandle,
    entry: Arc<TaskEntry>,
    client: nx_dl_engine::reqwest::Client,
    info: nx_dl_engine::downloader::FileInfo,
    spec: RequestSpec,
    db: Db,
    max_segments: i32,
) {
    // 新一代 runner：旧 runner（暂停收尾中的那个）从这一刻起作废，它的终态
    // 写入不再生效，不会把刚「继续」起来的任务又改回暂停/失败。
    let gen = entry.runner_gen.fetch_add(1, Ordering::SeqCst) + 1;
    entry.runner_active.store(true, Ordering::SeqCst);
    // 注意：这里只换令牌，不动 pause_requested —— 探测阶段点的暂停必须能被
    // run_task 在启动前看到（旧实现 swap 掉令牌就再也看不到取消信号了）。
    let token = entry.swap_token();
    tokio::spawn(async move {
        run_task(app, entry.clone(), client, info, spec, db, max_segments, token, gen).await;
        if entry.is_current(gen) {
            entry.runner_active.store(false, Ordering::SeqCst);
        }
    });
}

#[allow(clippy::too_many_arguments)]
async fn run_task(
    app: AppHandle,
    entry: Arc<TaskEntry>,
    client: nx_dl_engine::reqwest::Client,
    info: nx_dl_engine::downloader::FileInfo,
    spec: RequestSpec,
    db: Db,
    max_segments: i32,
    cancel: CancellationToken,
    gen: i64,
) {
    // 启动前先看暂停意图：探测阶段点的暂停会走到这里（此时令牌已被换新），
    // 直接停在「已暂停」，不再启动任何下载。
    if entry.pause_requested.load(Ordering::SeqCst) {
        if entry.is_current(gen) {
            entry.status.store(STATUS_PAUSED, Ordering::Relaxed);
            emit_snapshot(&app, &entry, 0, Vec::new());
        }
        return;
    }
    if !entry.is_current(gen) {
        return;
    }

    let sink = Arc::new(TauriSink {
        app: app.clone(),
        task_id: entry.id.clone(),
    });

    entry.status.store(1, Ordering::Relaxed);
    emit_snapshot(&app, &entry, 0, Vec::new());

    let use_segments = info.supports_range && info.total_bytes > 2 * 1024 * 1024;
    let sink_dyn: Arc<dyn EventSink> = sink.clone();
    let mut result = if use_segments {
        download_multi(
            &app, &entry, &client, &info, &spec, &db, &sink_dyn, &cancel, max_segments,
        )
        .await
    } else {
        let resume = resume_offset(&entry, info.supports_range).await;
        single_stream(
            &app,
            &entry,
            &client,
            &spec,
            &cancel,
            resume,
            if info.etag.is_empty() { &info.last_modified } else { &info.etag },
        )
        .await
    };

    // 任务级瞬态重试（上游 run_download MAX_RETRIES=5/base 2s 的收敛版）：
    // 仅网络类错误（连接失败/IO），Range 硬失败与取消不在此列
    for attempt in 1..=3u32 {
        if !is_transient(&result) || cancel.is_cancelled() || !entry.is_current(gen) {
            break;
        }
        let delay = Duration::from_secs(2u64.saturating_pow(attempt));
        log::info!("[accel] task {} transient error, retry {attempt}/3 in {delay:?}: {:?}", entry.id, result.as_ref().err());
        tokio::time::sleep(delay).await;
        result = if use_segments {
            download_multi(
                &app, &entry, &client, &info, &spec, &db, &sink_dyn, &cancel, max_segments,
            )
            .await
        } else {
            let resume = resume_offset(&entry, info.supports_range).await;
            single_stream(
                &app,
                &entry,
                &client,
                &spec,
                &cancel,
                resume,
                if info.etag.is_empty() { &info.last_modified } else { &info.etag },
            )
            .await
        };
    }

    // 已被新一代 runner 取代（用户点了继续）：旧 runner 一律不许再写状态、
    // 也不许写历史，否则会把新任务改回暂停/失败，界面看起来就是「继续没用」。
    if !entry.is_current(gen) {
        return;
    }

    match result {
        Ok(bytes) => {
            entry
                .downloaded_bytes
                .store(bytes as i64, Ordering::Relaxed);
            // 完整性校验 + 改名落盘
            if info.total_bytes > 0 && bytes != info.total_bytes as u64 {
                let msg = format!("下载不完整：预期 {} 字节，实际 {bytes}", info.total_bytes);
                finish_error(&app, &entry, msg).await;
                return;
            }
            if let Err(e) = finalize_file(&entry.temp_path, &entry.final_path).await {
                finish_error(&app, &entry, format!("落盘失败：{e}")).await;
                return;
            }
            entry.status.store(STATUS_COMPLETED, Ordering::Relaxed);
            let done = entry.total_bytes.load(Ordering::Relaxed);
            entry.downloaded_bytes.store(done.max(bytes as i64), Ordering::Relaxed);
            // 服务器时间写入（上游 use_server_time 语义：保留服务器 mtime）
            if !info.last_modified.is_empty() {
                apply_server_mtime(&entry.final_path, &info.last_modified);
            }
            // 写一条「已完成」历史（写盘失败不影响下载结果）
            set_paused_flag(&app, &entry.id, false);
            record_history(&entry, HISTORY_STATUS_COMPLETED, entry.downloaded_bytes.load(Ordering::Relaxed));
            emit_snapshot(&app, &entry, 0, full_segments(done));
            prune_finished_tasks();
            maybe_close_main_window_after_download(&app);
        }
        Err(err) => {
            if err_is_cancel(&err)
                || cancel.is_cancelled()
            {
                // 暂停：从持久层读回真实分段布局推送前端。
                // 推空数组会让 UI 回退成"整文件单块"，视觉上所有线程合并成一个。
                // 用户主动取消时历史已在 accel_cancel 里写过，这里不重复写；
                // 纯暂停则完全不写历史（任务还在，可继续下载）。
                entry.status.store(2, Ordering::Relaxed);
                let segs = match db.load_segments(&entry.id).await {
                    Ok(rows) => rows,
                    Err(_) => Vec::new(),
                };
                let dtos: Vec<SegmentDto> = segs
                    .into_iter()
                    .map(|s| SegmentDto {
                        index: s.index,
                        start_byte: s.start_byte,
                        end_byte: s.end_byte,
                        downloaded_bytes: s.downloaded_bytes,
                    })
                    .collect();
                emit_snapshot(&app, &entry, 0, dtos);
                return;
            }
            // Range 类硬失败 → 清理后单流重试一次
            if range_fatal(&err) {
                log::info!(
                    "[accel] task {} multi-segment fatal ({err}) → single-stream retry",
                    entry.id
                );
                let _ = tokio::fs::remove_file(&entry.temp_path).await;
                let _ = db.delete_segments(&entry.id).await;
                match single_stream(&app, &entry, &client, &spec, &cancel, 0, "").await {
                    Ok(bytes) => {
                        if info.total_bytes > 0 && bytes != info.total_bytes as u64 {
                            finish_error(
                                &app,
                                &entry,
                                format!("下载不完整：预期 {} 字节，实际 {bytes}", info.total_bytes),
                            )
                            .await;
                            return;
                        }
                        if let Err(e) = finalize_file(&entry.temp_path, &entry.final_path).await {
                            finish_error(&app, &entry, format!("落盘失败：{e}")).await;
                            return;
                        }
                        entry.status.store(STATUS_COMPLETED, Ordering::Relaxed);
                        entry.downloaded_bytes.store(bytes as i64, Ordering::Relaxed);
                        // 写一条「已完成」历史
                        record_history(&entry, HISTORY_STATUS_COMPLETED, bytes as i64);
                        emit_snapshot(&app, &entry, 0, Vec::new());
                        prune_finished_tasks();
                        maybe_close_main_window_after_download(&app);
                        return;
                    }
                    Err(e2) => {
                        finish_error(&app, &entry, format!("{e2}")).await;
                        return;
                    }
                }
            }
            finish_error(&app, &entry, format!("{err}")).await;
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn download_multi(
    app: &AppHandle,
    entry: &Arc<TaskEntry>,
    client: &nx_dl_engine::reqwest::Client,
    info: &nx_dl_engine::downloader::FileInfo,
    spec: &RequestSpec,
    db: &Db,
    sink: &Arc<dyn EventSink>,
    cancel: &CancellationToken,
    max_segments: i32,
) -> Result<u64, DownloadError> {
    /// 自动档（max_segments==0）的推荐连接数天花板。上游 advisor 在
    /// 大文件 + 多核机器上几乎必推 64，对国内风控型服务器过于激进；
    /// 且正面 hint 学习会让后续任务直接以历史峰值起步。实测风控型
    /// 服务器甜点普遍在 2~8，钳到 8 后 ramp 在此区间内自适应探索，
    /// 用户仍可手动锁 16~64（信任其判断）。
    const AUTO_SEGMENT_CEILING: i32 = 32;

    let advice = advise_static(&AdvisorInput {
        total_bytes: info.total_bytes,
        supports_range: info.supports_range,
    });
    let count = if max_segments > 0 {
        advice.segments.min(max_segments)
    } else {
        advice.segments.min(AUTO_SEGMENT_CEILING)
    };
    log::info!(
        "[accel] task {} plan segments={} ({})",
        entry.id,
        count,
        advice.reason
    );

    let nodes = NodePool::single(client.clone());
    let (progress_tx, mut progress_rx) = tokio::sync::mpsc::channel::<ProgressUpdate>(256);

    // 进度泵：协调器 ~200ms 一帧 → 节流转发前端
    let pump_app = app.clone();
    let pump_entry = entry.clone();
    let pump_cancel = cancel.clone();
    let pump = tokio::spawn(async move {
        let mut last_emit = Instant::now() - Duration::from_secs(1);
        let mut last_bytes: i64 = 0;
        let mut last_time = Instant::now();
        let mut speed_ema: f64 = 0.0;
        while let Some(up) = progress_rx.recv().await {
            pump_entry
                .total_bytes
                .store(up.total_bytes, Ordering::Relaxed);
            pump_entry
                .downloaded_bytes
                .store(up.downloaded_bytes, Ordering::Relaxed);
            let now = Instant::now();
            let dt = now.duration_since(last_time).as_secs_f64();
            if up.downloaded_bytes >= last_bytes && dt > 0.05 {
                let inst = (up.downloaded_bytes - last_bytes) as f64 / dt;
                speed_ema = speed_ema_step(speed_ema, inst, dt);
                last_bytes = up.downloaded_bytes;
                last_time = now;
            }
            let status_now = pump_entry.status.load(Ordering::Relaxed);
            let terminal = status_now == 2 || status_now == 3 || status_now == 4;
            if terminal || now.duration_since(last_emit).as_millis() >= 200 {
                last_emit = now;
                let segs: Vec<SegmentDto> = up
                    .segment_details
                    .iter()
                    .flatten()
                    .map(|s| SegmentDto {
                        index: s.index,
                        start_byte: s.start_byte,
                        end_byte: s.end_byte,
                        downloaded_bytes: s.downloaded_bytes,
                    })
                    .collect();
                emit_snapshot(
                    &pump_app,
                    &pump_entry,
                    speed_ema as i64,
                    segs,
                );
            }
            if pump_cancel.is_cancelled() {
                break;
            }
        }
    });

    let gen = SPAWN_GEN.fetch_add(1, Ordering::Relaxed);
    let result = run_coordinated_download(
        &entry.id,
        &entry.url,
        &entry.temp_path,
        info.total_bytes,
        false,
        count,
        nodes,
        db,
        &progress_tx,
        cancel,
        &LIMITER,
        spec,
        sink.as_ref(),
        &info.etag,
        &info.last_modified,
        ReportScope::whole_task(),
        gen,
        false,
        None,
    )
    .await;

    drop(progress_tx);
    let _ = pump.await;
    result.map(|b| b as u64)
}

/// 单流下载（不支持 Range / Range 硬失败时）。
///
/// `resume_from` > 0 时用 `Range: bytes=N-` 断点续传；服务器若忽略 Range 返回 200，
/// 自动截断临时文件从头写，绝不产生"旧字节 + 新全文"的脏文件。
/// `validator`（ETag / Last-Modified）通过 `If-Range` 发送：文件在服务器上变了
/// 就不续传，避免把两个版本拼在一起。
async fn single_stream(
    app: &AppHandle,
    entry: &Arc<TaskEntry>,
    client: &nx_dl_engine::reqwest::Client,
    spec: &RequestSpec,
    cancel: &CancellationToken,
    resume_from: u64,
    validator: &str,
) -> Result<u64, DownloadError> {
    let mut req_spec = spec.clone();
    if resume_from > 0 {
        req_spec
            .extra_headers
            .insert("Range".to_string(), format!("bytes={resume_from}-"));
        if !validator.is_empty() {
            req_spec
                .extra_headers
                .insert("If-Range".to_string(), validator.to_string());
        }
    }
    let resp = nx_dl_engine::downloader::build_request(
        client,
        &entry.url,
        req_spec.method.clone(),
        &req_spec,
    )
    .send()
    .await?;
    if !resp.status().is_success() {
        return Err(DownloadError::Other(format!("HTTP {}", resp.status())));
    }
    // 206 = 服务器接受了续传；200 = 忽略 Range（或文件已变），必须从头写
    let partial = resp.status().as_u16() == 206 && resume_from > 0;
    let start = if partial { resume_from } else { 0 };
    let body_len = resp.content_length().unwrap_or(0);
    let total = if partial { resume_from + body_len } else { body_len };
    entry.total_bytes.store(total as i64, Ordering::Relaxed);
    entry.downloaded_bytes.store(start as i64, Ordering::Relaxed);
    if !partial && resume_from > 0 {
        log::info!(
            "[accel] task {} 服务器忽略 Range（HTTP {}），单流改为从头下载",
            entry.id,
            resp.status()
        );
    }

    // 单流也要走 BufWriter：裸 File 逐 chunk 落盘，网络 chunk 只有十几 KB
    // 时一次高带宽下载就是上万次小写入，磁盘卡顿直接拖慢整体速度。
    let file = tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(!partial)
        .append(partial)
        .open(&entry.temp_path)
        .await?;
    let mut file = tokio::io::BufWriter::with_capacity(2 * 1024 * 1024, file);
    let mut stream = resp.bytes_stream();
    let mut downloaded: u64 = start;
    let mut last_emit = Instant::now() - Duration::from_secs(1);
    let mut last_bytes: u64 = start;
    let mut last_time = Instant::now();
    let mut speed_ema: f64 = 0.0;

    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;
    while let Some(chunk) = stream.next().await {
        if cancel.is_cancelled() {
            return Err(DownloadError::Cancelled);
        }
        let chunk = chunk?;
        file.write_all(&chunk).await?;
        downloaded += chunk.len() as u64;
        entry.downloaded_bytes.store(downloaded as i64, Ordering::Relaxed);

        let now = Instant::now();
        let dt = now.duration_since(last_time).as_secs_f64();
        if dt > 0.05 {
            let inst = (downloaded - last_bytes) as f64 / dt;
            speed_ema = speed_ema_step(speed_ema, inst, dt);
            last_bytes = downloaded;
            last_time = now;
        }
        if now.duration_since(last_emit).as_millis() >= 200 {
            last_emit = now;
            let seg = vec![SegmentDto {
                index: 0,
                start_byte: 0,
                end_byte: total as i64 - 1,
                downloaded_bytes: downloaded as i64,
            }];
            let snap = snapshot(entry, speed_ema as i64, seg);
            let _ = app.emit(PROGRESS_EVENT, &snap);
        }
    }
    file.flush().await?;
    file.get_ref().sync_all().await?;
    Ok(downloaded)
}

fn err_is_cancel(e: &DownloadError) -> bool {
    matches!(e, DownloadError::Cancelled)
}

/// 单流续传起点：只有服务器支持 Range 且临时文件还在时，才从已有字节接着下。
/// 文件大小由文件系统给出，不信任内存计数（崩溃/被杀进程后内存计数已丢）。
async fn resume_offset(entry: &TaskEntry, supports_range: bool) -> u64 {
    if !supports_range {
        return 0;
    }
    tokio::fs::metadata(&entry.temp_path)
        .await
        .map(|m| m.len())
        .unwrap_or(0)
}

/// 网络类瞬态错误（可安全整任务重试，续传接续进度）。
/// Io 不在列：磁盘满/权限/设备错误重试三次还是同一个结果，属无意义重试，
/// 直接按失败结束，让用户看到明确错误。
fn is_transient(result: &Result<u64, DownloadError>) -> bool {
    matches!(
        result,
        Err(DownloadError::Request(_) | DownloadError::CdnNodeFailed(_))
    )
}

/// 磁盘可用空间（Windows GetDiskFreeSpaceExW；其他平台返回 None 跳过预检）。
#[cfg(windows)]
fn free_disk_bytes(path: &std::path::Path) -> Option<u64> {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut free: u64 = 0;
    let ok = unsafe {
        GetDiskFreeSpaceExW(wide.as_ptr(), std::ptr::null_mut(), std::ptr::null_mut(), &mut free)
    };
    if ok != 0 { Some(free) } else { None }
}

#[cfg(not(windows))]
fn free_disk_bytes(_path: &std::path::Path) -> Option<u64> {
    None
}

fn format_bytes_cn(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    format!("{v:.1} {}", UNITS[i])
}

/// 把服务器 Last-Modified 写为文件修改时间（上游 use_server_time 语义）。
fn apply_server_mtime(path: &std::path::Path, last_modified: &str) {
    use chrono::DateTime;
    match DateTime::parse_from_rfc2822(last_modified) {
        Ok(dt) => {
            let ft = filetime::FileTime::from_unix_time(dt.timestamp(), 0);
            if let Err(e) = filetime::set_file_mtime(path, ft) {
                log::info!("[accel] set mtime failed for {}: {e}", path.display());
            }
        }
        Err(e) => log::info!("[accel] parse Last-Modified failed ({last_modified}): {e}"),
    }
}

/// 需要清盘改单流的硬失败类型（与上游语义一致）。
fn range_fatal(e: &DownloadError) -> bool {
    matches!(
        e,
        DownloadError::RangeNotSupported(_)
            | DownloadError::RangeMisaligned(_)
            | DownloadError::VersionChanged(_)
    )
}

async fn finalize_file(temp: &std::path::Path, dest: &std::path::Path) -> std::io::Result<()> {
    if let Ok(f) = tokio::fs::OpenOptions::new().append(true).open(temp).await {
        let _ = f.sync_all().await;
    }
    tokio::fs::rename(temp, dest).await
}

async fn finish_error(app: &AppHandle, entry: &Arc<TaskEntry>, msg: String) {
    *entry.error_message.lock().unwrap() = msg;
    entry.status.store(4, Ordering::Relaxed);
    // 失败也记一条历史，但用户主动取消的已经在 accel_cancel 写过，不重复写
    if !entry.explicit_cancel.load(Ordering::Relaxed) {
        let done = entry.downloaded_bytes.load(Ordering::Relaxed);
        record_history(entry, HISTORY_STATUS_FAILED, done);
    }
    emit_snapshot(app, entry, 0, Vec::new());
    prune_finished_tasks();
}

/// 裁剪注册表里多余的终态（完成/错误）条目，保留最近的 MAX_FINISHED_TASKS 个。
/// 进行中/暂停/准备的条目永远保留；仅移除最旧的已完成/失败项，
/// 历史仍可从持久层恢复，不影响 accel_list 的“最近任务”展示。
fn prune_finished_tasks() {
    let mut map = tasks().lock().unwrap();
    if map.len() <= MAX_FINISHED_TASKS {
        return;
    }
    let excess = map.len() - MAX_FINISHED_TASKS;
    let mut finished: Vec<(u64, String)> = map
        .iter()
        .filter(|(_, e)| {
            let s = e.status.load(Ordering::Relaxed);
            s == STATUS_COMPLETED || s == 4
        })
        .map(|(id, e)| (e.created_seq, id.clone()))
        .collect();
    // 最旧（序号最小）优先移除
    finished.sort_by_key(|(seq, _)| *seq);
    let mut removed = 0usize;
    for (_, id) in finished {
        if removed >= excess {
            break;
        }
        if map.remove(&id).is_some() {
            removed += 1;
        }
    }
}

fn full_segments(total: i64) -> Vec<SegmentDto> {
    vec![SegmentDto {
        index: 0,
        start_byte: 0,
        end_byte: total.saturating_sub(1),
        downloaded_bytes: total,
    }]
}

fn emit_snapshot(app: &AppHandle, entry: &TaskEntry, speed_bps: i64, segments: Vec<SegmentDto>) {
    let snap = snapshot(entry, speed_bps, segments);
    let _ = app.emit(PROGRESS_EVENT, &snap);
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, finished_at: i64) -> DownloadHistoryItem {
        DownloadHistoryItem {
            id: id.to_string(),
            file_name: format!("{id}.bin"),
            url: format!("https://example.com/{id}"),
            size: 1024,
            elapsed_sec: 10,
            finished_at,
            status: HISTORY_STATUS_COMPLETED.to_string(),
            save_dir: "C:\\Users\\me\\Downloads".to_string(),
        }
    }

    #[test]
    fn 新记录排在最前() {
        // 落盘顺序 = 写入顺序（新的插在最前），读取时 accel_history 再按完成时间排序
        let rows = merge_history_item(vec![item("a", 1), item("b", 2)], item("c", 3));
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].id, "c");
        assert_eq!(rows[1].id, "a");
        assert_eq!(rows[2].id, "b");
    }

    #[test]
    fn 同_id_记录覆盖而不是追加两条() {
        let mut old = item("a", 1);
        old.status = HISTORY_STATUS_CANCELLED.to_string();
        let mut fresh = item("a", 9);
        fresh.status = HISTORY_STATUS_COMPLETED.to_string();
        let rows = merge_history_item(vec![old], fresh);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].status, HISTORY_STATUS_COMPLETED);
        assert_eq!(rows[0].finished_at, 9);
    }

    #[test]
    fn 超过上限时截断到最近_200_条() {
        let rows: Vec<DownloadHistoryItem> = (0..MAX_HISTORY_ROWS + 30)
            .map(|i| item(&format!("f{i}"), i as i64))
            .collect();
        // 先确认写入前本来就超过上限
        assert!(rows.len() > MAX_HISTORY_ROWS);
        let merged = merge_history_item(rows, item("new", 9999));
        assert_eq!(merged.len(), MAX_HISTORY_ROWS);
        // 最新的在最前，被丢掉的是末尾最旧的那批（f199 及以后）
        assert_eq!(merged[0].id, "new");
        assert_eq!(merged[MAX_HISTORY_ROWS - 1].id, "f198");
        assert!(!merged.iter().any(|r| r.id == "f199"));
        assert!(!merged.iter().any(|r| r.id == "f229"));
    }

    #[test]
    fn 历史记录能序列化成前端要的字段名() {
        let row = item("x", 42);
        let json = serde_json::to_value(&row).expect("序列化失败");
        // Rust 侧是 snake_case 字段，前端拿到的是 camelCase
        assert_eq!(json["fileName"], "x.bin");
        assert_eq!(json["elapsedSec"], 10);
        assert_eq!(json["finishedAt"], 42);
        assert_eq!(json["saveDir"], "C:\\Users\\me\\Downloads");
        assert_eq!(json["status"], "completed");
    }

    #[test]
    fn 历史记录能反序列化回读() {
        let raw = r#"[
            {"id":"a","fileName":"a.zip","url":"https://x/a.zip","size":10,
             "elapsedSec":3,"finishedAt":100,"status":"completed","saveDir":"C:\\d"}
        ]"#;
        let rows: Vec<DownloadHistoryItem> = serde_json::from_str(raw).expect("反序列化失败");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "a");
        assert_eq!(rows[0].file_name, "a.zip");
        assert_eq!(rows[0].size, 10);
        assert_eq!(rows[0].elapsed_sec, 3);
    }

    #[test]
    fn 磁盘上的历史文件损坏时按空列表处理() {
        // read_history 读的是真实路径；这里只验证解析坏 JSON 的行为
        let bad = "{ not json";
        let parsed: Result<Vec<DownloadHistoryItem>, _> = serde_json::from_str(bad);
        assert!(parsed.is_err());
        // 生产代码用的是 unwrap_or_default，坏文件不会带崩下载流程
        let rows: Vec<DownloadHistoryItem> = parsed.unwrap_or_default();
        assert!(rows.is_empty());
    }
}



