//! 系统托盘。
//!
//! 「退出时最小化」需要一个常驻入口，托盘就是它：
//! - 左键点击托盘图标：唤回主窗口
//! - 右键菜单：显示主窗口 / 设置 / 退出
//!
//! 托盘图标直接取程序自身图标（与 exe、任务栏、安装程序同一母版）。

use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, Runtime};

/// 托盘唯一 id（重复创建时用于判断）。
pub const TRAY_ID: &str = "ldt-tray";

/// 唤回主窗口：Windows 最小化窗口的 rect 是 -32000,-32000，
/// 必须 unminimize → show → set_focus 三步，少一步就是「双击没反应」。
pub fn show_main<R: Runtime>(app: &AppHandle<R>) {
    if let Some(win) = app.get_webview_window(crate::APP_LABEL) {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
    }
}

/// 隐藏主窗口到托盘（进程与下载任务继续跑）。
pub fn hide_main<R: Runtime>(app: &AppHandle<R>) {
    if let Some(win) = app.get_webview_window(crate::APP_LABEL) {
        let _ = win.hide();
    }
}

/// 按界面语言取托盘菜单文案。
fn labels<R: Runtime>(app: &AppHandle<R>) -> (&'static str, &'static str, &'static str) {
    let lang = crate::settings::read_settings_value(app, "ui_language")
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .unwrap_or_else(|| "zh".into());
    if lang == "en" {
        ("Show window", "Settings", "Quit")
    } else {
        ("显示主窗口", "设置", "退出")
    }
}

/// 创建托盘图标。启动时无条件创建：用户把「退出时」设成「最小化到托盘」后，
/// 没有托盘就再也叫不回来了。
pub fn init<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<()> {
    build_tray(app)?;
    log::info!("[tray] 托盘图标已创建");
    Ok(())
}

/// 确认托盘图标存在，不在就补建，返回现在是否可用。
///
/// 「最小化到托盘」之前先过这一关：窗口藏下去之后，托盘是唯一的入口。
/// 图标在（启动时建过、且没被摘掉）直接放行；不在就补建一次。
pub fn ensure_tray<R: Runtime>(app: &AppHandle<R>) -> bool {
    if app.tray_by_id(TRAY_ID).is_some() {
        return true;
    }
    log::warn!("[tray] 托盘图标不存在，尝试补建");
    match build_tray(app) {
        Ok(()) => {
            log::info!("[tray] 托盘图标已补建");
            true
        }
        Err(e) => {
            log::error!("[tray] 托盘图标补建失败: {e}");
            false
        }
    }
}

fn build_tray<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<()> {
    let (show_label, settings_label, quit_label) = labels(app);

    let show_item = MenuItem::with_id(app, "show", show_label, true, None::<&str>)?;
    let settings_item = MenuItem::with_id(app, "settings", settings_label, true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let quit_item = MenuItem::with_id(app, "quit", quit_label, true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show_item, &settings_item, &sep, &quit_item])?;

    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip("Lunath Download Tool")
        .menu(&menu)
        // 左键留给「唤回窗口」，菜单只在右键弹
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => show_main(app),
            "settings" => {
                show_main(app);
                // 前端监听 ldt:navigate 后跳到设置板块
                let _ = app.emit("ldt:navigate", "/settings");
            }
            "quit" => {
                crate::main_window::save_current_position(app);
                crate::main_window::begin_exit(app);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main(tray.app_handle());
            }
        });

    // 托盘图标按当前 DPI 取精确尺寸（16×scale），不再让系统缩放 32px 位图。
    let scale = app
        .get_webview_window(crate::APP_LABEL)
        .and_then(|w| w.scale_factor().ok())
        .unwrap_or(1.0);
    if let Ok(icon) =
        tauri::image::Image::from_bytes(crate::main_window::dpi_icon_bytes(scale))
    {
        builder = builder.icon(icon);
    } else if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }
    builder.build(app)?;
    Ok(())
}
