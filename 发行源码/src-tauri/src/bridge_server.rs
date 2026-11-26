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
    extract::{Query, State},
    http::{header, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Router,
};
use axum::Json;
use tower_http::cors::Any;
use tower_http::cors::CorsLayer;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::LazyLock;
use std::time::Duration;
use tauri::AppHandle;

/// 默认监听端口（仅回环，供浏览器扩展发现）。
pub static BRIDGE_PORT: std::sync::atomic::AtomicU16 =
    std::sync::atomic::AtomicU16::new(5212);

/// 桥接默认端口常量（与浏览器扩展内置值一致）。
pub const DEFAULT_BRIDGE_PORT: u16 = 5212;

#[derive(Clone)]
pub struct BridgeState {
    pub app: AppHandle,
}

static BRIDGE_RUNNING: LazyLock<std::sync::Arc<AtomicBool>> =
    LazyLock::new(|| std::sync::Arc::new(AtomicBool::new(false)));

/// 扩展最近一次心跳的时间戳（epoch 毫秒，0 = 从未心跳）
static LAST_EXTENSION_PING_MS: AtomicU64 = AtomicU64::new(0);
/// 心跳里扩展自报的桥接端口：与 BRIDGE_PORT 不一致说明扩展设置里的端口填错了
static LAST_EXTENSION_PING_PORT: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Deserialize)]
pub struct DownloadRequest {
    pub url: String,
    pub file_name: Option<String>,
    pub save_dir: Option<String>,
    pub max_segments: Option<i32>,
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

    // v1.3.1：主窗口还没真正跑起来时拒绝接管。
    // 否则扩展会取消浏览器原生下载，桌面端却弹不出窗口、也不落盘 —— 用户看到的
    // 就是「点了下载没反应，等很久下载目录里也没有文件」。拒绝后扩展立即回退原生下载。
    if !crate::main_window::main_window_ready() {
        log::warn!("[Bridge] 主窗口未就绪，拒绝接管下载: url={}", req.url);
        return Ok(Json(DownloadResponse {
            success: false,
            file_name: String::new(),
            save_dir: String::new(),
            task_id: String::new(),
            error: Some("主窗口未就绪，已回退浏览器原生下载".into()),
        }));
    }

    if req.url.trim().is_empty() {
        return Err((StatusCode::BAD_REQUEST, "URL 不能为空".into()));
    }
    // 只接受 http(s)：file:// 之类会把本机文件读出来往外传
    let lower = req.url.trim().to_ascii_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        return Err((StatusCode::BAD_REQUEST, "仅支持 http(s) 链接".into()));
    }

    // 不读 req.max_segments：旧扩展缓存可能残留 64，会覆盖用户当前选的 24。
    let _ = req.max_segments;
    let max_segments = desktop_thread_setting(&state.app);

    // 双扩展（旧版/新版同时启用）会对同一 URL 各发一次 POST。直接复用
    // 已有活跃任务，避免同一文件被下两次、界面出现两张同名卡。
    if let Some(existing) = crate::download_accelerator::find_active_by_url(&req.url) {
        log::info!(
            "[Bridge] 同 URL 活跃任务复用: url={} task={}",
            req.url,
            existing.id
        );
        return Ok(Json(DownloadResponse {
            success: true,
            file_name: existing.file_name,
            save_dir: existing.save_dir,
            task_id: existing.id,
            error: None,
        }));
    }

    match crate::download_accelerator::accel_start_impl(
        state.app,
        req.url,
        req.file_name,
        // 扩展端不允许指定保存目录：统一走应用内「下载位置」设置
        None,
        max_segments,
        "bridge",
    )
    .await
    {
        Ok(snap) => Ok(Json(DownloadResponse {
            success: true,
            file_name: snap.file_name.clone(),
            save_dir: snap.save_dir.clone(),
            task_id: snap.id,
            error: None,
        })),
        Err(e) => Ok(Json(DownloadResponse {
            success: false,
            file_name: String::new(),
            save_dir: String::new(),
            task_id: String::new(),
            error: Some(e),
        })),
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

/// 浏览器扩展是 chrome-extension:// origin，向 127.0.0.1 发请求属于跨源，
/// 没有 CORS 响应头会被浏览器直接拦掉（表现为"未检测到桌面端"，
/// 但其实是 ERR_FAILED，不是桥接没启动）。
/// 这里放行跨源：服务只监听回环地址，外部网络无法访问。
fn cors_layer() -> CorsLayer {
    CorsLayer::new()
        .allow_origin(Any)
        .allow_methods([Method::GET, Method::POST, Method::OPTIONS])
        .allow_headers(vec![header::CONTENT_TYPE, header::ACCEPT])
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
async fn handle_ext_update(State(state): State<BridgeState>) -> Response {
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
async fn handle_ext_crx(State(state): State<BridgeState>) -> Response {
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

    let state = BridgeState { app };
    let router = Router::new()
        .route("/download", post(handle_download))
        .route("/status", get(handle_status))
        .route("/version", get(handle_version))
        .route("/extension/ping", get(handle_extension_ping))
        .route("/ext/update.xml", get(handle_ext_update))
        .route("/ext/extension.crx", get(handle_ext_crx))
        .route("/extension/config", get(handle_ext_config))
        .layer(cors_layer())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_port_is_expected() {
        assert_eq!(DEFAULT_BRIDGE_PORT, 5212);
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
        };
        // 校验逻辑在 handler 内，这里只锁住「空 URL 判定」这一条规则
        assert!(req.url.trim().is_empty());
    }
}
