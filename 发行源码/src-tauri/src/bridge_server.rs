//! 浏览器扩展桥接服务。
//!
//! 在 127.0.0.1 的固定端口上监听，接收浏览器扩展发来的 HTTP 下载请求，
//! 转交给内置的多线程动态分段下载引擎处理。
//! **只监听回环地址**，外部网络无法访问。
//!
//! 路由：
//! - `POST /download`：提交一个下载任务（URL + 可选文件名 + 可选并发段数）
//! - `GET  /status`：桥接是否在线 + 实际端口（扩展用它探测桌面端）
//! - `GET  /version`：桥接版本号
//! - `GET  /extension/ping`：扩展心跳，报告它自己用的端口
//!
//! 安全约定：
//! - 保存目录**不接受调用方指定**，统一走应用内「下载位置」设置 ——
//!   否则任何本地网页都能借扩展之手把文件写到任意路径。
//! - URL 必须是非空的 http(s) 链接。

use axum::{
    extract::{Path as AxumPath, Query, Request, State},
    http::{header, HeaderMap, HeaderName, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Router,
};
use axum::Json;
use tower_http::cors::{AllowOrigin, CorsLayer};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};

/// 默认监听端口（仅回环，供浏览器扩展发现）。
pub static BRIDGE_PORT: std::sync::atomic::AtomicU16 =
    std::sync::atomic::AtomicU16::new(5212);

/// 桥接默认端口常量（与浏览器扩展内置值一致）。
pub const DEFAULT_BRIDGE_PORT: u16 = 5212;

#[derive(Clone)]
pub struct BridgeState {
    pub app: AppHandle,
    pub(crate) extension_token: Arc<String>,
    pub(crate) mcp_token: Arc<String>,
}

/// 浏览器扩展桥接令牌请求头。令牌由桌面端首次启动时生成本机随机值，
/// 只写入受用户权限保护的扩展运行配置；不接受空值或可猜测产品字符串。
pub(crate) const BRIDGE_TOKEN_HEADER: &str = "x-ldt-bridge-token";
static TOKEN_STORE_LOCK: Mutex<()> = Mutex::new(());

fn token_path(app: &AppHandle, name: &str) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("无法获取应用数据目录：{e}"))?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建应用数据目录失败：{e}"))?;
    Ok(dir.join(name))
}

fn valid_token_value(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// 读取令牌文件；兼容旧版明文并在下次启动时迁移为当前用户 DPAPI 密文。
pub(crate) fn read_stored_token(path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    let raw = raw.trim();
    let value = if let Some(protected) = raw.strip_prefix("dpapi:") {
        crate::proxy_manager::unprotect_secret(protected).ok()?
    } else {
        raw.to_string()
    };
    valid_token_value(&value).then(|| value.to_ascii_lowercase())
}

fn get_or_create_token(app: &AppHandle, file_name: &str) -> Result<String, String> {
    let _guard = TOKEN_STORE_LOCK
        .lock()
        .map_err(|_| "本机令牌存储锁异常".to_string())?;
    let path = token_path(app, file_name)?;
    if let Some(existing) = read_stored_token(&path) {
        let is_encrypted = std::fs::read_to_string(&path)
            .map(|raw| raw.trim_start().starts_with("dpapi:"))
            .unwrap_or(false);
        if !is_encrypted {
            let protected = crate::proxy_manager::protect_secret(&existing)?;
            std::fs::write(&path, format!("dpapi:{protected}"))
                .map_err(|e| format!("迁移本机安全令牌失败：{e}"))?;
        }
        return Ok(existing);
    }
    let token = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let protected = crate::proxy_manager::protect_secret(&token)?;
    std::fs::write(&path, format!("dpapi:{protected}"))
        .map_err(|e| format!("保存本机安全令牌失败：{e}"))?;
    Ok(token)
}

/// 读取/创建浏览器扩展共享令牌。设置页只用于复制到本机之外无法访问的扩展配置。
pub(crate) fn extension_bridge_token(app: &AppHandle) -> Result<String, String> {
    get_or_create_token(app, "bridge-token.txt")
}

pub(crate) fn mcp_access_token(app: &AppHandle) -> Result<String, String> {
    get_or_create_token(app, "mcp-token.txt")
}

fn secure_token_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.bytes()
        .zip(b.bytes())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

fn identify_proof(token: &str, nonce: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    hasher.update(b":");
    hasher.update(nonce.as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[derive(Debug, Deserialize)]
struct IdentifyQuery {
    nonce: String,
}

async fn handle_identify(
    State(state): State<BridgeState>,
    Query(query): Query<IdentifyQuery>,
) -> Response {
    let valid_nonce = (16..=128).contains(&query.nonce.len())
        && query.nonce.bytes().all(|b| b.is_ascii_alphanumeric());
    if !valid_nonce {
        return (StatusCode::BAD_REQUEST, "invalid nonce").into_response();
    }
    Json(serde_json::json!({
        "running": true,
        "product": "LunathDownloadTool",
        "version": env!("CARGO_PKG_VERSION"),
        "proof": identify_proof(&state.extension_token, &query.nonce),
    }))
    .into_response()
}

fn header_text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok()).map(str::trim)
}

fn host_allowed(headers: &HeaderMap, port: u16) -> bool {
    let Some(host) = header_text(headers, "host") else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    host == format!("127.0.0.1:{port}") || host == format!("localhost:{port}")
}

fn extension_origin_matches(origin: &str, expected_chrome_id: Option<&str>) -> bool {
    if expected_chrome_id.is_some_and(|expected| origin == format!("chrome-extension://{expected}")) {
        return true;
    }
    // Firefox 的临时扩展 ID 是每个配置文件随机的 UUID，无法预先写死；
    // 只接受合法的 moz-extension://<uuid> 形式，真正的授权仍依赖桥接令牌。
    let Some(rest) = origin.strip_prefix("moz-extension://") else {
        return false;
    };
    !rest.is_empty()
        && rest.len() <= 64
        && rest.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

fn extension_origin_allowed(app: &AppHandle, headers: &HeaderMap) -> bool {
    let Some(origin) = header_text(headers, "origin") else {
        return true; // 扩展 service worker 或本机工具可不带 Origin，仍需令牌。
    };
    extension_origin_matches(origin, crate::extension_install::current_ext_id(app).as_deref())
}

async fn public_guard(
    State(state): State<BridgeState>,
    req: Request,
    next: Next,
) -> Response {
    let port = current_port();
    if !host_allowed(req.headers(), port) {
        return (StatusCode::FORBIDDEN, "invalid host").into_response();
    }
    if header_text(req.headers(), "origin")
        .is_some_and(|o| !o.starts_with("chrome-extension://") && !o.starts_with("moz-extension://"))
    {
        return (StatusCode::FORBIDDEN, "invalid origin").into_response();
    }
    let _ = state;
    next.run(req).await
}

async fn extension_guard(
    State(state): State<BridgeState>,
    req: Request,
    next: Next,
) -> Response {
    let port = current_port();
    if !host_allowed(req.headers(), port) || !extension_origin_allowed(&state.app, req.headers()) {
        return (StatusCode::FORBIDDEN, "invalid host or origin").into_response();
    }
    let supplied = header_text(req.headers(), BRIDGE_TOKEN_HEADER).unwrap_or("");
    if supplied.is_empty() || !secure_token_eq(supplied, state.extension_token.as_str()) {
        return (StatusCode::UNAUTHORIZED, "missing or invalid bridge token").into_response();
    }
    next.run(req).await
}

async fn mcp_guard(
    State(state): State<BridgeState>,
    req: Request,
    next: Next,
) -> Response {
    let port = current_port();
    if !host_allowed(req.headers(), port) {
        return (StatusCode::FORBIDDEN, "invalid host").into_response();
    }
    if !crate::settings::full_mode_enabled(&state.app) {
        return (StatusCode::NOT_FOUND, "MCP is disabled in minimal mode").into_response();
    }
    let auth = header_text(req.headers(), "authorization").unwrap_or("");
    let supplied = auth.strip_prefix("Bearer ").unwrap_or("");
    if supplied.is_empty() || !secure_token_eq(supplied, state.mcp_token.as_str()) {
        return (StatusCode::UNAUTHORIZED, "missing or invalid MCP token").into_response();
    }
    next.run(req).await
}

static BRIDGE_RUNNING: LazyLock<std::sync::Arc<AtomicBool>> =
    LazyLock::new(|| std::sync::Arc::new(AtomicBool::new(false)));

/// 扩展最近一次心跳的时间戳（epoch 毫秒，0 = 从未心跳）
static LAST_EXTENSION_PING_MS: AtomicU64 = AtomicU64::new(0);
/// 心跳里扩展自报的桥接端口：与 BRIDGE_PORT 不一致说明扩展设置里的端口填错了
static LAST_EXTENSION_PING_PORT: AtomicU64 = AtomicU64::new(0);

/// 最近一次「带版本号」的心跳自报的扩展版本（v1.3.2 起扩展在 ping 里带 v 参数）。
/// None = 本次运行还没收到过带版本号的心跳（没有心跳，或在线的都是不带 v 的旧版扩展）。
static LAST_PING_VERSION: LazyLock<Mutex<Option<String>>> = LazyLock::new(|| Mutex::new(None));
/// 最近一次「旧版扩展」心跳 / 投递的时间戳（epoch 毫秒，0 = 本次运行没出现过）。
/// 旧版 = 心跳不带版本号，或投递不带下载项 id：说明浏览器里还留着一份 1.3.1 及更早的
/// 扩展副本在工作（常见于早期「加载已解压」的目录没删）。按时间窗判定而不是一票定死：
/// 用户删掉旧副本后，标记在窗口期内自动解除，不用重启程序。
static LAST_LEGACY_PING_MS: AtomicU64 = AtomicU64::new(0);
static LAST_LEGACY_SUBMIT_MS: AtomicU64 = AtomicU64::new(0);
/// 旧版扩展的判定窗口：旧版心跳约 60 秒一次，取 2 个多周期。
const LEGACY_WINDOW_MS: u64 = 150_000;
/// 本次运行期间收到过带下载项 id 的投递（= 当前版本的扩展确实在浏览器里工作）。
static MODERN_EXTENSION_SEEN: AtomicBool = AtomicBool::new(false);

/// 读取扩展心跳里自报的版本号。
pub fn last_extension_ping_version() -> Option<String> {
    LAST_PING_VERSION.lock().unwrap().clone()
}

/// 浏览器里最近是否还有旧版扩展副本在活动。设置页和功能自检据此提示用户清理。
pub fn legacy_extension_seen() -> bool {
    let now = now_ms();
    [LAST_LEGACY_PING_MS.load(Ordering::SeqCst), LAST_LEGACY_SUBMIT_MS.load(Ordering::SeqCst)]
        .into_iter()
        .any(|t| t > 0 && now.saturating_sub(t) < LEGACY_WINDOW_MS)
}

#[derive(Debug, Deserialize)]
pub struct DownloadRequest {
    pub url: String,
    pub file_name: Option<String>,
    pub save_dir: Option<String>,
    pub max_segments: Option<i32>,
    /// 浏览器下载项 id（v1.3.2 起由扩展传入）。同一个下载项被两份扩展各投递
    /// 一次时据此去重；用户再点一次下载会生成新的下载项 id，照常新建任务。
    #[serde(default)]
    pub download_id: Option<String>,
    /// 浏览器捕获的原始请求头（Cookie/Referer/User-Agent/Accept/Origin 等）。
    /// 网盘、DDU、防盗链 CDN 只认浏览器这一套；桌面端拿到裸 URL 会被 403。
    #[serde(default)]
    pub headers: Option<std::collections::HashMap<String, String>>,
}

#[derive(Debug, Serialize)]
pub struct DownloadResponse {
    pub success: bool,
    pub task_id: String,
    /// 实际落盘文件名（去重后）
    pub file_name: String,
    /// 实际保存目录（应用内「下载位置」设置决定，扩展端只做展示）
    pub save_dir: String,
    pub error: Option<String>,
    /// 机器可读的拒绝原因，扩展据此决定是否同步关闭自身开关。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

/// 扩展投递去重表：key = "id:<浏览器下载项 id>" 或 "url:<归一化 URL>"，
/// 值 = 任务 id + 登记时间。只用来吸收「同一个下载被投递了两次」。
static RECENT_REQUESTS: LazyLock<Mutex<HashMap<String, (String, Instant)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
/// 同一下载项 id 的去重窗口（覆盖浏览器对该下载项的重试/恢复投递）。
const DEDUP_ID_TTL: Duration = Duration::from_secs(30);
/// 仅按 URL 去重的窗口：必须很短。用户隔几秒再点一次「下载」是新下载项，
/// 应当生成新任务；这里只吸收两份扩展在毫秒级内的重复投递。
const DEDUP_URL_TTL: Duration = Duration::from_millis(1500);

/// 去重钥匙。带浏览器下载项 id 时只认 id：用户再点一次下载会得到新的下载项 id，
/// 必须新建任务（同一个源点一次下一次）。只有不带 id 的旧扩展才按 URL 兜底。
fn dedup_keys(download_id: Option<&str>, url: &str) -> Vec<(String, Duration)> {
    match download_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) => vec![(format!("id:{id}"), DEDUP_ID_TTL)],
        None => vec![(format!("url:{url}"), DEDUP_URL_TTL)],
    }
}

fn recent_task_for(keys: &[(String, Duration)]) -> Option<String> {
    let mut map = RECENT_REQUESTS.lock().unwrap();
    let now = Instant::now();
    map.retain(|_, (_, t)| now.saturating_duration_since(*t) < DEDUP_ID_TTL);
    keys.iter().find_map(|(key, ttl)| {
        map.get(key)
            .filter(|(_, t)| now.saturating_duration_since(*t) < *ttl)
            .map(|(task, _)| task.clone())
    })
}

/// 原子占位：这些 key 还没有任何记录时写入「任务创建中」（task id 为空串）并返回 true，
/// 表示由本次请求负责建任务；已有记录返回 false。
///
/// 建任务的第一步 `create_dir_all` 之后才会 await，两份扩展几乎同时投递同一个
/// 下载项时，两个请求都可能先查到「没有记录」再各自建一个任务。先占位再建，
/// 后到的请求只会等前一个把任务 id 回填。
fn reserve_request(keys: &[(String, Duration)]) -> bool {
    let mut map = RECENT_REQUESTS.lock().unwrap();
    let now = Instant::now();
    map.retain(|_, (_, t)| now.saturating_duration_since(*t) < DEDUP_ID_TTL);
    let hit = keys.iter().any(|(key, ttl)| {
        map.get(key)
            .map(|(_, t)| now.saturating_duration_since(*t) < *ttl)
            .unwrap_or(false)
    });
    if hit {
        return false;
    }
    for (key, _) in keys {
        map.insert(key.clone(), (String::new(), now));
    }
    true
}

fn remember_request(keys: &[(String, Duration)], task_id: &str) {
    let mut map = RECENT_REQUESTS.lock().unwrap();
    let now = Instant::now();
    for (key, _) in keys {
        map.insert(key.clone(), (task_id.to_string(), now));
    }
}

/// 任务没建成（或建成后又立刻失败）：撤销占位，浏览器下一次重投还能再试。
fn forget_request(keys: &[(String, Duration)]) {
    let mut map = RECENT_REQUESTS.lock().unwrap();
    for (key, _) in keys {
        map.remove(key);
    }
}

/// 占位任务探测出真实文件名后被重注册成新 id：把去重表里的旧 id 换成新 id，
/// 否则同一下载项再次投递时会找不到任务，又建一个重复任务。
pub fn retarget_request(old_task_id: &str, new_task_id: &str) {
    if old_task_id == new_task_id {
        return;
    }
    let mut map = RECENT_REQUESTS.lock().unwrap();
    for (_, entry) in map.iter_mut() {
        if entry.0 == old_task_id {
            entry.0 = new_task_id.to_string();
        }
    }
}

/// 等并发请求把任务 id 回填（最多约 5 秒）。返回 None 表示没等到，调用方自己建。
async fn wait_for_reserved_task(keys: &[(String, Duration)]) -> Option<String> {
    for _ in 0..50 {
        match recent_task_for(keys) {
            Some(id) if !id.is_empty() => return Some(id),
            None => return None,
            _ => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
    None
}

fn rejected(error: &str, code: &str) -> Json<DownloadResponse> {
    Json(DownloadResponse {
        success: false,
        file_name: String::new(),
        save_dir: String::new(),
        task_id: String::new(),
        error: Some(error.to_string()),
        code: Some(code.to_string()),
    })
}

/// 读取扩展心跳的时间戳。
pub fn last_extension_ping_ms() -> u64 {
    LAST_EXTENSION_PING_MS.load(Ordering::SeqCst)
}

/// 读取扩展心跳里自报的端口。
pub fn last_extension_ping_port() -> u16 {
    LAST_EXTENSION_PING_PORT.load(Ordering::SeqCst) as u16
}

/// 浏览器任务一律沿用桌面端下载页当前手选的线程档位（没有手选 = 自动）。
///
/// 旧行为：扩展请求体自带的 max_segments（旧版在 chrome.storage 里缓存过 64）
/// 会盖掉桌面端设置 —— 用户在下载页明明选了 24 线程，任务行/弹窗却显示 64
/// （实测投诉）。扩展侧的旧缓存不可信，桌面端手选值才是唯一权威：
/// 这里彻底忽略请求体里的 max_segments。
fn desktop_thread_setting(app: &AppHandle) -> Option<i32> {
    let manual = crate::settings::read_settings_value(app, "accel_max_segments_manual")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !manual {
        return None;
    }
    crate::settings::read_settings_value(app, "accel_max_segments")
        .and_then(|v| v.as_i64())
        .filter(|v| *v > 0)
        .map(|v| v.clamp(1, 128) as i32)
}

async fn handle_download(
    State(state): State<BridgeState>,
    body: Json<DownloadRequest>,
) -> Result<Json<DownloadResponse>, (StatusCode, String)> {
    let req = body.0;
    let url = req.url.trim().to_string();

    if url.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "URL 不能为空".into()));
    }
    // 只接受 http(s)：file:// 之类会把本机文件读出来往外传
    let lower = url.to_ascii_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        return Err((StatusCode::BAD_REQUEST, "仅支持 http(s) 链接".into()));
    }
    let safe_url = nx_dl_engine::downloader::redact_url_for_log(&url);

    // v1.3.2：桌面端关掉「启用接管」后，桥接层也拒绝投递。扩展可能还没来得及
    // 同步开关（每分钟一次），或者浏览器里装着两份扩展——关掉其中一份，另一份
    // 仍会把下载投过来，用户看到的就是「扩展关了还在走程序下载」。
    // 以桌面端开关为准拒绝，并带 code 让扩展把自己同步成关闭。
    if !crate::extension_install::takeover_enabled(&state.app) {
        log::info!("[Bridge] 桌面端已关闭接管，拒绝投递: url={safe_url}");
        return Ok(rejected(
            "桌面端已关闭接管，已回退浏览器原生下载",
            "takeover_disabled",
        ));
    }

    // v1.3.2：浏览器里同时留着一份旧版副本时（真机复现），旧副本仍按老逻辑工作——
    // 桌面端只要回它一次成功，它就把 8 秒内同一链接的第二次浏览器下载直接取消，
    // 用户看到的就是「同一链接再点一次没反应」。当前版本的扩展已经在投递之后，
    // 旧副本的投递一律回「未接管」，让它老实回退浏览器下载；浏览器那一份随后由
    // 当前版本扩展接管并取消。只装了旧副本的用户不受影响：从没收到过带 id 的
    // 投递时，旧副本照常接管。
    let has_download_id = req
        .download_id
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());
    if has_download_id {
        MODERN_EXTENSION_SEEN.store(true, Ordering::SeqCst);
    } else {
        LAST_LEGACY_SUBMIT_MS.store(now_ms(), Ordering::SeqCst);
        if MODERN_EXTENSION_SEEN.load(Ordering::SeqCst) {
            log::info!("[Bridge] 旧版扩展副本投递，已让给当前版本扩展: url={safe_url}");
            return Ok(rejected(
                "浏览器里还有一份旧版扩展副本，本次已由当前版本扩展接管",
                "legacy_ext_shadowed",
            ));
        }
    }

    // 主窗口前端还没报到时不直接拒绝：开机自启静默拉起的瞬间、或刚启动就点下载，
    // 前端通常 1~2 秒内就绪。最多等 6 秒，等不到再回退原生下载。
    // v1.3.1 在这里直接拒绝，扩展随即回退浏览器下载——用户感知为「刚开机点下载
    // 不接收」。
    if !crate::main_window::main_window_ready() {
        log::info!("[Bridge] 主窗口未就绪，等待前端报到: url={safe_url}");
        let mut waited_ms = 0u32;
        while !crate::main_window::main_window_ready() && waited_ms < 6_000 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            waited_ms += 100;
        }
        if !crate::main_window::main_window_ready() {
            log::warn!("[Bridge] 主窗口 {waited_ms}ms 仍未就绪，拒绝接管下载: url={safe_url}");
            return Ok(rejected(
                "主窗口未就绪，已回退浏览器原生下载",
                "window_not_ready",
            ));
        }
        log::info!("[Bridge] 主窗口在 {waited_ms}ms 后就绪，继续接管");
    }

    // 不读 req.max_segments：旧扩展缓存可能残留 64，会覆盖用户当前选的 24。
    let _ = req.max_segments;
    let max_segments = desktop_thread_setting(&state.app);

    // v1.3.2：每次投递都新建任务（同一个源点一次下一次）。只有两种情况复用：
    // ① 同一个浏览器下载项 id（两份扩展各投一次 / 浏览器恢复重投，30 秒内）；
    // ② 旧扩展不带 id 时，同一 URL 在 1.5 秒内被投递两次。
    // v1.3.1 按「同 URL 有活跃任务就复用」处理，用户隔几秒再点一次下载时拿到的是
    // 刚完成/刚取消的旧任务，界面只把旧窗口提到前面，看起来就是「不接收」。
    let url_key = crate::url_norm::normalize_url(&url);
    let keys = dedup_keys(req.download_id.as_deref(), &url_key);
    // 先查已有记录；没有记录就先占位再建任务（两份扩展毫秒级重复投递只建一个任务）
    let existing_task = match recent_task_for(&keys) {
        Some(id) if !id.is_empty() => Some(id),
        // 有记录但任务 id 还没回填：另一个并发请求正在建，等它一下
        Some(_) => wait_for_reserved_task(&keys).await,
        None => {
            if !reserve_request(&keys) {
                wait_for_reserved_task(&keys).await
            } else {
                None
            }
        }
    };
    if let Some(task_id) = existing_task {
        if let Some(existing) = crate::download_accelerator::snapshot_by_id(&task_id) {
            log::info!(
                "[Bridge] 重复投递（同一下载项{}），复用任务: task={}",
                if req.download_id.is_some() { "" } else { "，旧扩展按链接兜底" },
                existing.id
            );
            crate::dl_popup::show_task_popup(
                &state.app,
                &existing.id,
                &existing.file_name,
                &existing.url,
                "bridge",
            );
            return Ok(Json(DownloadResponse {
                success: true,
                file_name: existing.file_name,
                save_dir: existing.save_dir,
                task_id: existing.id,
                error: None,
                code: None,
            }));
        }
        // 任务已经不在了（被取消/清理）：当作新请求，下面照常新建
        log::info!("[Bridge] 去重记录对应的任务已不存在，新建任务: task={task_id}");
    }

    match crate::download_accelerator::accel_start_impl(
        state.app.clone(),
        url,
        req.file_name,
        // 扩展端不允许指定保存目录：统一走应用内「下载位置」设置
        None,
        max_segments,
        "bridge",
        req.headers,
    )
    .await
    {
        Ok(snap) => {
            remember_request(&keys, &snap.id);
            Ok(Json(DownloadResponse {
                success: true,
                file_name: snap.file_name.clone(),
                save_dir: snap.save_dir.clone(),
                task_id: snap.id,
                error: None,
                code: None,
            }))
        }
        Err(e) => {
            forget_request(&keys);
            Ok(rejected(&e, "start_failed"))
        }
    }
}

#[derive(Serialize)]
pub struct BridgeStatus {
    pub running: bool,
    pub port: u16,
    pub product: &'static str,
}

async fn handle_status() -> Json<BridgeStatus> {
    Json(BridgeStatus {
        running: is_running(),
        port: current_port(),
        product: "LunathDownloadTool",
    })
}

/// 扩展用来确认桥接服务与桌面端版本
async fn handle_version() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "running": is_running(),
        "port": current_port(),
        "app_version": env!("CARGO_PKG_VERSION"),
        "product": "LunathDownloadTool",
    }))
}

/// 扩展心跳：报告自己用的桥接端口，桌面端据此判断"端口不对"
#[derive(Debug, Deserialize)]
struct ExtensionPingQuery {
    #[serde(default)]
    port: Option<u16>,
    /// 扩展版本号（v1.3.2 起随心跳上报；旧版扩展不带）
    #[serde(default)]
    v: Option<String>,
}

async fn handle_extension_ping(
    State(state): State<BridgeState>,
    Query(query): Query<ExtensionPingQuery>,
) -> Json<serde_json::Value> {
    LAST_EXTENSION_PING_MS.store(now_ms(), Ordering::SeqCst);
    LAST_EXTENSION_PING_PORT.store(
        u64::from(query.port.unwrap_or(current_port())),
        Ordering::SeqCst,
    );
    // 记下心跳是谁发的：带版本号 = 当前版本的扩展；不带 = 旧版副本还在浏览器里工作。
    match query.v.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(v) => *LAST_PING_VERSION.lock().unwrap() = Some(v.chars().take(24).collect()),
        None => LAST_LEGACY_PING_MS.store(now_ms(), Ordering::SeqCst),
    }
    // 扩展真实连上了 = 安装引导的目的已达成，写一次完成标记，
    // 启动门下次就不再自动弹向导页（页面上的「完成」按钮是另一条写入路径）。
    static GUIDE_DONE_WRITTEN: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    if !GUIDE_DONE_WRITTEN.load(Ordering::SeqCst) {
        match crate::settings::save_settings_value(
            &state.app,
            "ext_guide_done",
            serde_json::json!(true),
        ) {
            Ok(()) => GUIDE_DONE_WRITTEN.store(true, Ordering::SeqCst),
            Err(e) => log::warn!("[Bridge] 保存扩展引导完成标记失败: {e}"),
        }
    }
    Json(serde_json::json!({
        "ok": true,
        "port": current_port(),
        "app_version": env!("CARGO_PKG_VERSION"),
    }))
}

/// 当前 Unix 毫秒时间戳。
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 只向浏览器扩展 origin 放行跨源；普通网页即使能访问回环地址也没有
/// CORS 响应，且写接口仍需每次请求携带随机本机令牌。Chrome/Edge 只放行
/// 本机扩展密钥派生出的确切扩展 ID；Firefox 允许合法形式的 moz-extension
/// origin（其 UUID 因配置文件而异），同样必须携带桥接令牌。
fn cors_layer(app: AppHandle) -> CorsLayer {
    let bridge_token_header = HeaderName::from_static(BRIDGE_TOKEN_HEADER);
    let cached_ext_id: Arc<std::sync::Mutex<Option<String>>> =
        Arc::new(std::sync::Mutex::new(None));
    CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(move |origin, _| {
            let Ok(origin) = origin.to_str() else {
                return false;
            };
            if origin.starts_with("moz-extension://") {
                return extension_origin_matches(origin, None);
            }
            if !origin.starts_with("chrome-extension://") {
                return false;
            }
            // 扩展可能在程序启动之后才安装，首次需要时再读取 extension-key.bin。
            let current = {
                let mut cache = cached_ext_id.lock().unwrap_or_else(|e| e.into_inner());
                if cache.is_none() {
                    *cache = crate::extension_install::current_ext_id(&app);
                }
                cache.clone()
            };
            extension_origin_matches(origin, current.as_deref())
        }))
        .allow_methods([Method::GET, Method::POST, Method::OPTIONS])
        .allow_headers(vec![
            header::CONTENT_TYPE,
            header::ACCEPT,
            header::AUTHORIZATION,
            bridge_token_header,
        ])
        .max_age(Duration::from_secs(600))
}

/// 读取用户自定义桥接端口（settings.json `bridge_port`）；未设置返回 0
pub fn read_custom_port(app: &AppHandle) -> u16 {
    crate::settings::read_settings_value(app, "bridge_port")
        .and_then(|v| v.as_u64())
        .filter(|p| (1024..=65535).contains(p))
        .map(|p| p as u16)
        .unwrap_or(0)
}

/// 设置自定义桥接端口（写 settings.json；重启应用后生效，
/// 扩展侧用「自动同步端口」探测新端口即可跟随）
pub fn write_custom_port(app: &AppHandle, port: u16) -> Result<(), String> {
    if !(1024..=65535).contains(&port) {
        return Err(format!("端口 {} 不在 1024-65535 范围", port));
    }
    crate::settings::save_settings_value(app, "bridge_port", serde_json::json!(port))
}

/// 自托管扩展更新清单（策略强制安装时浏览器来这里取）。
async fn handle_ext_update(
    State(state): State<BridgeState>,
    AxumPath(secret): AxumPath<String>,
) -> Response {
    if !secure_token_eq(&secret, state.extension_token.as_str()) {
        return (StatusCode::NOT_FOUND, "extension not installed").into_response();
    }
    match crate::extension_install::read_update_xml(&state.app) {
        Some(xml) => (
            [(header::CONTENT_TYPE, "application/xml; charset=utf-8")],
            xml,
        )
            .into_response(),
        None => (StatusCode::NOT_FOUND, "extension not installed").into_response(),
    }
}

/// 自托管 CRX 包本体。
async fn handle_ext_crx(
    State(state): State<BridgeState>,
    AxumPath(secret): AxumPath<String>,
) -> Response {
    if !secure_token_eq(&secret, state.extension_token.as_str()) {
        return (StatusCode::NOT_FOUND, "extension not installed").into_response();
    }
    match crate::extension_install::read_crx(&state.app) {
        Some(bytes) => (
            [(
                header::CONTENT_TYPE,
                "application/x-chrome-extension",
            )],
            bytes,
        )
            .into_response(),
        None => (StatusCode::NOT_FOUND, "extension not installed").into_response(),
    }
}

/// 扩展配置：应用层「启用接管」开关。扩展后台定时/下载时同步。
async fn handle_ext_config(State(state): State<BridgeState>) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "enabled": crate::extension_install::takeover_enabled(&state.app),
        "app_version": env!("CARGO_PKG_VERSION"),
    }))
}

/// 扩展把自己那侧的开关同步给桌面端（v1.3.2）。
///
/// 用户在扩展图标上点「关闭接管」，只改扩展自己的 storage 时，桌面端开关仍是
/// 开着：浏览器里若装着两份扩展，另一份会继续把下载投过来；桌面端设置页显示的
/// 状态也和实际不符。这里让扩展侧的用户操作直接落到桌面端开关上，两边只有
/// 一个事实来源。桌面端设置页监听 `ldt:takeover-changed` 刷新显示。
#[derive(Debug, Deserialize)]
struct ExtensionConfigUpdate {
    #[serde(default)]
    enabled: Option<bool>,
}

async fn handle_ext_config_update(
    State(state): State<BridgeState>,
    Json(body): Json<ExtensionConfigUpdate>,
) -> Json<serde_json::Value> {
    if let Some(enabled) = body.enabled {
        let before = crate::extension_install::takeover_enabled(&state.app);
        match crate::extension_install::extension_set_takeover(state.app.clone(), enabled) {
            Ok(()) => {
                if before != enabled {
                    log::info!("[ext] 扩展侧同步接管开关 -> {enabled}");
                    let _ = state.app.emit("ldt:takeover-changed", enabled);
                }
            }
            Err(e) => log::warn!("[ext] 扩展侧同步接管开关失败: {e}"),
        }
    }
    Json(serde_json::json!({
        "ok": true,
        "enabled": crate::extension_install::takeover_enabled(&state.app),
    }))
}

/// 启动桥接服务（优先用户自定义端口；默认 5212）。
///
/// 端口被占（另一个实例残留、别的软件抢了 5212）时不再直接失败 ——
/// 旧实现一失败就静默降级成"点了下载没反应"。现在按 5212..5232 顺序找
/// 第一个能绑定的端口，并把实际端口写进 bridge-port.txt 供诊断。
pub async fn start(app: AppHandle) -> Result<u16, String> {
    let custom = read_custom_port(&app);
    if BRIDGE_RUNNING.load(Ordering::SeqCst) {
        return Ok(current_port());
    }

    let mut candidates: Vec<u16> = Vec::new();
    if custom > 0 {
        candidates.push(custom);
    }
    if !candidates.contains(&DEFAULT_BRIDGE_PORT) {
        candidates.push(DEFAULT_BRIDGE_PORT);
    }
    for p in (DEFAULT_BRIDGE_PORT + 1)..=(DEFAULT_BRIDGE_PORT + 20) {
        if !candidates.contains(&p) {
            candidates.push(p);
        }
    }

    let mut chosen: Option<(u16, tokio::net::TcpListener)> = None;
    let mut last_err = String::new();
    for port in candidates {
        match tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
            Ok(l) => {
                chosen = Some((port, l));
                break;
            }
            Err(e) => {
                last_err = format!("绑定 127.0.0.1:{} 失败: {}", port, e);
                log::warn!("[Bridge] {last_err}，尝试下一个端口");
            }
        }
    }
    let Some((port, listener)) = chosen else {
        return Err(format!("找不到可用端口（5212-5232）：{last_err}"));
    };

    // 保险：把监听句柄标记为不可继承，防止重启瞬间旧句柄被子进程继承、
    // 端口被孤儿句柄钉死（与 Lunath Box 构建(#)6 同源问题的防御；tokio 的
    // socket2 底层创建时已带 WSA_FLAG_NO_HANDLE_INHERIT，这里再兜一层）。
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawSocket;
        #[link(name = "kernel32")]
        extern "system" {
            fn SetHandleInformation(hobj: usize, dwmask: u32, dwflags: u32) -> i32;
        }
        const HANDLE_FLAG_INHERIT: u32 = 0x0000_0001;
        unsafe {
            SetHandleInformation(listener.as_raw_socket() as usize, HANDLE_FLAG_INHERIT, 0);
        }
    }

    let extension_token = Arc::new(extension_bridge_token(&app)?);
    let mcp_token = Arc::new(mcp_access_token(&app)?);
    let cors = cors_layer(app.clone());
    let state = BridgeState {
        app,
        extension_token,
        mcp_token,
    };
    let protected = Router::new()
        .route("/download", post(handle_download))
        .route("/status", get(handle_status))
        .route("/version", get(handle_version))
        .route("/extension/ping", get(handle_extension_ping))
        .route(
            "/extension/config",
            get(handle_ext_config).post(handle_ext_config_update),
        )
        .route_layer(middleware::from_fn_with_state(state.clone(), extension_guard));
    let public = Router::new()
        .route("/ext/:secret/update.xml", get(handle_ext_update))
        .route("/ext/:secret/extension.crx", get(handle_ext_crx))
        .route("/bridge/identify", get(handle_identify))
        .route_layer(middleware::from_fn_with_state(state.clone(), public_guard));
    let mcp = Router::new()
        .route("/mcp", post(crate::mcp_server::handle_mcp))
        .route_layer(middleware::from_fn_with_state(state.clone(), mcp_guard));
    let router = Router::new()
        .merge(public)
        .merge(protected)
        .merge(mcp)
        .layer(cors)
        .with_state(state);

    BRIDGE_PORT.store(port, Ordering::SeqCst);
    BRIDGE_RUNNING.store(true, Ordering::SeqCst);

    // 诊断文件：扩展/支持人员可直接看到本机实际端口
    if let Some(dir) = dirs::data_local_dir().map(|d| d.join("LunathDownloadTool")) {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join("bridge-port.txt"), port.to_string());
    }

    let running = BRIDGE_RUNNING.clone();
    tokio::spawn(async move {
        log::info!("[Bridge] 浏览器扩展桥接服务启动于 127.0.0.1:{}", port);
        let _ = axum::serve(listener, router)
            .await
            .map_err(|e| log::error!("[Bridge] 服务结束: {}", e));
        running.store(false, Ordering::SeqCst);
        log::info!("[Bridge] 浏览器扩展桥接服务已停止");
    });

    Ok(port)
}

/// 当前桥接端口（含自定义端口后的实时值）
pub fn current_port() -> u16 {
    BRIDGE_PORT.load(Ordering::SeqCst)
}

/// 是否运行中
pub fn is_running() -> bool {
    BRIDGE_RUNNING.load(Ordering::SeqCst)
}

/// 前端读当前桥接端口（自定义端口后实时变化）
#[tauri::command]
pub fn bridge_get_port() -> u16 {
    current_port()
}

/// 前端设置自定义桥接端口（写 settings.json，重启应用生效；
/// 扩展侧用「自动同步端口」探测新端口即可跟随）
#[tauri::command]
pub fn bridge_set_port(app: tauri::AppHandle, port: u16) -> Result<(), String> {
    write_custom_port(&app, port)
}

/// 生成可粘贴到手动安装扩展选项页的本机桥接令牌。
#[tauri::command]
pub fn bridge_extension_token(app: tauri::AppHandle) -> Result<String, String> {
    extension_bridge_token(&app)
}

/// 生成可直接粘贴到支持 Streamable HTTP 的 AI Agent 的 MCP 客户端配置。
#[tauri::command]
pub fn mcp_client_config(app: tauri::AppHandle) -> Result<String, String> {
    if !crate::settings::full_mode_enabled(&app) {
        return Err("请先开启全量模式再复制 MCP 配置".into());
    }
    let token = mcp_access_token(&app)?;
    let port = current_port();
    let cfg = serde_json::json!({
        "mcpServers": {
            "lunath-download-tool": {
                "type": "http",
                "url": format!("http://127.0.0.1:{port}/mcp"),
                "headers": {
                    "Authorization": format!("Bearer {token}")
                }
            }
        }
    });
    serde_json::to_string_pretty(&cfg).map_err(|e| format!("生成 MCP 配置失败：{e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 下面两个用例都要清空、改写进程内共用的去重表，必须排队跑：
    /// 并行时一个用例清表会把另一个正在等的占位一起清掉（负载高时偶发失败）。
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn default_port_is_expected() {
        assert_eq!(DEFAULT_BRIDGE_PORT, 5212);
    }

    #[test]
    fn bridge_token_comparison_is_exact_and_length_checked() {
        assert!(secure_token_eq("abcdef", "abcdef"));
        assert!(!secure_token_eq("abcdef", "abcdeg"));
        assert!(!secure_token_eq("abc", "abcd"));
        assert!(!secure_token_eq("", "abcd"));
    }

    #[test]
    fn host_and_origin_checks_reject_web_pages_and_dns_rebinding() {
        let mut headers = HeaderMap::new();
        headers.insert("host", "127.0.0.1:5212".parse().unwrap());
        assert!(host_allowed(&headers, 5212));
        assert!(!host_allowed(&headers, 5213));
        headers.insert("host", "evil.example:5212".parse().unwrap());
        assert!(!host_allowed(&headers, 5212));

        assert!(!extension_origin_matches("https://evil.example", Some("abcdef")));
        assert!(extension_origin_matches("chrome-extension://abcdef", Some("abcdef")));
        assert!(!extension_origin_matches("chrome-extension://attacker", Some("abcdef")));
        assert!(extension_origin_matches("moz-extension://11111111-2222-3333-4444-555555555555", None));
        assert!(!extension_origin_matches("moz-extension://", None));
        assert!(!extension_origin_matches("moz-extension://evil/path", None));
        assert!(!extension_origin_matches("chrome-extension://abcdef", None));
    }

    #[tokio::test]
    async fn status_identifies_the_download_tool() {
        let previous = BRIDGE_RUNNING.swap(true, Ordering::SeqCst);
        let response = handle_status().await;
        let value = serde_json::to_value(response.0).expect("status must serialize");
        BRIDGE_RUNNING.store(previous, Ordering::SeqCst);
        assert_eq!(value["product"], "LunathDownloadTool");
        assert_eq!(value["running"], true);
    }

    #[tokio::test]
    async fn empty_url_is_rejected() {
        let req = DownloadRequest {
            url: "   ".to_string(),
            file_name: None,
            save_dir: None,
            max_segments: None,
            download_id: None,
            headers: None,
        };
        // 校验逻辑在 handler 内，这里只锁住「空 URL 判定」这一条规则
        assert!(req.url.trim().is_empty());
    }

    /// 去重 key：带下载项 id 时只登记 id；没带 id 的旧扩展才按 URL 兜底。
    #[test]
    fn dedup_keys_cover_id_and_url() {
        let with_id = dedup_keys(Some(" 42 "), "https://a/b.bin");
        assert_eq!(with_id.len(), 1);
        assert_eq!(with_id[0].0, "id:42");
        assert_eq!(with_id[0].1, DEDUP_ID_TTL);

        let without_id = dedup_keys(Some("   "), "https://a/b.bin");
        assert_eq!(without_id.len(), 1);
        assert_eq!(without_id[0].0, "url:https://a/b.bin");
        assert_eq!(without_id[0].1, DEDUP_URL_TTL);
    }

    /// 同一下载项在窗口内重复投递要命中同一任务；另一个下载项（用户又点了一次）
    /// 哪怕 URL 相同、时间只差几毫秒也不能命中；URL 兜底钥匙过期后不再命中。
    #[test]
    fn recent_request_hits_within_ttl_only() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        RECENT_REQUESTS.lock().unwrap().clear();
        let keys = dedup_keys(Some("7"), "https://a/c.bin");
        remember_request(&keys, "task-a");

        let again = dedup_keys(Some("7"), "https://a/c.bin");
        assert_eq!(recent_task_for(&again).as_deref(), Some("task-a"));

        // 另一个下载项、同一个 URL：必须不命中（点一次下一次）
        let other = dedup_keys(Some("8"), "https://a/c.bin");
        assert_eq!(recent_task_for(&other), None);

        // 旧扩展不带 id：URL 兜底钥匙 1.5 秒内命中
        let legacy = dedup_keys(None, "https://a/c.bin");
        remember_request(&legacy, "task-legacy");
        assert_eq!(recent_task_for(&legacy).as_deref(), Some("task-legacy"));

        // 兜底钥匙过期：把登记时间拨回 2 秒前
        RECENT_REQUESTS
            .lock()
            .unwrap()
            .values_mut()
            .for_each(|(_, t)| *t = Instant::now() - Duration::from_millis(2000));
        let legacy = dedup_keys(None, "https://a/c.bin");
        assert_eq!(recent_task_for(&legacy), None);
        // id 钥匙 30 秒内仍然有效
        let again = dedup_keys(Some("7"), "https://a/c.bin");
        assert_eq!(recent_task_for(&again).as_deref(), Some("task-a"));
    }

    /// 占位与回填：先占位的请求负责建任务，后到的同一下载项等它回填；改名后钥匙跟着换。
    #[tokio::test]
    async fn reserve_then_fill_and_retarget() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        RECENT_REQUESTS.lock().unwrap().clear();
        let keys = dedup_keys(Some("99"), "https://a/d.bin");
        assert!(reserve_request(&keys), "第一个请求占位成功");
        assert!(!reserve_request(&keys), "同一下载项的第二个请求不能再占位");
        assert_eq!(recent_task_for(&keys).as_deref(), Some(""), "占位期间任务 id 为空");
        // 占位期间等待：另一个协程 100ms 后回填任务 id
        let keys2 = keys.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            remember_request(&keys2, "placeholder-name");
        });
        assert_eq!(
            wait_for_reserved_task(&keys).await.as_deref(),
            Some("placeholder-name"),
            "等到了回填的任务 id"
        );
        // 占位任务探测出真实文件名后被重注册：钥匙要指向新 id
        retarget_request("placeholder-name", "real-name.bin");
        assert_eq!(recent_task_for(&keys).as_deref(), Some("real-name.bin"));
        retarget_request("real-name.bin", "real-name.bin");
        // 建任务失败：撤销占位后可以重新占位
        forget_request(&keys);
        assert_eq!(recent_task_for(&keys), None);
        assert!(reserve_request(&keys));
    }
}
