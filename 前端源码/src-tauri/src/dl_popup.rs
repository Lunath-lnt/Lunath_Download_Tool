//! 下载进度展示窗口：NDM 式任务弹窗 + 鼠标穿透悬浮窗
//!
//! 两种形态（设置里二选一，可关）：
//! - popup：每个下载任务一个独立小窗口（标题栏文件名 / 进度条 / 分段块 /
//!   暂停继续取消），类似 Neat Download Manager 的下载页。浏览器扩展交来的
//!   任务自动弹出，主窗口保持不动 —— 下载不再把整个主界面拽到前台。
//! - float：聚合悬浮窗，常驻屏幕右下角、鼠标穿透（WS_EX_TRANSPARENT），
//!   只展示总速度与各任务迷你进度条，不挡鼠标操作。
//!
//! 设置键（settings.json，前端下载器页写入）：
//! - `accel_progress_mode`: "popup" | "float" | "off"（默认 popup）
//! - `accel_float_enabled`: bool（悬浮窗开关；两种形态独立，float 开着就一直显示）

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use tauri::Emitter;
use tauri::Manager;

/// 全项目窗口共用的 WebView2 启动参数（与 tauri.conf.json / 既有窗口构造逐字一致）。
/// 本项目窗口的 WebView2 环境要求参数一致，不一致会导致窗口创建失败。
const WINDOW_BROWSER_ARGS: &str = "--disable-features=MediaSessionService,HardwareMediaKeyHandling,msWebOOUI,msPdfOOUI,msSmartScreenProtection,msEdgeAutofill,msEdgeShopping,msEdgeWallet --autoplay-policy=no-user-gesture-required --disable-background-networking --disable-client-side-phishing-detection --disable-component-update --disable-default-apps --disable-backgrounding-occluded-windows --disable-renderer-backgrounding --disable-extensions --disable-sync";

/// 悬浮窗当前是否应该显示（启动恢复 + 设置开关共用）
static FLOAT_ENABLED: AtomicBool = AtomicBool::new(false);

/// 弹窗级联偏移序号：递增计数器，避免窗口关闭后基准回退造成位置跳动
static POPUP_SEQ: AtomicU32 = AtomicU32::new(0);

/// 进度展示模式读取（默认 popup）
fn progress_mode(app: &tauri::AppHandle) -> String {
    match crate::settings::read_settings_value(app, "accel_progress_mode") {
        Some(serde_json::Value::String(s)) => match s.as_str() {
            "popup" | "float" | "off" => s.to_string(),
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

/// 现在是否该弹窗：桥接来源的任务始终弹（用户不在主窗口前，浏览器发起的下载
/// 需要一个独立窗口告诉他进度）；界面手动加的任务只在主窗口不可见时才弹 ——
/// 主窗口就在眼前时再叠一层小窗只会挡住界面。
fn should_show_popup(app: &tauri::AppHandle, source: &str) -> bool {
    source == "bridge" || {
        // 主窗口可能被最小化或尚未显示，兜底看一眼 OS 真实可见性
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
    // float 模式下有聚合悬浮窗，新任务不再叠独立弹窗
    if mode == "float" {
        ensure_float_window(app);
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
        // 10：紧凑尺寸 —— 内容即所需，去掉大片空白
        .inner_size(460.0, 420.0)
        .min_inner_size(410.0, 330.0)
        .decorations(false)
        .resizable(true)
        .maximizable(false)
        .skip_taskbar(false)
        .shadow(true)
        .additional_browser_args(WINDOW_BROWSER_ARGS);

    // 第一个窗口居中；多个任务同时到达时每窗错开 26px，看得清是分开的两个下载
    let builder = if idx > 0.0 {
        builder.position(160.0 + idx * 26.0, 120.0 + idx * 26.0)
    } else {
        builder.center()
    };

    let win = builder.build().map_err(|e| e.to_string())?;
    // 用户指定下载窗口物理 580x520（125% 屏 = 逻辑 464x416，与旧 460x420 基本一致）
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
// 悬浮窗（鼠标穿透）
// ---------------------------------------------------------------------------

/// 确保悬浮窗存在并显示（已存在则只显示，不重建）
pub fn ensure_float_window(app: &tauri::AppHandle) {
    FLOAT_ENABLED.store(true, Ordering::SeqCst);
    if let Some(win) = app.get_webview_window("accel-float") {
        let _ = win.show();
        return;
    }
    let builder = tauri::WebviewWindowBuilder::new(
        app,
        "accel-float",
        tauri::WebviewUrl::App("/accel-float".into()),
    )
    .title("Lunath Download Tool 下载悬浮窗")
    .inner_size(300.0, 78.0)
    .decorations(false)
    .resizable(false)
    .maximizable(false)
    .transparent(true)
    .always_on_top(true)
    .skip_taskbar(true)
    .shadow(false)
    .visible(true)
    .additional_browser_args(WINDOW_BROWSER_ARGS);

    match builder.build() {
        Ok(win) => {
            let _ = win.set_ignore_cursor_events(true);
            place_bottom_right(app, &win);
            log::info!("[dl-popup] 下载悬浮窗已创建（鼠标穿透）");
        }
        Err(e) => log::warn!("[dl-popup] 悬浮窗创建失败: {}", e),
    }
}

/// 悬浮窗放回主屏右下角（工作区内、任务栏上方留白）
#[cfg(windows)]
fn place_bottom_right(
    _app: &tauri::AppHandle,
    win: &tauri::WebviewWindow,
) {
    use tauri::PhysicalPosition;
    if let Ok(Some(monitor)) = win.current_monitor() {
        let msize = monitor.size();
        let mpos = monitor.position();
        let scale = monitor.scale_factor();
        // 窗口逻辑尺寸 300x78 → 物理尺寸
        let w = (300.0 * scale) as i32;
        let h = (78.0 * scale) as i32;
        let x = mpos.x + msize.width as i32 - w - 24;
        let y = mpos.y + msize.height as i32 - h - 96;
        let _ = win.set_position(PhysicalPosition::new(x, y));
    }
}

#[cfg(not(windows))]
fn place_bottom_right(
    _app: &tauri::AppHandle,
    _win: &tauri::WebviewWindow,
) {
}

/// 关闭悬浮窗
pub fn hide_float_window(app: &tauri::AppHandle) {
    FLOAT_ENABLED.store(false, Ordering::SeqCst);
    if let Some(win) = app.get_webview_window("accel-float") {
        let _ = win.close();
    }
}

/// 启动时恢复：进度展示模式是 float 就显示悬浮窗（后台静默，跟随任务数据）
pub fn restore_float_if_enabled(app: &tauri::AppHandle) {
    let enabled = progress_mode(app) == "float";
    if enabled {
        ensure_float_window(app);
    }
}

// ---------------------------------------------------------------------------
// Tauri 命令
// ---------------------------------------------------------------------------

/// 手动打开某个任务的弹窗（下载器页「弹窗预览」按钮/任务卡双击等场景）
#[tauri::command]
pub fn accel_popup_open(app: tauri::AppHandle, id: String, file_name: String) -> Result<(), String> {
    let mode = progress_mode(&app);
    if mode == "off" {
        return Err("下载进度展示已设为「不展示」，请先在下载器设置里开启".into());
    }
    ensure_popup_window(&app, &id, &file_name)
}

/// 手动关闭某个任务的弹窗
#[tauri::command]
pub fn accel_popup_close(app: tauri::AppHandle, id: String) -> Result<(), String> {
    close_task_popup(&app, &id);
    Ok(())
}

/// 悬浮窗开关：写入进度展示模式（float = 开悬浮窗），单一事实来源是
/// `accel_progress_mode`，不再维护第二个键，避免两个设置互相打架。
#[tauri::command]
pub fn accel_float_set_enabled(app: tauri::AppHandle, enable: bool) -> Result<(), String> {
    let mode = if enable { "float" } else { "off" };
    crate::settings::save_settings_value(&app, "accel_progress_mode", serde_json::json!(mode));
    if enable {
        ensure_float_window(&app);
    } else {
        hide_float_window(&app);
    }
    Ok(())
}

#[tauri::command]
pub fn accel_float_get_enabled() -> bool {
    FLOAT_ENABLED.load(Ordering::SeqCst)
}

/// 进度展示模式写入（前端设置卡调用；读侧在 progress_mode）
#[tauri::command]
pub fn accel_progress_mode_set(app: tauri::AppHandle, mode: String) -> Result<(), String> {
    if !matches!(mode.as_str(), "popup" | "float" | "off") {
        return Err(format!("未知模式: {}", mode));
    }
    crate::settings::save_settings_value(&app, "accel_progress_mode", serde_json::json!(mode));
    // 切到 float 立即生效；切走时收掉悬浮窗（mode 是唯一开关，无第二份状态）
    if mode == "float" {
        ensure_float_window(&app);
    } else {
        hide_float_window(&app);
    }
    Ok(())
}

/// 任务移除广播（弹窗页据此关闭自己）
pub fn emit_task_removed<R: tauri::Runtime>(app: &tauri::AppHandle<R>, id: &str) {
    let _ = app.emit("accel-task-removed", id);
}




