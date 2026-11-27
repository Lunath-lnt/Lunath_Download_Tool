//! 内置下载加速器 —— 多线程动态分段下载（IDM 式）。
//!
//! 核心引擎为 `nx-dl-engine` crate。本模块是宿主驱动层：探测 → 分段规划 →`r`n//! 协调器下载 → 单流回退 → 落盘改名，经 Tauri 命令与事件向前端暴露。
//!
//! 状态码语义（对齐上游）：0=等待 1=下载中 2=暂停 3=完成 4=错误 5=准备中。

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, Once};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::window::{ProgressBarState, ProgressBarStatus};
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

/// 每个任务新建一个 HTTP 客户端（连接池随任务结束释放）。
///
/// 旧实现是进程级共享客户端，想复用“已证明快”的连接；但站点会按连接做
/// 限速/配额，上一个任务跑完后这些连接本身已经处于被限速状态，下一个任务
/// 接着用就能把 156 MB/s 直接拖到 30~40 MB/s（实测同进程第二个任务必掉、
/// 重启进程后同配置立刻恢复 156.6）。每个任务独立连接池后，任务内仍复用
/// 连接（48 段/24 worker 不重复握手），任务之间不再互相污染。
fn shared_client() -> Result<nx_dl_engine::reqwest::Client, String> {
    let proxy = ProxyConfig {
        mode: nx_dl_engine::proxy_config::ProxyMode::System,
        ..Default::default()
    };
    build_client(&proxy, "").map_err(|e| e.to_string())
}

/// 引擎状态目录（域名连接策略学习缓存等持久化位置）。
fn engine_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("LunathDownloadTool")
        .join("accel-engine")
}

/// 下载目录的解析规则：应用内「下载位置」设置 > 系统下载目录。
/// 任务启动与功能自检共用同一套规则，自检通过的目录就是任务真正落盘的目录。
pub fn resolve_download_dir(app: &AppHandle) -> PathBuf {
    let configured = crate::settings::read_settings_value(app, "accel_save_dir")
        .and_then(|v| v.as_str().map(|s| s.trim().to_string()))
        .filter(|s| !s.is_empty());
    configured
        .map(PathBuf::from)
        .unwrap_or_else(|| dirs::download_dir().unwrap_or_else(std::env::temp_dir))
}

/// 功能自检：引擎数据库能否打开并读出未完成任务列表。
pub async fn engine_db_check() -> Result<String, String> {
    let dir = engine_dir();
    let db = Db::open(&dir).await.map_err(|e| e.to_string())?;
    let rows = db
        .list_unfinished_tasks()
        .await
        .map_err(|e| e.to_string())?;
    Ok(format!(
        "下载数据库可读写，未完成任务 {} 条（{}）",
        rows.len(),
        dir.display()
    ))
}

/// 状态码（对齐上游）：0=等待 1=下载中 2=暂停 3=完成 4=错误 5=准备中。
const STATUS_PAUSED: i32 = 2;
const STATUS_COMPLETED: i32 = 3;
const STATUS_ERROR: i32 = 4;
/// 数据已收完，正在 sync/rename 合并落盘（NDM 的“合并中”阶段）。
const STATUS_FINALIZING: i32 = 6;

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
    /// 用户为该任务选定的分段数（0 = 自动）。暂停/继续、探测重注册、重启恢复
    /// 都必须沿用同一个值——旧实现 resume 传 0，任务会从 24 线程变回自动 64，
    /// 正是「设置线程无效」的另一条路径。
    pub max_segments: AtomicI32,
    /// 真实存活 worker（TCP 连接）数，由引擎进度帧每 200ms 回填。
    /// 界面「活跃连接」直接显示它；旧逻辑用「有字节增长的段」推算，动态拆分后
    /// 会把 32 线程显示成 146 线程（用户实测）。
    pub active_conns: AtomicI32,
    /// 本任务实际达到过的最大并发连接数（历史详情「最高分段」用）。
    pub peak_conns: AtomicI32,
    /// 实际传输耗时（毫秒，不含探测/准备；完成帧写入）。
    pub download_elapsed_ms: AtomicI64,
    /// 实际传输字节数（与 download_elapsed_ms 配对，用于准确平均速）。
    pub download_bytes: AtomicI64,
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
/// 限速器补 token 后台任务只允许启动一次。
static LIMITER_REFILL: LazyLock<Once> = LazyLock::new(Once::new);

/// 确保限速器补 token 任务已启动。
///
/// v1.3.0 修复：此前从未调用 `spawn_refill_task()`——限速一旦设为非 0，token
/// 桶永远是 0，所有 worker 在 consume() 上永久等待，任务卡死且无任何错误。
/// 必须在运行时上下文内调用（Tauri 命令或 async 任务里）。
fn ensure_limiter_refill() {
    LIMITER_REFILL.call_once(|| LIMITER.spawn_refill_task());
}

fn tasks() -> &'static Mutex<HashMap<String, Arc<TaskEntry>>> {
    &TASKS
}

/// 文件名去重 + 注册的串行锁：两个任务同时探测同一 URL 时，避免都算出
/// 同一个 "(3)" 后缀（后一个覆盖前一个的注册表项，同 id 两个弹窗）。
static NAME_REG_LOCK: LazyLock<tokio::sync::Mutex<()>> =
    LazyLock::new(|| tokio::sync::Mutex::new(()));

/// 任务是否仍存在于内存注册表（弹窗建窗期间被取消时用于丢弃鬼窗）。
pub fn task_alive(id: &str) -> bool {
    tasks().lock().unwrap().contains_key(id)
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
    /// 真实存活连接数（引擎回填；0 表示未知/尚未开始）。
    /// 前端「活跃连接 ≈N」直接显示本字段，不再从分段增长推算。
    #[serde(default)]
    pub active_conns: i32,
    /// 该任务手选的分段数（0 = 自动）。弹窗用它显示「线程」而不是可能更多的分段数。
    #[serde(default)]
    pub max_segments: i32,
    /// 任务创建序号。取消时带上它，避免旧弹窗/旧卡片误杀同名新任务。
    #[serde(default)]
    pub created_seq: u64,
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
    /// 用户手选/自动档的线程数（0 = 自动）。旧记录缺省为 0。
    #[serde(default)]
    pub max_segments: i32,
    /// 本任务实际达到过的最大并发连接数。旧记录缺省为 0。
    #[serde(default)]
    pub peak_conns: i32,
    /// 实际传输平均速度（bytes/s，不含探测/准备）。旧记录缺省为 0。
    #[serde(default)]
    pub avg_bps: i64,
    /// 实际传输耗时（毫秒，不含探测/准备）。旧记录缺省为 0。
    #[serde(default)]
    pub elapsed_ms: i64,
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

/// 历史文件读-改-写串行锁：两个任务同时完成/取消时不能丢记录。
static HISTORY_WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 把一条历史记录写入磁盘（最新在前，保留最近 MAX_HISTORY_ROWS 条）。
///
/// 写盘失败只记日志，不 panic —— 历史记录是辅助信息，不能因为它把下载流程带崩。
fn write_history_item(item: DownloadHistoryItem) {
    let _guard = HISTORY_WRITE_LOCK.lock().unwrap();
    let dir = history_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        log::info!("[accel] 创建历史目录失败，跳过历史记录写入");
        return;
    }
    let rows = merge_history_item(read_history(), item);
    let Ok(text) = serde_json::to_string_pretty(&rows) else {
        return;
    };
    // 先写临时文件再 rename，避免写一半断电/崩溃留下坏 JSON。
    let target = history_path();
    let tmp = target.with_extension(format!("json.tmp-{}", std::process::id()));
    match std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, &target)) {
        Ok(()) => {}
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            log::info!("[accel] 写入下载历史失败: {e}");
        }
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
        max_segments: entry.max_segments.load(Ordering::Relaxed),
        peak_conns: entry.peak_conns.load(Ordering::Relaxed),
        avg_bps: {
            let ms = entry.download_elapsed_ms.load(Ordering::Relaxed);
            let b = entry.download_bytes.load(Ordering::Relaxed);
            if ms > 0 && b > 0 {
                (b as f64 / (ms as f64 / 1000.0)) as i64
            } else {
                0
            }
        },
        elapsed_ms: {
            let ms = entry.download_elapsed_ms.load(Ordering::Relaxed);
            if ms > 0 {
                ms
            } else {
                entry.started_at.elapsed().as_millis() as i64
            }
        },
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

/// 界面速度的统计窗口（毫秒）。
///
/// 旧实现是时间常数 1.5s 的 EMA：真实吞吐 1 秒就到 157 MB/s，界面却要
/// 4~5 秒才爬到接近值，用户截图里「峰值 142」正是被 EMA 压过的显示值，
/// 于是判定「峰值都达不到 NDM 的平均值」。改成 800ms 滑动窗口后：
/// - 起步第一帧（约 200ms）就能按真实字节差/时间给出接近满速的读数；
/// - 窗口内取平均，仍然能压住 200ms 级的到达抖动，不是瞬时毛刺。
const SPEED_WINDOW_MS: u128 = 1200;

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
        active_conns: entry.active_conns.load(Ordering::Relaxed),
        max_segments: entry.max_segments.load(Ordering::Relaxed),
        created_seq: entry.created_seq,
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
    accel_start_impl(app, url, file_name, save_dir, max_segments, "app", None).await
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
    headers: Option<std::collections::HashMap<String, String>>,
) -> Result<AccelTaskSnapshot, String> {
    // Keep the URL exactly as the browser handed it over. Signed CDN URLs
    // (OSS/S3/UC) include the query string in the signature; normalising or
    // re-encoding it produces SignatureDoesNotMatch. Normalisation is only for
    // the bridge dedup key, never for the actual request URL.
    let url = url.trim().to_string();
    if url.is_empty() {
        return Err("URL 不能为空".into());
    }
    // 每次任务开始把「站点学习」开关同步给引擎：设置可能被外部改写，
    // 引擎里的静态开关不能只依赖启动时那一次赋值。
    crate::settings::apply_site_learning_setting(&app);

    // v1.3.2：同一个链接再点一次就再建一个任务（文件名自动加 (1)/(2) 后缀）。
    // v1.3.1 这里按「同 URL 有活跃/刚结束的任务就复用」处理，本意是挡住两份
    // 扩展的重复投递，但用户隔几秒再点一次下载时拿到的也是旧任务，只把旧窗口
    // 提到前面——用户实测「连续同源请求不接收」「同源不能同时下载」。
    // 重复投递改由桥接层按浏览器下载项 id 去重（见 bridge_server）。

    // 线程档位归一：<=0 视为自动；手选档硬上限 64（引擎 MAX_SEGMENTS）。
    // 快照里显示的 max_segments 必须就是引擎真实使用的上限，不能出现
    // “设置 128 / 显示 128 / 实际 64”这种对不上账的情况。
    let max_segments = max_segments.and_then(|v| if v > 0 { Some(v.min(64)) } else { None });
    ensure_limiter_refill();

    // 保存目录优先级：调用方显式指定 > 应用内「下载位置」设置 > 系统下载目录
    // （同步段就定下来，占位任务立刻有落点；探测挪进异步段不再阻塞弹窗）
    let dir: PathBuf = match save_dir.filter(|s| !s.trim().is_empty()) {
        Some(s) => PathBuf::from(s),
        None => resolve_download_dir(&app),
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
    let name_guard = NAME_REG_LOCK.lock().await;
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
        active_conns: AtomicI32::new(0),
        peak_conns: AtomicI32::new(0),
        download_elapsed_ms: AtomicI64::new(0),
        download_bytes: AtomicI64::new(0),
        max_segments: AtomicI32::new(max_segments.unwrap_or(0)),
    });
    tasks().lock().unwrap().insert(entry.id.clone(), entry.clone());
    drop(name_guard);

    // v1.3.1：弹窗前移到 prepare_and_launch 开头（占位任务一登记就弹），与文件名
    // 探测并行；探测出真实名后由 dl_popup::rebind_task 改标题，不再关掉重开。
    // 这里保持不开窗，命令本身要快速返回，建窗留给异步段。
    let _ = source;

    // 异步段：探测 + 规划 + 重注册 + 启动下载。占位任务取消后这里要能感知并退出。
    let spawn_app = app.clone();
    let spawn_entry = entry.clone();
    let spawn_url = url.clone();
    let spawn_source = source.to_string();
    let spawn_segments = max_segments.unwrap_or(0);
    tokio::spawn(async move {
        if let Err(e) = prepare_and_launch(
            spawn_app,
            spawn_entry,
            spawn_url,
            spawn_source,
            spawn_segments,
            file_name,
            headers,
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
    headers: Option<std::collections::HashMap<String, String>>,
) -> Result<(), String> {
    // 探测前先看占位任务是否还活着（用户可能瞬间取消了）
    let alive = tasks().lock().unwrap().contains_key(&placeholder.id);
    if !alive {
        return Err("任务已取消".into());
    }

    // v1.3.1：占位阶段就弹窗，探测（最长 ~20s，通常 0.2~0.4s）与 WebView 建窗并行。
    // 旧实现等探测拿到真实文件名才 show_task_popup，用户感知 = 建窗耗时 + 探测耗时，
    // 大文件/慢站点上会出现“下载都到一半了窗口才弹出来”。窗口先出现、先显示占位名，
    // 探测结束后只改标题（rebind_task），不再开第二个窗。
    crate::dl_popup::show_task_popup(&app, &placeholder.id, &placeholder.file_name, &url, &source);

    let client = shared_client()?;
    let mut spec = RequestSpec::empty_get();
    if let Some(headers) = headers {
        spec.extra_headers = headers;
    }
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
    // v1.3.1：服务器探测出的真实文件名优先（含后缀），调用方 hint 只做兜底。
    // 旧顺序是 hint 优先——浏览器扩展把 Chrome 的临时名（如 V5.bin）带进来时，
    // 窗口和落盘文件都会用临时名，而不是服务器上的 winsetup_xxx.exe。
    // 用户要求“下载窗口显示真实文件名 + 后缀”，这里以 probe/Content-Disposition
    // 的完整文件名为准；probe 为空时才退回 hint/占位名。
    let raw_name = Some(info.file_name.clone())
        .filter(|s| !s.trim().is_empty())
        .or_else(|| file_name_hint.filter(|s| !s.trim().is_empty()))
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
    let name_guard = NAME_REG_LOCK.lock().await;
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
    // 记住本任务手选的线程数：暂停后继续 / 重启恢复都要沿用同一档位。
    let _ = db
        .set_config(&format!("task_seg:{name}"), &max_segments.to_string())
        .await;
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
            active_conns: AtomicI32::new(0),
            peak_conns: AtomicI32::new(0),
            download_elapsed_ms: AtomicI64::new(0),
            download_bytes: AtomicI64::new(0),
            max_segments: AtomicI32::new(removed.as_ref().map(|e| e.max_segments.load(Ordering::Relaxed)).unwrap_or(0)),
        });
        if cancelled {
            fresh.token().cancel();
        }
        tasks().lock().unwrap().insert(fresh.id.clone(), fresh.clone());
        // 占位弹窗不关不重开：把窗口从旧 id 重绑到新 id，只改标题。
        // 旧实现发 accel-task-removed 让旧窗关闭、再为新 id 弹一个，用户会看到
        // 窗口闪一下/两个窗叠在一起，而且“先出现”的优势也被抵消。
        crate::dl_popup::rebind_task(&app, &placeholder.id, &fresh.id, &fresh.file_name);
        // 桥接去重表里记的还是占位 id：同一下载项再次投递时要能找到这个新任务
        crate::bridge_server::retarget_request(&placeholder.id, &fresh.id);
        fresh
    };
    drop(name_guard);

    // 准备阶段结束（无论后面是否真的启动 runner）
    placeholder.preparing.store(false, Ordering::SeqCst);
    if entry.id != placeholder.id {
        entry.preparing.store(false, Ordering::SeqCst);
    }

    // 弹窗已在占位阶段打开（见函数开头）；这里不能再 show：
    // 用户在探测期间关掉窗口后，任务仍继续下载，重启窗口会让“关闭”看起来没生效。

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
            let Some((total, done)) = db
                .list_unfinished_tasks()
                .await
                .map_err(|e| e.to_string())?
                .into_iter()
                .find(|(tid, ..)| *tid == id)
                .map(|(_, _, _, _, total, done)| (total, done))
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
                // 重启续传的起点必须带上 DB 里已下的字节数，否则进度泵会把
                // 首帧的“累计已下载”当成本次传输量，速度/平均速都会虚高。
                downloaded_bytes: AtomicI64::new(done),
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
                active_conns: AtomicI32::new(0),
                peak_conns: AtomicI32::new(0),
                download_elapsed_ms: AtomicI64::new(0),
                download_bytes: AtomicI64::new(0),
                max_segments: AtomicI32::new(0),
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
    // 旧 runner 的取消检查发生在 chunk 边界，遇到慢连接/写盘阻塞时可能
    // 拖到十几秒。旧实现只等 3s 就报「任务正在停止」，用户连点几次都失败，
    // 看起来就是「继续按钮没用」。这里等到 12s，并把等待过程写日志。
    let mut waited_ms = 0u32;
    while entry.runner_active.load(Ordering::SeqCst) && waited_ms < 12_000 {
        if waited_ms % 1000 == 0 {
            log::info!("[accel] resume 等待旧 runner 收尾: {} waited={}ms", entry.id, waited_ms);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        waited_ms += 50;
    }
    if entry.runner_active.load(Ordering::SeqCst) {
        entry.pause_requested.store(true, Ordering::SeqCst);
        return Err("任务正在停止（旧连接尚未退出），请 5 秒后再点继续".into());
    }
    log::info!("[accel] resume {}: 旧 runner 已退出 waited={}ms", entry.id, waited_ms);

    let client = shared_client()?;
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
    // 沿用任务原定的线程档位：内存态优先，重启后的任务从持久层取回。
    let mem_seg = entry.max_segments.load(Ordering::Relaxed);
    let seg = if mem_seg > 0 {
        mem_seg
    } else {
        db.get_config(&format!("task_seg:{}", entry.id))
            .await
            .ok()
            .flatten()
            .and_then(|v| v.parse::<i32>().ok())
            .filter(|v| *v > 0)
            .unwrap_or(0)
    };
    entry.max_segments.store(seg, Ordering::Relaxed);
    spawn_runner(app, entry, client, info, spec, db, seg);
    Ok(())
}

/// 移除任务：退出注册表 + 清持久层分段/元数据 + 延迟删除临时文件。
/// 下载中移除同样生效（先取消令牌，worker 逐 chunk 检查取消后很快退出，
/// 延迟删除避开 Windows 上句柄未释放导致的删除失败）。
#[tauri::command]
pub async fn accel_cancel(
    app: AppHandle,
    id: String,
    seq: Option<u64>,
) -> Result<(), String> {
    // seq 是前端卡片/弹窗看到的任务创建序号。同名新任务复用 id 时，旧弹窗
    // 迟到的取消不能把新任务删掉；None/0（重启扫描出的旧卡片）保留旧语义。
    let strict_seq = seq.filter(|s| *s > 0);
    let removed = {
        let mut map = tasks().lock().unwrap();
        match strict_seq {
            Some(want) => match map.get(&id) {
                Some(entry) if entry.created_seq == want => map.remove(&id),
                _ => None,
            },
            None => map.remove(&id),
        }
    };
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
            // 先广播移除：界面卡片与下载弹窗必须「立刻消失」。
            // v1.3.0 之前这里 await 完 SQLite 删行才返回，前端又 await 完才删卡片，
            // 实测取消到消失要 1 秒以上（用户投诉）。DB 清理与临时文件删除
            // 都不是用户可见路径，挪到后台任务里做。
            crate::dl_popup::emit_task_removed(&app, &id);
            tokio::spawn(async move {
                // 同名新任务已经接手（同一 id 指向新 entry）：绝不能删它刚写入
                // 的 DB 行或临时文件。
                if tasks().lock().unwrap().contains_key(&entry.id) {
                    return;
                }
                // 持久层清理：worker 后续的段进度写入因行不存在静默失效
                // （与 epoch 守卫同语义），不会复活已删除任务。
                let _ = remove_state_rows(&entry.id).await;
                // 临时文件可能还被 worker 的写句柄占着：重试到 6 秒，
                // 避免取消后残留 .fdownloading（Windows 删除会失败）。
                let temp = entry.temp_path.clone();
                for _ in 0..20 {
                    if tasks().lock().unwrap().contains_key(&entry.id) {
                        break;
                    }
                    match tokio::fs::remove_file(&temp).await {
                        Ok(()) => break,
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                        Err(_) => tokio::time::sleep(Duration::from_millis(300)).await,
                    }
                }
            });
            Ok(())
        }
        // 取消是幂等操作：重复取消（弹窗自动关闭时再次触发）不应报「任务不存在」。
        // seq 明确不匹配时说明卡片/弹窗已过期：绝不能再广播 remove（那会关掉
        // 同名新任务的窗口/卡片）；只有旧式无 seq 调用才补一次移除事件。
        None => {
            if strict_seq.is_none() {
                crate::dl_popup::emit_task_removed(&app, &id);
            }
            Ok(())
        },
    }
}

/// 按 id 取任务快照（桥接层去重命中后把已有任务回传给扩展）。
pub fn snapshot_by_id(id: &str) -> Option<AccelTaskSnapshot> {
    tasks().lock().unwrap().get(id).map(|e| snapshot(e, 0, Vec::new()))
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

/// 全局限速（字节/秒，0 = 不限速）。Token bucket 对所有并发任务生效。
#[tauri::command]
pub async fn accel_set_speed_limit(limit_bps: u64) -> Result<(), String> {
    ensure_limiter_refill();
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
            active_conns: 0,
            max_segments: 0,
            created_seq: 0,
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
    if let Err(e) = crate::settings::save_settings_value(
        app,
        "paused_tasks",
        serde_json::json!(list),
    ) {
        log::warn!("[accel] 保存任务暂停状态失败: task={id} paused={paused} error={e}");
    }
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

/// 注册表里当前 id 对应的还是不是这个 Arc（被取消/被同名新任务取代时 false）。
fn registry_owns(entry: &Arc<TaskEntry>) -> bool {
    tasks()
        .lock()
        .unwrap()
        .get(&entry.id)
        .map(|e| std::sync::Arc::ptr_eq(e, entry))
        .unwrap_or(false)
}

fn spawn_runner(
    app: AppHandle,
    entry: Arc<TaskEntry>,
    client: nx_dl_engine::reqwest::Client,
    info: nx_dl_engine::downloader::FileInfo,
    spec: RequestSpec,
    db: Db,
    max_segments: i32,
) {
    // 探测/继续期间任务可能已经被取消并从注册表移除；此时绝不能再起 runner，
    // 否则卡片消失了文件还在后台下，甚至写出 completed 历史。
    if !registry_owns(&entry) {
        log::info!("[accel] spawn skipped (task removed): {}", entry.id);
        return;
    }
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
    // 被取消（移出注册表）或取消令牌已触发：不要在界面上再点亮“下载中”。
    if entry.explicit_cancel.load(Ordering::Relaxed)
        || cancel.is_cancelled()
        || !registry_owns(&entry)
    {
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
    if entry.explicit_cancel.load(Ordering::Relaxed) || !registry_owns(&entry) {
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
            // 数据已收完，进入合并/落盘阶段：先把状态推给界面，避免
            // 用户看到 100% 但速度 0、以为卡死（NDM 有合并进度条）。
            entry.status.store(STATUS_FINALIZING, Ordering::Relaxed);
            emit_snapshot(&app, &entry, 0, Vec::new());
            let finalize_started = Instant::now();
            if let Err(e) = finalize_file(&entry.temp_path, &entry.final_path).await {
                finish_error(&app, &entry, format!("落盘失败：{e}")).await;
                return;
            }
            log::info!(
                "[accel] task {} finalize (sync+rename) took {:.2}s",
                entry.id,
                finalize_started.elapsed().as_secs_f64()
            );
            // 取消恰好撞上收尾：不能写 completed 历史，也不能把文件留给用户。
            // 只有确认没有同名新任务时才删 final，避免误删新任务的落盘文件。
            if entry.explicit_cancel.load(Ordering::Relaxed) || !registry_owns(&entry) {
                let has_new = tasks().lock().unwrap().contains_key(&entry.id);
                if !has_new {
                    let _ = tokio::fs::remove_file(&entry.final_path).await;
                }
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
                        if entry.explicit_cancel.load(Ordering::Relaxed) || !registry_owns(&entry) {
                            return;
                        }
                        if let Err(e) = finalize_file(&entry.temp_path, &entry.final_path).await {
                            finish_error(&app, &entry, format!("落盘失败：{e}")).await;
                            return;
                        }
                        if entry.explicit_cancel.load(Ordering::Relaxed) || !registry_owns(&entry) {
                            let has_new = tasks().lock().unwrap().contains_key(&entry.id);
                            if !has_new {
                                let _ = tokio::fs::remove_file(&entry.final_path).await;
                            }
                            return;
                        }
                        entry.status.store(STATUS_COMPLETED, Ordering::Relaxed);
                        entry.downloaded_bytes.store(bytes as i64, Ordering::Relaxed);
                        // 写一条「已完成」历史
                        record_history(&entry, HISTORY_STATUS_COMPLETED, bytes as i64);
                        emit_snapshot(&app, &entry, 0, Vec::new());
                        prune_finished_tasks();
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
    /// 自动档（max_segments==0）的连接数天花板：2026-11-19 起与全局上限一致
    /// 取 64。此前钳到 32 是"避免高连接数触发服务器限速"的保守策略，实测
    /// 用户 2.5G 链路满速 158 MB/s 时 32 连接只能跑到 149 且 ramp 判无增益
    /// 冻结（用户投诉）。风控型服务器由 ramp 的 collapse 回滚 + 域名 cap
    /// 记忆兜底（进惩罚区几秒内退回并记住），容忍型服务器直接吃满链路；
    /// 用户仍可手动锁 1~64（信任其判断）。
    const AUTO_SEGMENT_CEILING: i32 = 64;

    let advice = advise_static(&AdvisorInput {
        total_bytes: info.total_bytes,
        supports_range: info.supports_range,
    });
    let count = if max_segments > 0 {
        // 用户手选线程数是权威值：不再被 segment_advisor 的“建议值”压小
        // （旧实现 min(advice, max) 会在中小文件上把 24 线程悄悄变成 16）。
        // 硬上限仍由 MAX_SEGMENTS / 任务大小约束。这样“设置 24 ⇒ 实际 24 连接”，
        // 与 NDM 的 24 线程口径一致，也是用户复核线程数的依据。
        max_segments.clamp(1, AUTO_SEGMENT_CEILING)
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
    let transfer_started = Instant::now();
    let configured_threads = max_segments;
    // 本 session 开始前已落盘的字节数：续传时首帧兜底速度只能算增量。
    let session_start_bytes = entry.downloaded_bytes.load(Ordering::Relaxed);
    let pump = tokio::spawn(async move {
        let mut last_emit = Instant::now() - Duration::from_secs(1);
        let mut samples: VecDeque<(Instant, i64)> = VecDeque::new();
        let mut speed_bps: f64 = 0.0;
        let mut max_active_conns: i32 = 0;
        let mut logged_100 = false;
        let mut logged_150 = false;
        while let Some(up) = progress_rx.recv().await {
            pump_entry
                .total_bytes
                .store(up.total_bytes, Ordering::Relaxed);
            pump_entry
                .downloaded_bytes
                .store(up.downloaded_bytes, Ordering::Relaxed);
            pump_entry
                .active_conns
                .store(up.active_conns, Ordering::Relaxed);
            pump_entry
                .peak_conns
                .fetch_max(up.active_conns, Ordering::Relaxed);
            max_active_conns = max_active_conns.max(up.active_conns);
            let now = Instant::now();
            samples.push_back((now, up.downloaded_bytes));
            // 只保留最近 800ms；首帧不足一个窗口时按「实际经过时间」算，
            // 既不会把起步速度除以整个窗口而低估，也不会拿旧任务残留样本。
            while samples.len() > 2
                && now
                    .duration_since(samples.front().map(|s| s.0).unwrap_or(now))
                    .as_millis()
                    > SPEED_WINDOW_MS
            {
                samples.pop_front();
            }
            if let (Some(first), Some(last)) = (samples.front(), samples.back()) {
                let span = last.0.duration_since(first.0).as_secs_f64();
                if span > 0.05 && last.1 >= first.1 {
                    speed_bps = (last.1 - first.1) as f64 / span;
                }
            }
            let elapsed = transfer_started.elapsed().as_secs_f64();
            // 首帧只有 1 个采样点时还差不出瞬时速度，界面会先显示“--”；
            // 用“已下载 / 已用时”兜底，让弹窗从第一帧就有真实速度可看
            // （后续帧自动切回 800ms 窗口的瞬时值）。
            let session_bytes = (up.downloaded_bytes - session_start_bytes).max(0);
            if speed_bps <= 0.0 && session_bytes > 0 && elapsed > 0.05 {
                speed_bps = session_bytes as f64 / elapsed;
            }
            if !logged_100 && speed_bps >= 100.0 * 1_000_000.0 {
                logged_100 = true;
                log::info!(
                    "[accel] task {} speed ramp: {:.1} MB/s at {:.2}s (configured_threads={})",
                    pump_entry.id,
                    speed_bps / 1_000_000.0,
                    elapsed,
                    configured_threads
                );
            }
            if !logged_150 && speed_bps >= 150.0 * 1_000_000.0 {
                logged_150 = true;
                log::info!(
                    "[accel] task {} speed ramp: {:.1} MB/s at {:.2}s (configured_threads={})",
                    pump_entry.id,
                    speed_bps / 1_000_000.0,
                    elapsed,
                    configured_threads
                );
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
                    speed_bps as i64,
                    segs,
                );
            }
            if pump_cancel.is_cancelled() {
                break;
            }
        }
        max_active_conns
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
        max_segments <= 0, // 只有 Auto 档允许 hint 解封；用户显式段数为硬上限
        None,
        max_segments > 0, // 用户手选段数：固定并发，立即满速起步
    )
    .await;

    drop(progress_tx);
    let max_active_conns = pump.await.unwrap_or(0);
    let elapsed = transfer_started.elapsed().as_secs_f64();
    let bytes = match &result {
        Ok(b) => *b as f64,
        Err(_) => entry.downloaded_bytes.load(Ordering::Relaxed) as f64,
    };
    let session_bytes = (bytes as i64 - session_start_bytes).max(0);
    let avg_mb_s = if elapsed > 0.0 {
        session_bytes as f64 / 1_000_000.0 / elapsed
    } else {
        0.0
    };
    entry
        .download_elapsed_ms
        .store((elapsed * 1000.0) as i64, Ordering::Relaxed);
    // 历史平均只用本次 session 的字节数（续传时不含已落盘的旧进度）。
    entry
        .download_bytes
        .store(session_bytes, Ordering::Relaxed);
    log::info!(
        "[accel] task {} transfer summary: bytes={} elapsed={:.2}s avg={:.1} MB/s max_conns={} configured_threads={}",
        entry.id,
        bytes as u64,
        elapsed,
        avg_mb_s,
        max_active_conns,
        max_segments
    );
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
    let stream_started = Instant::now();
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
    let mut samples: VecDeque<(Instant, u64)> = VecDeque::new();
    let mut speed_bps: f64 = 0.0;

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
        samples.push_back((now, downloaded));
        while samples.len() > 2
            && now
                .duration_since(samples.front().map(|s| s.0).unwrap_or(now))
                .as_millis()
                > SPEED_WINDOW_MS
        {
            samples.pop_front();
        }
        if let (Some(first), Some(last)) = (samples.front(), samples.back()) {
            let span = last.0.duration_since(first.0).as_secs_f64();
            if span > 0.05 && last.1 >= first.1 {
                speed_bps = (last.1 - first.1) as f64 / span;
            }
        }
        if now.duration_since(last_emit).as_millis() >= 200 {
            last_emit = now;
            let seg = vec![SegmentDto {
                index: 0,
                start_byte: 0,
                end_byte: total as i64 - 1,
                downloaded_bytes: downloaded as i64,
            }];
            let snap = snapshot(entry, speed_bps as i64, seg);
            let _ = app.emit(PROGRESS_EVENT, &snap);
        }
    }
    file.flush().await?;
    file.get_ref().sync_all().await?;
    entry
        .download_elapsed_ms
        .store(stream_started.elapsed().as_millis() as i64, Ordering::Relaxed);
    entry
        .download_bytes
        .store(downloaded as i64, Ordering::Relaxed);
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
    // 最终 sync 最多等 2 秒：本机实测 1 GB 文件在后台刷盘/杀软扫描撞车时
    // sync_all 可拖到 28 秒，界面就是“合并中卡死”。2 秒后数据已在页缓存，
    // 直接 rename 让文件可用，OS 继续后台写回；常态仍能在 0.4 秒内完成。
    if let Ok(f) = tokio::fs::OpenOptions::new().append(true).open(temp).await {
        let _ = tokio::time::timeout(Duration::from_secs(2), f.sync_all()).await;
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
            s == STATUS_COMPLETED || s == STATUS_ERROR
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
    // 取消后的迟到帧必须丢弃：accel_cancel 已把任务移出注册表，但旧 runner
    // 的暂停收尾还会 emit 一帧 status=2。前端收到后会把刚删掉的卡片重新
    // 加回列表（用户看到「取消了还留在任务列表，继续也点不动」）。
    // 用 Arc 指针判等而不是只看 id：同名新任务不能被旧 runner 的帧覆盖。
    let current = tasks().lock().unwrap().get(&entry.id).cloned();
    let Some(current) = current else {
        return;
    };
    if !std::ptr::eq(std::sync::Arc::as_ptr(&current), entry) {
        return;
    }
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
            max_segments: 24,
            peak_conns: 26,
            avg_bps: 0,
            elapsed_ms: 10_000,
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




// ---------------------------------------------------------------------------
// 任务栏进度（Windows ITaskbarList3，经 Tauri 的 set_progress_bar）
// ---------------------------------------------------------------------------

static TASKBAR_LAST: LazyLock<Mutex<HashMap<String, (u8, Option<u64>)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn taskbar_percent(downloaded: i64, total: i64) -> Option<u64> {
    if total <= 0 {
        return None;
    }
    let p = (downloaded.max(0) as f64 / total as f64 * 100.0).clamp(0.0, 100.0);
    Some(p.round() as u64)
}

fn taskbar_status_and_progress(
    status: i32,
    percent: Option<u64>,
) -> (Option<ProgressBarStatus>, Option<u64>) {
    match status {
        1 => (Some(ProgressBarStatus::Normal), percent),
        2 => (Some(ProgressBarStatus::Paused), percent),
        4 => (Some(ProgressBarStatus::Error), percent),
        0 | 5 | 6 => (Some(ProgressBarStatus::Indeterminate), None),
        _ => (None, None),
    }
}

fn taskbar_status_code(status: &Option<ProgressBarStatus>) -> u8 {
    match status {
        Some(ProgressBarStatus::Normal) => 1,
        Some(ProgressBarStatus::Paused) => 2,
        Some(ProgressBarStatus::Error) => 3,
        Some(ProgressBarStatus::Indeterminate) => 4,
        Some(ProgressBarStatus::None) => 0,
        None => 0,
    }
}

fn apply_taskbar_bar(
    app: &AppHandle,
    label: &str,
    status: Option<ProgressBarStatus>,
    progress: Option<u64>,
) {
    let code = taskbar_status_code(&status);
    {
        let mut last = TASKBAR_LAST.lock().unwrap();
        if last
            .get(label)
            .is_some_and(|(c, p)| *c == code && *p == progress)
        {
            return;
        }
        last.insert(label.to_string(), (code, progress));
    }
    if let Some(win) = app.get_webview_window(label) {
        let _ = win.set_progress_bar(ProgressBarState { status, progress });
    }
}

/// 主窗口按全部未完成任务汇总；每个下载弹窗显示自己的任务进度。
/// 状态码：0 等待 / 1 下载 / 2 暂停 / 3 完成 / 4 错误 / 5 准备 / 6 合并。
pub fn sync_taskbar_progress(app: &AppHandle) {
    for (task_id, label) in crate::dl_popup::assigned_task_windows() {
        let entry = tasks().lock().unwrap().get(&task_id).cloned();
        if let Some(entry) = entry {
            let percent = taskbar_percent(
                entry.downloaded_bytes.load(Ordering::Relaxed),
                entry.total_bytes.load(Ordering::Relaxed),
            );
            let status = entry.status.load(Ordering::Relaxed);
            let (bar_status, bar_progress) = taskbar_status_and_progress(status, percent);
            apply_taskbar_bar(app, &label, bar_status, bar_progress);
        }
    }

    let map = tasks().lock().unwrap();
    let mut downloaded = 0i64;
    let mut total = 0i64;
    let mut any_normal = false;
    let mut any_paused = false;
    let mut any_error = false;
    let mut any_active = false;
    let mut any_indeterminate = false;
    for entry in map.values() {
        let status = entry.status.load(Ordering::Relaxed);
        if status == STATUS_COMPLETED {
            continue;
        }
        any_active = true;
        match status {
            1 => any_normal = true,
            2 => any_paused = true,
            4 => any_error = true,
            _ => any_indeterminate = true,
        }
        let d = entry.downloaded_bytes.load(Ordering::Relaxed).max(0);
        let t = entry.total_bytes.load(Ordering::Relaxed).max(0);
        if t > 0 {
            downloaded += d;
            total += t;
        }
    }
    let (status, progress) = if !any_active {
        (None, None)
    } else if any_normal {
        (Some(ProgressBarStatus::Normal), taskbar_percent(downloaded, total))
    } else if any_paused {
        (Some(ProgressBarStatus::Paused), taskbar_percent(downloaded, total))
    } else if any_error {
        (Some(ProgressBarStatus::Error), None)
    } else if any_indeterminate {
        (Some(ProgressBarStatus::Indeterminate), None)
    } else {
        (None, None)
    };
    apply_taskbar_bar(app, "main", status, progress);
}
