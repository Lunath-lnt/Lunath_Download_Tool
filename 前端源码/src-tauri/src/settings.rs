//! 设置项的持久化与系统集成。
//!
//! 设置统一落在 settings.json（前端 LazyStore 与后端共用同一份文件）。

use serde_json::Value;
use std::sync::Mutex;
use tauri::Manager;

/// 写锁：前端与后端都可能并发改同一份文件。
static SETTINGS_WRITE_LOCK: Mutex<()> = Mutex::new(());

fn settings_path<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Option<std::path::PathBuf> {
    let dir = app.path().app_data_dir().ok()?;
    Some(dir.join("settings.json"))
}

/// 解析 settings.json：容忍 UTF-8 BOM。
///
/// Windows 上用 PowerShell `Set-Content -Encoding UTF8` 或部分编辑器写出的文件
/// 会带 BOM，serde_json 直接解析会失败，于是设置项全部静默失效。
fn parse_settings(content: &str) -> Option<Value> {
    let trimmed = content.strip_prefix('\u{feff}').unwrap_or(content);
    serde_json::from_str(trimmed).ok()
}

/// 读取指定 key 的值。
pub fn read_settings_value<R: tauri::Runtime>(app: &tauri::AppHandle<R>, key: &str) -> Option<Value> {
    let path = settings_path(app)?;
    let content = std::fs::read_to_string(path).ok()?;
    let json = parse_settings(&content)?;
    json.get(key).cloned()
}

/// 写入指定 key（保留文件中的其它 key）。
pub fn save_settings_value<R: tauri::Runtime>(app: &tauri::AppHandle<R>, key: &str, value: Value) {
    #[cfg(target_os = "windows")]
    {
        let _guard = SETTINGS_WRITE_LOCK.lock().unwrap();
        let Some(path) = settings_path(app) else {
            return;
        };
        let mut json: Value = std::fs::read_to_string(&path)
            .ok()
            .and_then(|c| parse_settings(&c))
            .unwrap_or_else(|| serde_json::json!({}));
        if let Some(obj) = json.as_object_mut() {
            obj.insert(key.to_string(), value);
        }
        if let Ok(content) = serde_json::to_string_pretty(&json) {
            // tmp + rename：避免写到一半崩溃/两处并发写留下半截 JSON，
            // 下一次启动 parse 失败会把整份设置当空对象覆盖。
            let tmp = path.with_extension(format!("json.tmp-{}", std::process::id()));
            if std::fs::write(&tmp, content).is_ok() {
                if std::fs::rename(&tmp, &path).is_err() {
                    let _ = std::fs::remove_file(&tmp);
                }
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (app, key, value);
    }
}

#[tauri::command]
pub fn get_setting_value(app: tauri::AppHandle, key: String) -> Option<Value> {
    read_settings_value(&app, &key)
}

#[tauri::command]
pub fn set_setting_value(app: tauri::AppHandle, key: String, value: Value) -> Result<(), String> {
    save_settings_value(&app, &key, value);
    Ok(())
}

// ---------------------------------------------------------------------------
// 开机自启动
// ---------------------------------------------------------------------------

/// 开机自启的注册表键（当前用户，不需要管理员权限）。
#[cfg(target_os = "windows")]
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// 开机自启条目名。
#[cfg(target_os = "windows")]
const RUN_ENTRY: &str = "LunathDownloadTool";

/// 当前是否已设置开机自启。
#[tauri::command]
pub fn get_autostart() -> bool {
    #[cfg(target_os = "windows")]
    {
        use winreg::enums::HKEY_CURRENT_USER;
        use winreg::RegKey;
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        match hkcu.open_subkey(RUN_KEY) {
            Ok(run) => run.get_value::<String, _>(RUN_ENTRY).is_ok(),
            Err(_) => false,
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

/// 设置开机自启。
///
/// 静默自启动：注册时带 `--silent` 参数，启动后不弹主窗口，
/// 只在后台跑桥接服务与下载任务。
///
/// `delay_sec`：错峰启动秒数（0–300）。开机时先让桌面/托盘起来，再延迟启动，
/// 避免和系统启动项抢磁盘与 CPU。
#[tauri::command]
pub fn set_autostart(
    app: tauri::AppHandle,
    enable: bool,
    silent: bool,
    delay_sec: Option<u32>,
) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        use winreg::enums::HKEY_CURRENT_USER;
        use winreg::RegKey;
        let delay = delay_sec.unwrap_or_else(|| {
            read_settings_value(&app, "autostart_delay_sec")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as u32
        });
        let delay = delay.min(300);
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let (run, _) = hkcu
            .create_subkey(RUN_KEY)
            .map_err(|e| format!("写入注册表失败：{e}"))?;
        if enable {
            let exe = std::env::current_exe().map_err(|e| format!("找不到程序路径：{e}"))?;
            let mut cmd = format!("\"{}\"", exe.to_string_lossy());
            if silent {
                cmd.push_str(" --silent");
            }
            if delay > 0 {
                cmd.push_str(&format!(" --startup-delay {delay}"));
            }
            run.set_value(RUN_ENTRY, &cmd)
                .map_err(|e| format!("设置开机自启失败：{e}"))?;
        } else {
            let _ = run.delete_value(RUN_ENTRY);
        }
        // 把静默/延迟选项同步写进 settings，前端启动时据此判断要不要弹窗
        save_settings_value(&app, "autostart_silent", Value::Bool(silent));
        save_settings_value(&app, "autostart_delay_sec", Value::from(delay));
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (app, enable, silent, delay_sec);
        Err("仅支持 Windows".into())
    }
}

/// 静默自启动开关的当前值。
#[tauri::command]
pub fn get_autostart_silent(app: tauri::AppHandle) -> bool {
    read_settings_value(&app, "autostart_silent")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

/// 错峰启动秒数（0 = 立即启动）。
#[tauri::command]
pub fn get_autostart_delay(app: tauri::AppHandle) -> u32 {
    read_settings_value(&app, "autostart_delay_sec")
        .and_then(|v| v.as_u64())
        .unwrap_or(0)
        .min(300) as u32
}

/// 启动参数里的错峰秒数（`--startup-delay N`）。
pub fn startup_delay_secs() -> u64 {
    let args: Vec<String> = std::env::args().collect();
    for (i, a) in args.iter().enumerate() {
        if let Some(v) = a.strip_prefix("--startup-delay=") {
            return v.parse::<u64>().unwrap_or(0).min(300);
        }
        if a == "--startup-delay" {
            if let Some(v) = args.get(i + 1) {
                return v.parse::<u64>().unwrap_or(0).min(300);
            }
        }
    }
    0
}

// ---------------------------------------------------------------------------
// 下载行为
// ---------------------------------------------------------------------------

/// 读取「下载后不关闭窗口」开关。
#[tauri::command]
pub fn get_keep_open_after_download(app: tauri::AppHandle) -> bool {
    read_settings_value(&app, "accel_keep_window_open")
        .and_then(|v| v.as_bool())
        .unwrap_or(true)
}

/// 设置「下载后不关闭窗口」。
#[tauri::command]
pub fn set_keep_open_after_download(app: tauri::AppHandle, enable: bool) -> Result<(), String> {
    save_settings_value(&app, "accel_keep_window_open", Value::Bool(enable));
    Ok(())
}

// ---------------------------------------------------------------------------
// 语言与启动模式
// ---------------------------------------------------------------------------

/// 是否以静默模式启动（开机自启 --silent）。
#[tauri::command]
pub fn is_silent_mode() -> bool {
    std::env::args().any(|a| a == "--silent")
}

/// 界面语言：zh（简体中文）| en（English）。
///
/// 只有这两档：用户明确要求「默认中文，支持英文」，不提供"跟随系统"。
/// 默认值是 zh（简体中文）。
#[tauri::command]
pub fn get_ui_language(app: tauri::AppHandle) -> String {
    match read_settings_value(&app, "ui_language").and_then(|v| v.as_str().map(|s| s.to_string())) {
        Some(v) if v == "en" || v == "zh" => v,
        _ => "zh".to_string(),
    }
}

/// 设置界面语言。
#[tauri::command]
pub fn set_ui_language(app: tauri::AppHandle, lang: String) -> Result<(), String> {
    let v = match lang.as_str() {
        "zh" | "en" => lang,
        _ => return Err(format!("未知语言: {lang}")),
    };
    save_settings_value(&app, "ui_language", Value::String(v));
    Ok(())
}

// ---------------------------------------------------------------------------
// 退出行为
// ---------------------------------------------------------------------------

/// 关闭主窗口时的行为：
/// - `close`：直接退出程序（默认，与旧版本一致）
/// - `tray` ：最小化到托盘，进程与下载任务继续跑
/// - `ask`  ：每次询问，由用户当场决定
pub const EXIT_BEHAVIORS: [&str; 3] = ["close", "tray", "ask"];

/// 读取退出行为；非法或缺省一律按 `close`。
pub fn read_exit_behavior<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> String {
    match read_settings_value(app, "exit_behavior").and_then(|v| v.as_str().map(|s| s.to_string())) {
        Some(v) if EXIT_BEHAVIORS.contains(&v.as_str()) => v,
        _ => "close".to_string(),
    }
}

/// 前端读取退出行为。
#[tauri::command]
pub fn get_exit_behavior(app: tauri::AppHandle) -> String {
    read_exit_behavior(&app)
}

/// 前端写入退出行为。
#[tauri::command]
pub fn set_exit_behavior(app: tauri::AppHandle, behavior: String) -> Result<(), String> {
    if !EXIT_BEHAVIORS.contains(&behavior.as_str()) {
        return Err(format!(
            "退出行为只能是 close / tray / ask 之一，收到的是「{behavior}」"
        ));
    }
    save_settings_value(&app, "exit_behavior", Value::String(behavior));
    Ok(())
}


/// 供其它模块安全合并单个设置字段（保留其它 key，BOM  tolerated，带写锁）。
pub fn merge_settings_values<R: tauri::Runtime>(app: &tauri::AppHandle<R>, patch: serde_json::Map<String, Value>) {
    let _guard = SETTINGS_WRITE_LOCK.lock().unwrap();
    let Some(path) = settings_path(app) else { return; };
    let mut json: Value = std::fs::read_to_string(&path)
        .ok()
        .and_then(|c| parse_settings(&c))
        .unwrap_or_else(|| serde_json::json!({}));
    if let Some(obj) = json.as_object_mut() {
        for (k, v) in patch { obj.insert(k, v); }
    }
    if let Ok(content) = serde_json::to_string_pretty(&json) {
        if let Err(e) = std::fs::write(&path, content) {
            log::warn!("[settings] 写入失败: {e}");
        }
    }
}
