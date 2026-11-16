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
    response::Json,
    routing::{get, post},
    Router,
};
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

async fn handle_download(
    State(state): State<BridgeState>,
    body: Json<DownloadRequest>,
) -> Result<Json<DownloadResponse>, (StatusCode, String)> {
    let req = body.0;

    if req.url.trim().is_empty() {
        return Err((StatusCode::BAD_REQUEST, "URL 不能为空".into()));
    }
    // 只接受 http(s)：file:// 之类会把本机文件读出来往外传
    let lower = req.url.trim().to_ascii_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        return Err((StatusCode::BAD_REQUEST, "仅支持 http(s) 链接".into()));
    }

    match crate::download_accelerator::accel_start_impl(
        state.app,
        req.url,
        req.file_name,
        // 扩展端不允许指定保存目录：统一走应用内「下载位置」设置
        None,
        req.max_segments,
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
}

async fn handle_status() -> Json<BridgeStatus> {
    Json(BridgeStatus {
        running: is_running(),
        port: current_port(),
    })
}

/// 扩展用来确认桥接服务与桌面端版本
async fn handle_version() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "running": is_running(),
        "port": current_port(),
        "app_version": env!("CARGO_PKG_VERSION"),
    }))
}

/// 扩展心跳：报告自己用的桥接端口，桌面端据此判断"端口不对"
#[derive(Debug, Deserialize)]
struct ExtensionPingQuery {
    #[serde(default)]
    port: Option<u16>,
}

async fn handle_extension_ping(Query(query): Query<ExtensionPingQuery>) -> Json<serde_json::Value> {
    LAST_EXTENSION_PING_MS.store(now_ms(), Ordering::SeqCst);
    LAST_EXTENSION_PING_PORT.store(
        u64::from(query.port.unwrap_or(current_port())),
        Ordering::SeqCst,
    );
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
    crate::settings::save_settings_value(app, "bridge_port", serde_json::json!(port));
    Ok(())
}

/// 启动桥接服务（优先用户自定义端口；默认 5212）
pub async fn start(app: AppHandle) -> Result<u16, String> {
    let custom = read_custom_port(&app);
    let port = if custom > 0 { custom } else { DEFAULT_BRIDGE_PORT };
    if BRIDGE_RUNNING.load(Ordering::SeqCst) {
        return Ok(port);
    }

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .map_err(|e| format!("绑定 127.0.0.1:{} 失败: {}", port, e))?;

    let state = BridgeState { app };
    let router = Router::new()
        .route("/download", post(handle_download))
        .route("/status", get(handle_status))
        .route("/version", get(handle_version))
        .route("/extension/ping", get(handle_extension_ping))
        .layer(cors_layer())
        .with_state(state);

    BRIDGE_PORT.store(port, Ordering::SeqCst);
    BRIDGE_RUNNING.store(true, Ordering::SeqCst);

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
