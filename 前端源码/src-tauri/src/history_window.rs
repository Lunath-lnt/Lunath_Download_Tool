//! 下载历史详情窗口（独立窗口）。
//!
//! 主窗口把历史记录 + 本机速度采样拼成查询串交给这里；窗口只负责展示，
//! 不改任何下载状态。单例窗口 label：history-detail（重复打开会重建）。

use tauri::{AppHandle, Manager};

/// 单例窗口 label（重复打开同一记录时复用/更新）。
const LABEL: &str = "history-detail";

/// 打开历史详情窗口；同一条/另一条记录再次打开时销毁旧窗重建。
#[tauri::command]
pub async fn history_open(app: AppHandle, query: String) -> Result<(), String> {
    use tauri::{WebviewUrl, WebviewWindowBuilder};

    let dark = crate::dl_popup::popup_theme_dark(&app);
    let en = crate::settings::read_settings_value(&app, "ui_language")
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .map(|s| s == "en")
        .unwrap_or(false);
    let url = format!(
        "history.html?{}&theme={}&lang={}",
        query,
        if dark { "dark" } else { "light" },
        if en { "en" } else { "zh" }
    );

    // 已开过详情窗：直接导航到新记录 + 聚焦。比销毁重建立即见效，
    // 也不会触发同进程其它 WebView2 窗口的重绘白闪。
    if let Some(old) = app.get_webview_window(LABEL) {
        if let Ok(u) = url.parse::<tauri::Url>() {
            let _ = old.navigate(u);
        }
        let _ = old.show();
        let _ = old.set_focus();
        return Ok(());
    }

    let win = WebviewWindowBuilder::new(&app, LABEL, WebviewUrl::App(url.into()))
        .title("下载详情")
        // 先隐藏，等页面脚本执行完回报 history_window_ready 再显示：
        // 避免新窗口先闪一块纯白（与下载弹窗同一处理）。
        .visible(false)
        .inner_size(560.0, 470.0)
        .min_inner_size(520.0, 420.0)
        .decorations(false)
        .resizable(true)
        .maximizable(false)
        .center()
        .background_color(crate::dl_popup::popup_bg(&app))
        .additional_browser_args(crate::dl_popup::WINDOW_BROWSER_ARGS)
        .build()
        .map_err(|e| format!("打开历史详情窗口失败：{e}"))?;

    let _ = win.hide();
    Ok(())
}

/// 历史详情页脚本已执行：显示窗口。
#[tauri::command]
pub fn history_window_ready(window: tauri::WebviewWindow) {
    if window.label() != LABEL {
        return;
    }
    let _ = window.show();
    let _ = window.set_focus();
}