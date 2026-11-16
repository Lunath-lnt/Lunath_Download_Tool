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

    log::info!(
        "[BOOT] lunath-download-tool 启动 | pid={} args={:?}",
        std::process::id(),
        std::env::args().collect::<Vec<_>>()
    );

    lunath_download_tool_lib::run();
}
