// Prevents an additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // 开机自启/计划任务启动时工作目录可能是 System32，
    // Tauri 加载资源与相对路径会失败 —— 主动切到 exe 所在目录。
    if let Ok(exe_path) = std::env::current_exe() {
        if let Some(exe_dir) = exe_path.parent() {
            let _ = std::env::set_current_dir(exe_dir);
        }
    }

    // 卸载程序专用入口：清掉写进注册表的浏览器扩展登记后直接退出，不起界面、
    // 不碰单实例。程序卸载后这些登记不删，浏览器里会留下一个关不掉的扩展。
    if std::env::args().any(|a| a == "--cleanup-extension") {
        let left = lunath_download_tool_lib::extension_install::cleanup_for_uninstall();
        std::process::exit(if left == 0 { 0 } else { 2 });
    }

    log::info!(
        "[BOOT] lunath-download-tool 启动 | pid={} args={:?}",
        std::process::id(),
        std::env::args().collect::<Vec<_>>()
    );

    lunath_download_tool_lib::run();
}
