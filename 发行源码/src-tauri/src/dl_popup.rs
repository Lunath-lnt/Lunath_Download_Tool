//! 下载进度展示窗口（NDM 式，独立窗口/任务）。
//!
//! 设计（v1.3.1 起，去掉窗口复用池的竞态）：
//! - 应用启动预建 **1 个** 隐藏的下载窗（只给第一个任务用），页面挂载完成后
//!   任务到来直接 show，窗口出现即有内容。
//! - 之后每个任务一个独立窗口；关闭即销毁，不再把窗口改派给别的任务。
//!   旧池化实现会因 reset/assign 竞态出现同任务 2~3 个窗、旧任务内容回灌、
//!   以及关窗时其他窗口白屏。
//! - 新窗在页面 ready 前保持隐藏（避免先闪一块纯白），ready 后由命令显示。
//!
//! 设置键（settings.json）：`accel_progress_mode` = "popup" | "off"。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{LazyLock, Mutex};
use tauri::Emitter;
use tauri::Manager;

/// 全项目窗口共用的 WebView2 启动参数（与 tauri.conf.json 逐字一致）。
pub const WINDOW_BROWSER_ARGS: &str = "--disable-features=MediaSessionService,HardwareMediaKeyHandling,msWebOOUI,msPdfOOUI,msSmartScreenProtection,msEdgeAutofill,msEdgeShopping,msEdgeWallet --autoplay-policy=no-user-gesture-required --disable-background-networking --disable-client-side-phishing-detection --disable-component-update --disable-default-apps --disable-backgrounding-occluded-windows --disable-renderer-backgrounding --disable-extensions --disable-sync";

/// 级联窗口序号（位置错开）。
static POPUP_SEQ: AtomicU32 = AtomicU32::new(0);

/// 窗口 label → 待领取的任务数据（页面挂载时查询）。
static ASSIGN: LazyLock<Mutex<HashMap<String, PopupAssignment>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// 任务 id → 窗口 label（同一任务只开一个窗；空串 = 正在建窗）。
static TASK_LABEL: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// 已回报页面脚本就绪的窗口 label。
static READY: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

/// 预建但还没派任务的空闲窗口 label（一次性消费，不回收复用）。
static IDLE: LazyLock<Mutex<Vec<String>>> = LazyLock::new(|| Mutex::new(Vec::new()));

/// 是否已经预建过空闲窗（失败可重试）。
static PREWARM_DONE: AtomicBool = AtomicBool::new(false);

/// 正在短暂置顶的窗口，避免重复调用提前结束前台展示。
static FOREGROUND: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

fn show_popup_in_foreground<R: tauri::Runtime>(app: &tauri::AppHandle<R>, label: &str) {
    let Some(win) = app.get_webview_window(label) else {
        return;
    };
    let _ = win.show();
    let _ = win.unminimize();
    if !FOREGROUND.lock().unwrap().insert(label.to_string()) {
        return;
    }
    if win.set_always_on_top(true).is_err() {
        FOREGROUND.lock().unwrap().remove(label);
        return;
    }
    let reset_app = app.clone();
    let reset_label = label.to_string();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(1));
        if let Some(win) = reset_app.get_webview_window(&reset_label) {
            let _ = win.set_always_on_top(false);
        }
        FOREGROUND.lock().unwrap().remove(&reset_label);
    });
}

#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PopupAssignment {
    pub task_id: String,
    pub name: String,
    pub url: String,
    pub t0: i64,
    pub dark: bool,
    pub lang: String,
}

fn progress_mode(app: &tauri::AppHandle) -> String {
    match crate::settings::read_settings_value(app, "accel_progress_mode") {
        Some(serde_json::Value::String(s)) => match s.as_str() {
            "popup" | "off" => s.to_string(),
            _ => "popup".to_string(),
        },
        _ => "popup".to_string(),
    }
}

fn should_show_popup(app: &tauri::AppHandle) -> bool {
    progress_mode(app) == "popup"
}

pub fn prewarm_pool(app: &tauri::AppHandle) {
    if !should_show_popup(app) {
        return;
    }
    if PREWARM_DONE.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Err(e) = create_slot(app, true) {
        PREWARM_DONE.store(false, Ordering::SeqCst);
        log::warn!("[dl-popup] 预热窗口失败（下载时会按需创建）: {e}");
    }
}

fn next_label() -> String {
    let idx = POPUP_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("dlpop-task-{idx}")
}

/// 建一个隐藏窗口；idle=true 时放入空闲列表供第一个任务直接使用。
fn create_slot(app: &tauri::AppHandle, idle: bool) -> Result<String, String> {
    use tauri::WebviewWindowBuilder;

    let label = next_label();
    let is_dark = popup_theme_dark(app);
    let is_en = ui_is_en(app);
    let query = format!(
        "popup.html?warm=1&theme={}&lang={}",
        if is_dark { "dark" } else { "light" },
        if is_en { "en" } else { "zh" }
    );

    let builder = WebviewWindowBuilder::new(app, &label, tauri::WebviewUrl::App(query.into()))
        .title("Lunath Download Tool")
        .inner_size(480.0, 352.0)
        .min_inner_size(460.0, 336.0)
        .decorations(false)
        .resizable(true)
        .maximizable(false)
        .skip_taskbar(false)
        .visible(false)
        .shadow(true)
        .background_color(popup_bg(app))
        .additional_browser_args(WINDOW_BROWSER_ARGS);

    let win = builder.build().map_err(|e| e.to_string())?;
    let destroyed_label = label.clone();
    win.on_window_event(move |event| {
        if matches!(event, tauri::WindowEvent::Destroyed) {
            forget_label(&destroyed_label);
        }
    });

    if idle {
        IDLE.lock().unwrap().push(label.clone());
    }

    // 白屏看门狗：8 秒内页面没回报 ready → 销毁（不展示白板）。
    let watchdog_app = app.clone();
    let watchdog_label = label.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(8));
        if READY.lock().unwrap().contains(&watchdog_label) {
            return;
        }
        // 窗口已被用户关闭/取消（hide + 后台 destroy）或已被回收：不再报警。
        if watchdog_app.get_webview_window(&watchdog_label).is_none() {
            return;
        }
        log::warn!("[dl-popup] 窗口 8s 未就绪，销毁: {watchdog_label}");
        if let Some(win) = watchdog_app.get_webview_window(&watchdog_label) {
            let _ = win.destroy();
        }
        forget_label(&watchdog_label);
    });

    let _ = win.hide();
    Ok(label)
}

/// 清理 label 的所有登记（窗口销毁时调用）。
fn forget_label(label: &str) {
    log::info!("[dl-popup] forget label={label}");
    ASSIGN.lock().unwrap().remove(label);
    READY.lock().unwrap().remove(label);
    FOREGROUND.lock().unwrap().remove(label);
    IDLE.lock().unwrap().retain(|l| l != label);
    let mut map = TASK_LABEL.lock().unwrap();
    map.retain(|_, v| v != label);
}

/// 取一个空闲/新窗口；空闲列表里的窗口可能已被看门狗销毁，跳过。
fn take_window(app: &tauri::AppHandle) -> Result<String, String> {
    loop {
        let next = IDLE.lock().unwrap().pop();
        match next {
            Some(label) => {
                if app.get_webview_window(&label).is_some() {
                    return Ok(label);
                }
                forget_label(&label);
            }
            None => return create_slot(app, false),
        }
    }
}

/// 下载弹窗的位置：贴主窗口内容区，**永不覆盖左侧导航栏**。
///
/// 旧实现按屏幕绝对坐标 140 + idx*28 摆放，第一个弹窗正好压在侧边栏上；
/// 用户点「设置/下载」时点到的其实是弹窗，表现成“下载时主界面完全点不动”。
/// 这里以主窗口为基准：x 让出约 330 逻辑像素的侧边栏，y 让出标题栏；
/// 再按当前显示器边界夹取，并在多窗时轻微级联。
fn popup_position(app: &tauri::AppHandle, idx: u64) -> tauri::LogicalPosition<f64> {
    let fallback = tauri::LogicalPosition::new(
        140.0 + (idx % 8) as f64 * 28.0,
        100.0 + (idx % 8) as f64 * 28.0,
    );
    let Some(main) = app.get_webview_window("main") else {
        return fallback;
    };
    let Ok(pos) = main.outer_position() else {
        return fallback;
    };
    if pos.x < -10_000 || pos.y < -10_000 {
        return fallback;
    }
    let scale = main.scale_factor().unwrap_or(1.0);
    let cascade = (idx % 6) as f64 * 26.0 * scale;
    let mut x = pos.x as f64 + 330.0 * scale + cascade;
    let mut y = pos.y as f64 + 64.0 * scale + cascade;
    if let Ok(Some(monitor)) = main.current_monitor() {
        let mp = monitor.position();
        let ms = monitor.size();
        let max_x = mp.x as f64 + ms.width as f64 - 496.0 * scale - 8.0;
        let max_y = mp.y as f64 + ms.height as f64 - 372.0 * scale - 8.0;
        x = x.max(mp.x as f64 + 8.0).min(max_x.max(mp.x as f64 + 8.0));
        y = y.max(mp.y as f64 + 8.0).min(max_y.max(mp.y as f64 + 8.0));
    }
    tauri::LogicalPosition::new(x / scale, y / scale)
}

fn assign_task(
    app: &tauri::AppHandle,
    task_id: &str,
    file_name: &str,
    url: &str,
    require_alive: bool,
) -> Result<String, String> {
    // 原子占位：同一任务并发 show 时只允许一个建窗。
    {
        let mut map = TASK_LABEL.lock().unwrap();
        match map.get(task_id).cloned() {
            Some(label) if !label.is_empty() => {
                drop(map);
                if app.get_webview_window(&label).is_some() {
                    show_popup_in_foreground(app, &label);
                }
                return Ok(label);
            }
            Some(_) => return Ok(String::new()),
            None => {
                map.insert(task_id.to_string(), String::new());
            }
        }
    }

    let label = match take_window(app) {
        Ok(l) => l,
        Err(e) => {
            let mut map = TASK_LABEL.lock().unwrap();
            if map.get(task_id).map(|v| v.is_empty()).unwrap_or(false) {
                map.remove(task_id);
            }
            return Err(e);
        }
    };

    if require_alive && !crate::download_accelerator::task_alive(task_id) {
        if let Some(win) = app.get_webview_window(&label) {
            let _ = win.destroy();
        }
        forget_label(&label);
        let mut map = TASK_LABEL.lock().unwrap();
        if map.get(task_id).map(|v| v.is_empty()).unwrap_or(false) {
            map.remove(task_id);
        }
        return Ok(String::new());
    }

    let assignment = PopupAssignment {
        task_id: task_id.to_string(),
        name: file_name.to_string(),
        url: url.to_string(),
        t0: now_ms(),
        dark: popup_theme_dark(app),
        lang: if ui_is_en(app) { "en" } else { "zh" }.to_string(),
    };

    log::info!(
        "[dl-popup] assign label={} task={} t0={}",
        label,
        task_id,
        assignment.t0
    );
    TASK_LABEL
        .lock()
        .unwrap()
        .insert(task_id.to_string(), label.clone());
    ASSIGN.lock().unwrap().insert(label.clone(), assignment.clone());

    let win = app
        .get_webview_window(&label)
        .ok_or_else(|| format!("窗口 {label} 不存在"))?;
    let _ = win.set_title(file_name);
    let idx = POPUP_SEQ.load(Ordering::Relaxed) as u64;
    let _ = win.set_position(popup_position(app, idx));
    // 建窗/赋值期间任务被取消：立刻销毁，不给已取消任务留鬼窗。
    if require_alive && !crate::download_accelerator::task_alive(task_id) {
        let _ = win.destroy();
        forget_label(&label);
        let mut map = TASK_LABEL.lock().unwrap();
        map.remove(task_id);
        return Ok(String::new());
    }
    // 页面 ready 前保持隐藏；ready 命令会显示。
    if READY.lock().unwrap().contains(&label) {
        show_popup_in_foreground(app, &label);
    }
    // 不再广播 assign 事件：每个弹窗按自己的 label 轮询/查询任务，
    // 避免同期多窗时“最后一个任务”串到所有窗口（同任务名双窗的根因）。
    Ok(label)
}

pub fn show_task_popup(
    app: &tauri::AppHandle,
    task_id: &str,
    file_name: &str,
    url: &str,
    _source: &str,
) {
    if !should_show_popup(app) {
        return;
    }
    if let Err(e) = assign_task(app, task_id, file_name, url, true) {
        log::warn!("[dl-popup] 打开下载弹窗失败: {e}");
    }
}

pub fn close_task_popup(app: &tauri::AppHandle, task_id: &str) {
    let label = TASK_LABEL.lock().unwrap().remove(task_id);
    log::info!("[dl-popup] close task={} label={:?}", task_id, label);
    if let Some(label) = label {
        if label.is_empty() {
            return;
        }
        ASSIGN.lock().unwrap().remove(&label);
        READY.lock().unwrap().remove(&label);
        // 先 hide 再异步 destroy：WebView2 的销毁在 Windows 上可能阻塞数百毫秒
        // 到 1 秒（用户投诉“点取消后窗口 1 秒多才消失”）。hide 是即时的，
        // 先把窗口从屏幕上拿走，真正的资源回收放到后台线程，命令立刻返回。
        if let Some(win) = app.get_webview_window(&label) {
            let _ = win.hide();
        }
        forget_label(&label);
        let destroy_app = app.clone();
        let destroy_label = label.clone();
        std::thread::spawn(move || {
            if let Some(win) = destroy_app.get_webview_window(&destroy_label) {
                let _ = win.destroy();
            }
        });
        log::info!("[dl-popup] 窗口已隐藏并转入后台销毁: {label} task={task_id}");
    }
}

/// v1.3.1：探测结束拿到真实文件名后，把已开的弹窗从占位任务 id 重绑到新 id。
///
/// 只改登记（TASK_LABEL / PopupAssignment）与窗口标题，不 show、不新建窗口：
/// 用户关掉窗口后任务仍在后台跑，改名不能把窗口重新拉起来。
pub fn rebind_task(app: &tauri::AppHandle, old_task_id: &str, new_task_id: &str, new_task_name: &str) {
    if old_task_id == new_task_id {
        return;
    }
    let label = {
        let mut map = TASK_LABEL.lock().unwrap();
        match map.remove(old_task_id) {
            Some(label) => {
                map.insert(new_task_id.to_string(), label.clone());
                label
            }
            None => String::new(),
        }
    };
    if label.is_empty() {
        log::info!("[dl-popup] rebind {old_task_id} -> {new_task_id}: 无已开窗口，跳过");
        return;
    }
    {
        let mut assign = ASSIGN.lock().unwrap();
        if let Some(a) = assign.get_mut(&label) {
            a.task_id = new_task_id.to_string();
            a.name = new_task_name.to_string();
        }
    }
    if let Some(win) = app.get_webview_window(&label) {
        let _ = win.set_title(new_task_name);
    }
    log::info!(
        "[dl-popup] rebind label={} task {} -> {} name={}",
        label,
        old_task_id,
        new_task_id,
        new_task_name
    );
}

/// 兼容旧调用（v1.3.0 的退出放行逻辑）；现在不拦截 CloseRequested。
pub fn allow_popup_close() {}

// ---------------------------------------------------------------------------
// Tauri 命令
// ---------------------------------------------------------------------------

#[tauri::command]
pub fn accel_popup_assignment(label: String) -> Option<PopupAssignment> {
    ASSIGN.lock().unwrap().get(&label).cloned()
}

#[tauri::command]
pub fn accel_popup_ready(app: tauri::AppHandle, label: String) {
    READY.lock().unwrap().insert(label.clone());
    if ASSIGN.lock().unwrap().contains_key(&label) {
        if app.get_webview_window(&label).is_some() {
            show_popup_in_foreground(&app, &label);
        }
    }
}

#[tauri::command]
pub fn accel_popup_open(app: tauri::AppHandle, id: String, file_name: String) -> Result<(), String> {
    if progress_mode(&app) == "off" {
        return Err("下载进度展示已设为「不展示」，请先在设置里开启".into());
    }
    assign_task(&app, &id, &file_name, "", false).map(|_| ())
}

#[tauri::command]
pub fn accel_popup_close(app: tauri::AppHandle, id: String) -> Result<(), String> {
    close_task_popup(&app, &id);
    Ok(())
}

#[tauri::command]
pub fn accel_progress_mode_set(app: tauri::AppHandle, mode: String) -> Result<(), String> {
    if !matches!(mode.as_str(), "popup" | "off") {
        return Err(format!("未知模式: {}", mode));
    }
    crate::settings::save_settings_value(&app, "accel_progress_mode", serde_json::json!(mode))?;
    if mode == "popup" {
        prewarm_pool(&app);
    }
    Ok(())
}

#[tauri::command]
pub fn accel_popup_timing(id: String, phase: String, ms: f64) {
    let at = now_ms();
    log::info!("[popup-timing] task={id} phase={phase} ms={ms:.1} at={at}");
    let path = std::env::temp_dir().join("lunath-popup-timing.log");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        use std::io::Write;
        let _ = writeln!(f, "{} {} {:.1} {}", id, phase, ms, at);
    }
}

pub fn emit_task_removed(app: &tauri::AppHandle, id: &str) {
    let _ = app.emit("accel-task-removed", id);
    close_task_popup(app, id);
}

fn ui_is_en(app: &tauri::AppHandle) -> bool {
    crate::settings::read_settings_value(app, "ui_language")
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .map(|s| s == "en")
        .unwrap_or(false)
}

pub(crate) fn popup_bg(app: &tauri::AppHandle) -> tauri::window::Color {
    if popup_theme_dark(app) {
        tauri::window::Color(28, 30, 36, 255)
    } else {
        tauri::window::Color(255, 255, 255, 255)
    }
}

pub(crate) fn popup_theme_dark(app: &tauri::AppHandle) -> bool {
    match crate::settings::read_settings_value(app, "theme-mode")
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .as_deref()
    {
        Some("dark") => true,
        Some("light") => false,
        _ => system_prefers_dark(),
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(windows)]
fn system_prefers_dark() -> bool {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ};
    use winreg::RegKey;
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(
            r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
            KEY_READ,
        )
        .and_then(|k| k.get_value::<u32, _>("AppsUseLightTheme"))
        .map(|v| v == 0)
        .unwrap_or(false)
}

#[cfg(not(windows))]
fn system_prefers_dark() -> bool {
    false
}