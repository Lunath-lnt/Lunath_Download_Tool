//! Lunath Download Tool 安装器。
//!
//! 两种运行模式：
//! - 默认：安装向导（选目录 → 安装 → 完成）
//! - `--uninstall`：卸载器（由「应用和功能」或安装目录里的卸载程序启动）

mod installer;

use tauri::Manager;


pub fn run() {
    tauri::Builder::default()
        // 单实例：重复双击安装程序时把已有窗口唤到前台，而不是开一堆
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.unminimize();
                let _ = win.show();
                let _ = win.set_focus();
            }
        }))
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            // tauri.conf 里 visible=false（避免白屏闪烁），这里显式显示。
            // 少了这步窗口永远不会出现 —— 表现为"双击安装程序没反应"。
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.unminimize();
                let _ = win.show();
                let _ = win.set_focus();
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            installer::do_install,
            installer::do_uninstall,
            installer::is_uninstall_mode,
            installer::current_install_dir,
            installer::open_installed,
        ])
        .run(tauri::generate_context!())
        .expect("启动安装器失败");
}
