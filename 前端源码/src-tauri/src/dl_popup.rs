//! 下载进度展示窗口。
//!
//! 形态（设置里二选一，可关）：
//! - popup：每个下载任务一个独立小窗（NDM 式），标题栏是文件名，
//!   下面有状态/大小/速度/剩余时间/分段块进度条/暂停继续取消。
//!   浏览器扩展交来的任务自动弹窗，主窗口保持不动。
//! - off：不弹任何窗口，进度只在下载器页面看。
//!
//! 设置键（settings.json）：`accel_progress_mode` = "popup" | "off"（默认 popup）。

use std::sync::atomic::{AtomicU32, Ordering};
use tauri::Emitter;
use tauri::Manager;

/// 全项目窗口共用的 WebView2 启动参数（与 tauri.conf.json 逐字一致）。
/// 不一致会导致 WebView2 环境不匹配、窗口创建失败。
const WINDOW_BROWSER_ARGS: &str = "--disable-features=MediaSessionService,HardwareMediaKeyHandling,msWebOOUI,msPdfOOUI,msSmartScreenProtection,msEdgeAutofill,msEdgeShopping,msEdgeWallet --autoplay-policy=no-user-gesture-required --disable-background-networking --disable-client-side-phishing-detection --disable-component-update --disable-default-apps --disable-backgrounding-occluded-windows --disable-renderer-backgrounding --disable-extensions --disable-sync";

/// 弹窗级联偏移序号：递增计数器，避免窗口关闭后基准回退造成位置跳动
static POPUP_SEQ: AtomicU32 = AtomicU32::new(0);

/// 进度展示模式读取（默认 popup）
fn progress_mode(app: &tauri::AppHandle) -> String {
    match crate::settings::read_settings_value(app, "accel_progress_mode") {
        Some(serde_json::Value::String(s)) => match s.as_str() {
            "popup" | "off" => s.to_string(),
            _ => "popup".to_string(),
        },
        _ => "popup".to_string(),
    }
}

/// 任务 ID → 窗口 label。任务 ID 是去重后的文件名（可能含非法字符），
/// 统一 hash 成短标签，同一任务天然幂等（不会重复开窗）。
fn popup_label(task_id: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325; // FNV-1a
    for b in task_id.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("dlpop-{:016x}", hash)
}

/// 现在是否该弹窗：桥接来源的任务始终弹（用户不在主窗口前，
/// 浏览器发起的下载需要一个独立窗口告诉他进度）；
/// 界面手动加的任务只在主窗口不可见时才弹 —— 主窗口就在眼前时再叠一层只会挡界面。
fn should_show_popup(app: &tauri::AppHandle, source: &str) -> bool {
    source == "bridge" || {
        app.get_webview_window("main")
            .map(|w| !w.is_visible().unwrap_or(false) || w.is_minimized().unwrap_or(false))
            .unwrap_or(false)
    }
}

/// 为新任务打开下载弹窗（幂等：同一任务只开一个，重复调用聚焦到已有窗口）
pub fn show_task_popup(
    app: &tauri::AppHandle,
    task_id: &str,
    file_name: &str,
    source: &str,
) {
    let mode = progress_mode(app);
    if mode == "off" {
        return;
    }
    if !should_show_popup(app, source) {
        return;
    }
    if let Err(e) = ensure_popup_window(app, task_id, file_name) {
        log::warn!("[dl-popup] 打开下载弹窗失败: {}", e);
    }
}

fn ensure_popup_window(
    app: &tauri::AppHandle,
    task_id: &str,
    file_name: &str,
) -> Result<(), String> {
    use tauri::{WebviewUrl, WebviewWindowBuilder};

    let label = popup_label(task_id);
    if let Some(win) = app.get_webview_window(&label) {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
        return Ok(());
    }

    let query = format!("/dl-popup?id={}", urlencoding::encode(task_id));
    // 级联偏移用递增序号：窗口关掉后序号不回退，位置不会跳
    let idx = POPUP_SEQ.fetch_add(1, Ordering::Relaxed) as f64;
    let builder = WebviewWindowBuilder::new(app, &label, WebviewUrl::App(query.into()))
        .title(file_name)
        .inner_size(460.0, 420.0)
        .min_inner_size(410.0, 330.0)
        .decorations(false)
        .resizable(true)
        .maximizable(false)
        .skip_taskbar(false)
        .shadow(true)
        .additional_browser_args(WINDOW_BROWSER_ARGS);

    let builder = if idx > 0.0 {
        builder.position(160.0 + idx * 26.0, 120.0 + idx * 26.0)
    } else {
        builder.center()
    };

    let win = builder.build().map_err(|e| e.to_string())?;
    let _ = win.set_size(tauri::PhysicalSize::new(580, 520));
    let _ = win.show();
    let _ = win.set_focus();
    // 弹出瞬间置顶一下（约 800ms）确保被看见，随后放开 —— 持续置顶会打扰别的操作
    let _ = win.set_always_on_top(true);
    let win2 = win.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(800));
        let _ = win2.set_always_on_top(false);
    });
    Ok(())
}

/// 关闭某个任务的弹窗（任务被移除时由前端触发命令）
pub fn close_task_popup(app: &tauri::AppHandle, task_id: &str) {
    let label = popup_label(task_id);
    if let Some(win) = app.get_webview_window(&label) {
        let _ = win.close();
    }
}

// ---------------------------------------------------------------------------
// Tauri 命令
// ---------------------------------------------------------------------------

/// 手动打开某个任务的弹窗（下载器页「弹窗预览」按钮等场景）
#[tauri::command]
pub fn accel_popup_open(app: tauri::AppHandle, id: String, file_name: String) -> Result<(), String> {
    let mode = progress_mode(&app);
    if mode == "off" {
        return Err("下载进度展示已设为「不展示」，请先在设置里开启".into());
    }
    ensure_popup_window(&app, &id, &file_name)
}

/// 手动关闭某个任务的弹窗
#[tauri::command]
pub fn accel_popup_close(app: tauri::AppHandle, id: String) -> Result<(), String> {
    close_task_popup(&app, &id);
    Ok(())
}

/// 进度展示模式写入（前端设置卡调用；读侧在 progress_mode）
#[tauri::command]
pub fn accel_progress_mode_set(app: tauri::AppHandle, mode: String) -> Result<(), String> {
    if !matches!(mode.as_str(), "popup" | "off") {
        return Err(format!("未知模式: {}", mode));
    }
    crate::settings::save_settings_value(&app, "accel_progress_mode", serde_json::json!(mode));
    Ok(())
}

/// 任务移除广播（弹窗页据此关闭自己）
pub fn emit_task_removed<R: tauri::Runtime>(app: &tauri::AppHandle<R>, id: &str) {
    let _ = app.emit("accel-task-removed", id);
}
