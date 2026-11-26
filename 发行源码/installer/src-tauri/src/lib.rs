//! Lunath Download Tool 安装器。
//!
//! 两种运行模式：
//! - 默认：安装向导（选目录 → 安装 → 完成）
//! - `--uninstall`：卸载器（由「应用和功能」或安装目录里的卸载程序启动）

mod installer;

use tauri::Manager;

/// v1.3.1：WebView2 运行时损坏时，安装程序原本在建窗阶段 panic，release 配置是
/// `panic = "abort"`，于是进程以 0xC0000409 一闪而过 —— 用户看到的只是「双击
/// 安装程序没反应」。这里挂一个 panic hook，用 Win32 MessageBox 把原因说清楚再照常中止。
fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        show_fatal_message(&format!(
            "安装程序无法启动界面，因此已停止。\n\n常见原因：本机 Microsoft Edge WebView2 运行时损坏（缺少版本清单文件，错误 0x800736B1），安装界面创建不出来。\n\n修复：到 https://developer.microsoft.com/microsoft-edge/webview2/ 重新安装 Evergreen Standalone Installer，装好后重新运行本安装程序。\n\n技术详情：{info}"
        ));
    }));
}

#[cfg(windows)]
fn show_fatal_message(text: &str) {
    let text: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let caption: Vec<u16> = "Lunath Download Tool 安装程序"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    #[link(name = "user32")]
    extern "system" {
        fn MessageBoxW(
            hwnd: *mut core::ffi::c_void,
            text: *const u16,
            caption: *const u16,
            u_type: u32,
        ) -> i32;
    }
    // MB_ICONERROR | MB_SETFOREGROUND
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            caption.as_ptr(),
            0x0000_0010 | 0x0001_0000,
        );
    }
}

#[cfg(not(windows))]
fn show_fatal_message(text: &str) {
    eprintln!("{text}");
}

pub fn run() {
    install_panic_hook();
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
