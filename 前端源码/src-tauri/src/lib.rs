//! Lunath Download Tool —— 独立的多线程下载器。
//!
//! 本程序是独立工具，不依赖任何主程序：自带窗口、设置存储、下载引擎、
//! 浏览器扩展桥接服务与进度展示窗口。
//!
//! 模块划分：
//! - `download_accelerator`：下载任务的宿主驱动层（探测 → 分段规划 → 协调下载 → 落盘）
//! - `dl_popup`：NDM 式任务弹窗与鼠标穿透悬浮窗
//! - `bridge_server`：127.0.0.1 上的浏览器扩展桥接服务
//! - `settings`：settings.json 读写（与前端 LazyStore 共用同一份文件）
//! - `main_window`：主窗口位置/尺寸持久化

pub mod bridge_server;
pub mod dl_popup;
pub mod download_accelerator;
pub mod extension_install;
pub mod extension_pack;
pub mod locale;
pub mod main_window;
pub mod settings;
pub mod tray;
pub mod tutorial;
pub mod url_norm;

use tauri::Manager;

/// 应用标识（用于单实例与窗口查找）。
pub const APP_LABEL: &str = "main";

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        // 单实例：重复启动时把已有窗口唤到前台，而不是开出第二个进程
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(win) = app.get_webview_window(APP_LABEL) {
                let _ = win.unminimize();
                let _ = win.show();
                let _ = win.set_focus();
            }
        }))
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_store::Builder::default().build())
        .plugin(tauri_plugin_os::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            // Release 模式写文件日志；Debug 模式交给 tauri_plugin_log 输出到控制台
            if cfg!(debug_assertions) {
                app.handle().plugin(
                    tauri_plugin_log::Builder::default()
                        .level(log::LevelFilter::Info)
                        .build(),
                )?;
            } else {
                let log_dir = dirs::data_local_dir()
                    .unwrap_or_else(|| std::path::PathBuf::from("."))
                    .join("LunathDownloadTool");
                let _ = std::fs::create_dir_all(&log_dir);
                let log_path = log_dir.join("lunath-download-tool.log");
                if let Ok(log_file) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&log_path)
                {
                    let _ = env_logger::Builder::from_env(
                        env_logger::Env::default().default_filter_or("info"),
                    )
                    .target(env_logger::Target::Pipe(Box::new(log_file)))
                    .try_init();
                }
            }
            log::info!(
                "Lunath Download Tool v{} 启动 | exe: {:?}",
                env!("CARGO_PKG_VERSION"),
                std::env::current_exe().ok(),
            );

            // 启动浏览器扩展桥接服务（固定回环端口，接收扩展发来的下载请求）
            let bridge_app = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                if let Err(e) = bridge_server::start(bridge_app).await {
                    log::warn!("[Bridge] 启动失败: {}", e);
                }
            });

            // 托盘：无条件创建。用户把「退出时」设成「最小化到托盘」后，
            // 没有托盘就再也叫不回窗口；静默启动也必须先有托盘入口。
            if let Err(e) = tray::init(app.handle()) {
                log::warn!("[tray] 创建托盘失败: {e}");
            }

            // WebView2 冷启动 warming：后台建一个不可见轻量窗口，提前初始化 WebView2 进程，
            // 让首个下载弹窗不再承担一次性冷启动卡顿；不影响主窗口显示。
            let warm_app = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
                let url = tauri::WebviewUrl::External("about:blank".parse().unwrap());
                if let Ok(win) = tauri::WebviewWindowBuilder::new(&warm_app, "webview-warmup", url)
                    .visible(false)
                    .skip_taskbar(true)
                    .decorations(false)
                    .inner_size(320.0, 240.0)
                    .additional_browser_args(crate::dl_popup::WINDOW_BROWSER_ARGS)
                    .build()
                {
                    tokio::time::sleep(std::time::Duration::from_secs(8)).await;
                    let _ = win.close();
                }
            });

            // 断点续传（被动）：启动后自动接续上次没下完的任务。
            // 静默启动也跑 —— 开机自启的意义就是接着下。
            let resume_app = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
                download_accelerator::auto_resume_unfinished(resume_app).await;
            });

            // 静默启动（开机自启 --silent）：不弹主窗口，只在后台跑桥接服务与下载。
            // 需要显式开窗口时，用户再点托盘图标或直接运行程序。
            let silent = settings::is_silent_mode();
            if silent {
                log::info!("[BOOT] 静默启动模式：不显示主窗口");
                return Ok(());
            }

            // 主窗口：tauri.conf 里 visible=false（避免白屏闪烁），这里显式显示。
            // 顺序有讲究：先 unminimize（Windows 最小化窗口的 rect 是 -32000,-32000
            // 且尺寸缩成 197x33，直接 show 不会把它拉回来），
            // 再纠正初始几何（visible:false 时窗口可能还是 0×0，位置是 Infinity），
            // 最后 show + focus。
            if let Some(win) = app.get_webview_window(APP_LABEL) {
                let _ = win.unminimize();
            }
            main_window::ensure_visible_geometry(app.handle());

            // 错峰启动（--startup-delay N）：开机后先让桌面起来，等 N 秒再露面。
            // 托盘已经创建，用户想立刻用可以点托盘图标。
            let delay = settings::startup_delay_secs();
            if delay > 0 {
                log::info!("[BOOT] 错峰启动：{delay} 秒后显示主窗口");
                let win_app = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(delay)).await;
                    if let Some(win) = win_app.get_webview_window(APP_LABEL) {
                        let _ = win.show();
                        let _ = win.set_focus();
                    }
                });
            } else if let Some(win) = app.get_webview_window(APP_LABEL) {
                let _ = win.show();
                let _ = win.set_focus();
            }

            // 主窗口接线：恢复位置/尺寸，关闭时保存并退出
            main_window::wire_main_window(app.handle());


            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            // ── 下载任务 ──
            download_accelerator::accel_start,
            download_accelerator::accel_pause,
            download_accelerator::accel_resume,
            download_accelerator::accel_cancel,
            download_accelerator::accel_list,
            download_accelerator::accel_scan_unfinished,
            download_accelerator::accel_clear_learned,
            download_accelerator::accel_set_speed_limit,
            download_accelerator::accel_get_speed_limit,
            download_accelerator::accel_open_file,
            download_accelerator::accel_reveal_file,
            download_accelerator::accel_history,
            download_accelerator::accel_history_clear,
            // ── 进度展示窗口 ──
            dl_popup::accel_popup_open,
            dl_popup::accel_popup_close,
            dl_popup::accel_progress_mode_set,
            dl_popup::accel_popup_timing,
            // ── 浏览器扩展桥接 ──
            bridge_server::bridge_get_port,
            bridge_server::bridge_set_port,
            // ── 杂项 ──
            locale::get_system_locale,
            // ── 设置项 ──
            settings::get_autostart,
            settings::get_setting_value,
            settings::set_setting_value,
            settings::set_autostart,
            settings::get_autostart_silent,
            settings::get_autostart_delay,
            settings::get_keep_open_after_download,
            settings::set_keep_open_after_download,
            settings::is_silent_mode,
            settings::get_ui_language,
            settings::set_ui_language,
            settings::get_exit_behavior,
            settings::set_exit_behavior,
            main_window::resolve_exit_choice,
            // ── 浏览器扩展 ──
            extension_install::extension_status,
            extension_install::extension_install,
            extension_install::extension_verify,
            extension_install::extension_set_takeover,
            extension_install::extension_prepare_manual,
            tutorial::extension_guide_export,
            tutorial::guide_open_folder,
        ])
        .build(tauri::generate_context!())
        .expect("启动 Lunath Download Tool 失败")
        .run(|app, event| {
            // 退出前保存窗口位置，下次启动恢复
            if let tauri::RunEvent::ExitRequested { .. } = event {
                main_window::save_current_position(app);
            }
        });
}


