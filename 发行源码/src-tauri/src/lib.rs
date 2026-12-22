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
pub mod history_window;
pub mod locale;
pub mod main_window;
pub mod mcp_server;
pub mod proxy_manager;
pub mod self_check;
pub mod settings;
pub mod torrent_manager;
pub mod tray;
pub mod url_norm;

use tauri::Manager;

/// 应用标识（用于单实例与窗口查找）。
pub const APP_LABEL: &str = "main";

/// 发行版日志文件：超过上限后在写入时轮转为 `.log.1`（只保留当前 + 1 份历史）。
struct RotatingLog {
    path: std::path::PathBuf,
    file: Option<std::fs::File>,
    written: u64,
    limit: u64,
}

impl RotatingLog {
    fn open(path: std::path::PathBuf) -> std::io::Result<Self> {
        Self::open_with_limit(path, 5 * 1024 * 1024)
    }

    fn open_with_limit(path: std::path::PathBuf, limit: u64) -> std::io::Result<Self> {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?;
        let written = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(Self {
            path,
            file: Some(file),
            written,
            limit: limit.max(1),
        })
    }

    fn rotate(&mut self) {
        // Windows 不允许重命名仍被打开的文件，先释放当前句柄。
        self.file = None;
        let backup = self.path.with_extension("log.1");
        let _ = std::fs::remove_file(&backup);
        let _ = std::fs::rename(&self.path, &backup);
        match std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            Ok(file) => {
                self.file = Some(file);
                self.written = 0;
            }
            Err(_) => {
                // 无法重新打开时丢弃后续日志，绝不能让日志失败拖垮下载进程。
                self.file = None;
                self.written = self.limit;
            }
        }
    }
}

impl std::io::Write for RotatingLog {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.file.is_none() {
            return Ok(buf.len());
        }
        if self.written > 0 && self.written.saturating_add(buf.len() as u64) > self.limit {
            self.rotate();
        }
        match self.file.as_mut() {
            Some(file) => {
                let n = file.write(buf)?;
                self.written = self.written.saturating_add(n as u64);
                Ok(n)
            }
            None => Ok(buf.len()),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self.file.as_mut() {
            Some(file) => file.flush(),
            None => Ok(()),
        }
    }
}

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
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            // 单实例插件会在 (0,0) 建一个 18×18 的 WS_VISIBLE 顶层辅助窗口
            // （类名 LunathDownloadTool-sic / 标题 -siw）用于 WM_COPYDATA。
            // 它虽然带 WS_EX_TRANSPARENT|LAYERED，切窗/录屏时仍可能闪一下
            // 黑块（用户反馈的“时不时黑窗口”）。这里显式隐藏；消息窗口
            // 不需要可见，隐藏后 WM_COPYDATA 仍然正常。
            #[cfg(windows)]
            {
                std::thread::spawn(|| {
                    use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM, TRUE};
                    use windows_sys::Win32::UI::WindowsAndMessaging::{
                        EnumWindows, GetClassNameW, GetWindowThreadProcessId, ShowWindow, SW_HIDE,
                    };
                    unsafe extern "system" fn enum_proc(hwnd: HWND, _lparam: LPARAM) -> BOOL {
                        let mut pid = 0u32;
                        GetWindowThreadProcessId(hwnd, &mut pid);
                        if pid == std::process::id() {
                            let mut buf = [0u16; 128];
                            let n = GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
                            if n > 0 {
                                let class = String::from_utf16_lossy(&buf[..n as usize]);
                                // 8 秒内反复扫描：两个窗口都可能在 setup 之后才建。
                                if class == "Tao Thread Event Target" || class.ends_with("-sic") {
                                    ShowWindow(hwnd, SW_HIDE);
                                }
                            }
                        }
                        TRUE
                    }
                    for _ in 0..320 {
                        unsafe {
                            EnumWindows(Some(enum_proc), 0);
                        }
                        std::thread::sleep(std::time::Duration::from_millis(25));
                    }
                    log::info!("[BOOT] 已隐藏框架/单实例辅助窗口");
                });
            }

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
                if let Ok(log_file) = RotatingLog::open(log_path) {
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

            // v1.3.1：主窗口建不出来时，绝不在托盘里「装死」。
            // 实测故障：本机 WebView2 运行时目录被清理软件删掉了 <版本>.manifest，
            // wry 建 webview 直接报 0x800736B1，主窗口与下载弹窗全部失败 ——
            // 进程还在、托盘还在、5212 端口还占着，但点哪里都没有窗口，浏览器
            // 扩展也永远等不到下载弹窗。这里先判一次：明确提示原因后退出，
            // 桥接服务不启动，浏览器会回退成原生下载，不会出现「点了下载没反应」。
            if app.get_webview_window(APP_LABEL).is_none() {
                main_window::report_missing_webview();
                app.handle().exit(1);
                return Ok(());
            }

            // 启动浏览器扩展桥接服务（固定回环端口，接收扩展发来的下载请求）
            let bridge_app = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                if let Err(e) = bridge_server::start(bridge_app).await {
                    log::warn!("[Bridge] 启动失败: {}", e);
                }
            });

            // 旧版自托管扩展升级后浏览器重启即载入内嵌的新版本。
            let ext_app = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                let handle = ext_app.clone();
                match tauri::async_runtime::spawn_blocking(move || {
                    extension_install::auto_repair_if_stale(&handle)
                })
                .await
                {
                    Ok(Ok(true)) => log::info!("[ext] 旧版扩展已自动升级"),
                    Ok(Ok(false)) => {}
                    Ok(Err(e)) => log::warn!("[ext] 自动升级检查失败: {e}"),
                    Err(e) => log::warn!("[ext] 自动升级线程失败: {e}"),
                }
            });

            // 托盘：无条件创建。用户把「退出时」设成「最小化到托盘」后，
            // 没有托盘就再也叫不回窗口；静默启动也必须先有托盘入口。
            if let Err(e) = tray::init(app.handle()) {
                log::warn!("[tray] 创建托盘失败: {e}");
            }

            // 站点学习开关：托盘/桥接都可能赶在设置读取前触发任务，这里先同步一次。
            settings::apply_site_learning_setting(app.handle());

            // 下载弹窗预热：启动后预建一个隐藏的 NDM 式下载窗（已加载 popup 前端包）。
            // 第一个任务到来时直接 show，窗口出现从 ~300ms 降到毫秒级；
            // 用户关掉的窗口回池复用。这同时替代了旧的 about:blank 冷启动窗，
            // 不再额外多占一个 WebView2 窗口。静默启动也预热（下载随时可能来）。
            let warm_app = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                // v1.3.2：预热提前到 300ms（原 800ms）。主窗口前端 ~1s 才报到，
                // 这段时间足够把空闲窗建好；开机自启后立刻点下载也不再等建窗。
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                dl_popup::prewarm_pool(&warm_app);
            });

            // v1.3.1：取消“启动即自动续传”。
            // 用户明确要求：上次停止/暂停的任务不能下次打开程序就自己跑起来。
            // 未完成任务仍由 accel_scan_unfinished 以“已暂停”显示在主列表，
            // 用户点「继续」才恢复；静默启动也不自动下载。

            // 静默启动（开机自启 --silent）：不弹主窗口，只在后台跑桥接服务与下载。
            // 但窗口接线/尺寸恢复必须在提前 return 之前完成：否则托盘唤回窗口后，
            // 关闭按钮不走「托盘/每次询问」逻辑，Tauri 会直接退出；静默启动用户
            // 也就永远拿不到主窗口的关闭行为配置。
            main_window::ensure_visible_geometry(app.handle());
            main_window::wire_main_window(app.handle());

            // v1.3.1：主窗口空壳检测（WebView2 损坏时窗口对象在、内核不在）。
            main_window::supervise_main_window(app.handle().clone());

            // v1.3.2：启动 6 秒后自动跑一遍功能自检（设置落盘、关闭行为、桥接、
            // 托盘、下载目录、数据库），结果进日志，设置页可随时手动重跑。
            self_check::schedule_startup_check(app.handle().clone());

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
            download_accelerator::accel_get_queue_settings,
            download_accelerator::accel_set_max_concurrent,
            download_accelerator::accel_set_queue_strategy,
            download_accelerator::accel_queue_move,
            // ── 进度展示窗口 ──
            dl_popup::accel_popup_open,
            dl_popup::accel_popup_close,
            dl_popup::accel_popup_assignment,
            dl_popup::accel_popup_ready,
            dl_popup::accel_progress_mode_set,
            dl_popup::accel_popup_timing,
            history_window::history_open,
            history_window::history_window_ready,
            // ── 浏览器扩展桥接 ──
            bridge_server::bridge_get_port,
            bridge_server::bridge_set_port,
            bridge_server::bridge_extension_token,
            bridge_server::mcp_client_config,
            // ── 杂项 ──
            locale::get_system_locale,
            // ── 设置项 ──
            settings::get_autostart,
            settings::get_setting_value,
            settings::set_setting_value,
            settings::set_setting_values,
            settings::set_autostart,
            settings::get_autostart_silent,
            settings::get_autostart_delay,
            settings::get_keep_open_after_download,
            settings::set_keep_open_after_download,
            settings::get_site_learning,
            settings::set_site_learning,
            settings::is_silent_mode,
            settings::get_ui_language,
            settings::set_ui_language,
            settings::get_exit_behavior,
            settings::set_exit_behavior,
            settings::get_full_mode,
            settings::set_full_mode,
            settings::open_external_url,
            main_window::resolve_exit_choice,
            // ── 浏览器扩展 ──
            extension_install::extension_status,
            extension_install::extension_install,
            extension_install::extension_verify,
            extension_install::extension_set_takeover,
            extension_install::extension_prepare_manual,
            extension_install::extension_prepare_firefox,
            // ── 全量模式：代理 ──
            proxy_manager::proxy_list,
            proxy_manager::proxy_save,
            proxy_manager::proxy_delete,
            proxy_manager::proxy_policy_get,
            proxy_manager::proxy_policy_set,
            // ── 全量模式：BitTorrent / magnet ──
            torrent_manager::bt_list,
            torrent_manager::bt_add,
            torrent_manager::bt_pause,
            torrent_manager::bt_resume,
            torrent_manager::bt_delete,
            // ── 启动自检 ──
            main_window::window_ready,
            // ── 功能自检 ──
            self_check::run_self_check,
            self_check::verify_exit_behavior,
        ])
        .build(tauri::generate_context!())
        .expect("启动 Lunath Download Tool 失败")
        .run(|app, event| {
            // 退出前保存窗口位置，下次启动恢复；并放行下载弹窗的 CloseRequested，
            // 否则池窗口会把退出流程拦下来。
            if let tauri::RunEvent::ExitRequested { .. } = event {
                dl_popup::allow_popup_close();
                main_window::save_current_position(app);
            }
        });
}

#[cfg(test)]
mod log_tests {
    use super::RotatingLog;
    use std::io::Write;

    #[test]
    fn rotating_log_rolls_over_and_keeps_one_backup() {
        let dir = std::env::temp_dir().join(format!(
            "ldt-rotate-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("lunath-download-tool.log");
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("log.1"));

        let mut log = RotatingLog::open_with_limit(path.clone(), 64).unwrap();
        log.write_all(&[b'a'; 40]).unwrap();
        log.write_all(&[b'b'; 40]).unwrap();
        log.flush().unwrap();

        let current = std::fs::read(&path).unwrap();
        let rotated = std::fs::read(path.with_extension("log.1")).unwrap();
        assert_eq!(current, vec![b'b'; 40]);
        assert_eq!(rotated, vec![b'a'; 40]);

        drop(log);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("log.1"));
        let _ = std::fs::remove_dir(&dir);
    }
}


