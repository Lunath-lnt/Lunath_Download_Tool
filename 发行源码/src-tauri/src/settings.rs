//! 设置项的持久化与系统集成。
//!
//! 设置统一落在 settings.json（前端 LazyStore 与后端共用同一份文件）。

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use tauri::Manager;

/// 写锁：前端与后端都可能并发改同一份文件。
static SETTINGS_WRITE_LOCK: Mutex<()> = Mutex::new(());
/// 临时文件/损坏备份序号，避免进程内多次保存共用一个路径。
static SETTINGS_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

fn settings_path<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("获取应用数据目录失败：{e}"))?;
    Ok(dir.join("settings.json"))
}

/// 解析 settings.json：容忍 UTF-8 BOM。
///
/// Windows 上用 PowerShell `Set-Content -Encoding UTF8` 或部分编辑器写出的文件
/// 会带 BOM，serde_json 直接解析会失败，于是设置项全部静默失效。
fn parse_settings(content: &str) -> Result<Value, String> {
    let trimmed = content.strip_prefix('\u{feff}').unwrap_or(content);
    serde_json::from_str(trimmed).map_err(|e| format!("JSON 解析失败：{e}"))
}

fn sidecar_path(path: &Path, kind: &str) -> PathBuf {
    path.with_extension(format!(
        "{}.{}-{}-{}",
        path.extension().unwrap_or_default().to_string_lossy(),
        kind,
        std::process::id(),
        SETTINGS_FILE_SEQ.fetch_add(1, Ordering::Relaxed)
    ))
}

/// 读取指定 key 的值。内部启动读取失败仍按“没有该设置”处理。
pub fn read_settings_value<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    key: &str,
) -> Option<Value> {
    let path = settings_path(app).ok()?;
    let content = std::fs::read_to_string(path).ok()?;
    let json = parse_settings(&content).ok()?;
    json.get(key).cloned()
}

fn read_checked_value_at(path: &Path, key: &str) -> Result<Option<Value>, String> {
    let content = match std::fs::read_to_string(path) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
            return Err(corrupted_settings_error(
                path,
                &format!("不是有效 UTF-8：{e}"),
            ));
        }
        Err(e) => {
            return Err(format!(
                "读取 settings.json 失败（{}）：{e}",
                path.display()
            ));
        }
    };
    match parse_settings(&content) {
        Ok(json) if json.is_object() => Ok(json.get(key).cloned()),
        Ok(_) => Err(corrupted_settings_error(path, "顶层不是 JSON 对象")),
        Err(e) => Err(corrupted_settings_error(path, &e)),
    }
}

/// IPC 读取：文件损坏或不可读时明确报错，不能让前端误以为设置不存在。
pub fn read_settings_value_checked<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    key: &str,
) -> Result<Option<Value>, String> {
    read_checked_value_at(&settings_path(app)?, key)
}

/// 损坏文件只备份、不覆盖；备份失败也必须让调用方知道原始文件处于危险状态。
fn corrupted_settings_error(path: &Path, reason: &str) -> String {
    let backup = sidecar_path(path, "corrupt");
    let backup_result = std::fs::copy(path, &backup).map_err(|e| e.to_string());
    let message = match backup_result {
        Ok(_) => format!(
            "settings.json 损坏（{reason}）；已备份到 {}，未覆盖原文件，请修复或移除后再试",
            backup.display()
        ),
        Err(e) => format!(
            "settings.json 损坏（{reason}）；备份到 {} 也失败：{e}；未覆盖原文件",
            backup.display()
        ),
    };
    log::error!("[settings] {message}");
    message
}

/// 在写锁内读取并校验现有配置；只有文件不存在时才新建空对象。
fn read_settings_for_update(path: &Path) -> Result<Value, String> {
    match std::fs::read_to_string(path) {
        Ok(content) => match parse_settings(&content) {
            Ok(json) if json.is_object() => Ok(json),
            Ok(_) => Err(corrupted_settings_error(path, "顶层不是 JSON 对象")),
            Err(e) => Err(corrupted_settings_error(path, &e)),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(serde_json::json!({})),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => Err(corrupted_settings_error(
            path,
            &format!("不是有效 UTF-8：{e}"),
        )),
        Err(e) => Err(format!(
            "读取 settings.json 失败（{}）：{e}",
            path.display()
        )),
    }
}

/// Windows 上 std::fs::rename 不能覆盖已存在目标；ReplaceFileW 可原子替换，
/// 且失败时保留原文件与临时文件，不会留下“目标已被删掉”的中间状态。
#[cfg(windows)]
fn replace_file_w(replaced: &Path, replacement: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;

    let replaced: Vec<u16> = replaced
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let replacement: Vec<u16> = replacement
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    #[link(name = "kernel32")]
    extern "system" {
        fn ReplaceFileW(
            replaced: *const u16,
            replacement: *const u16,
            backup: *const u16,
            flags: u32,
            exclude: *mut std::ffi::c_void,
            reserved: *mut std::ffi::c_void,
        ) -> i32;
    }

    let ok = unsafe {
        ReplaceFileW(
            replaced.as_ptr(),
            replacement.as_ptr(),
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        Err(std::io::Error::last_os_error().to_string())
    } else {
        Ok(())
    }
}

/// 临时文件完成写入、sync 并关闭后，才替换正式文件。
fn replace_settings_file(temp: &Path, target: &Path) -> Result<(), String> {
    let result = {
        #[cfg(windows)]
        {
            if target.exists() {
                replace_file_w(target, temp)
            } else {
                std::fs::rename(temp, target).map_err(|e| e.to_string())
            }
        }
        #[cfg(not(windows))]
        {
            std::fs::rename(temp, target).map_err(|e| e.to_string())
        }
    };
    if let Err(e) = result {
        let _ = std::fs::remove_file(temp);
        return Err(format!(
            "原子替换 settings.json 失败（{}）：{e}",
            target.display()
        ));
    }
    Ok(())
}

fn write_settings_atomic(path: &Path, json: &Value) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("settings.json 没有父目录：{}", path.display()))?;
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("创建设置目录失败（{}）：{e}", parent.display()))?;
    let content = serde_json::to_string_pretty(json)
        .map_err(|e| format!("序列化 settings.json 失败：{e}"))?;
    let temp = sidecar_path(path, "tmp");
    let result = (|| -> Result<(), String> {
        std::fs::write(&temp, content)
            .map_err(|e| format!("写入设置临时文件失败（{}）：{e}", temp.display()))?;
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&temp)
            .map_err(|e| format!("打开设置临时文件失败（{}）：{e}", temp.display()))?;
        file.sync_all()
            .map_err(|e| format!("同步设置临时文件失败（{}）：{e}", temp.display()))?;
        drop(file);
        replace_settings_file(&temp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

fn merge_settings_values_locked(
    path: &Path,
    patch: serde_json::Map<String, Value>,
) -> Result<(), String> {
    let mut json = read_settings_for_update(path)?;
    let obj = json
        .as_object_mut()
        .ok_or_else(|| "settings.json 顶层不是 JSON 对象".to_string())?;
    for (key, value) in patch {
        obj.insert(key, value);
    }
    write_settings_atomic(path, &json)
}

/// 写入指定 key（保留文件中的其它 key），任何失败都返回给调用方。
pub fn save_settings_value<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    key: &str,
    value: Value,
) -> Result<(), String> {
    let mut patch = serde_json::Map::new();
    patch.insert(key.to_string(), value);
    merge_settings_values(app, patch)
}

#[tauri::command]
pub fn get_setting_value(app: tauri::AppHandle, key: String) -> Result<Option<Value>, String> {
    read_settings_value_checked(&app, &key)
}

#[tauri::command]
pub fn set_setting_value(app: tauri::AppHandle, key: String, value: Value) -> Result<(), String> {
    save_settings_value(&app, &key, value)
}

/// 一次原子保存多个设置项，避免线程数、主题色等关联字段只写成功一半。
#[tauri::command]
pub fn set_setting_values(
    app: tauri::AppHandle,
    values: serde_json::Map<String, Value>,
) -> Result<(), String> {
    merge_settings_values(&app, values)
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
        let previous_entry = match run.get_value::<String, _>(RUN_ENTRY) {
            Ok(value) => Some(value),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(format!("读取开机自启注册表失败：{e}")),
        };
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
        } else if let Err(e) = run.delete_value(RUN_ENTRY) {
            if e.kind() != std::io::ErrorKind::NotFound {
                return Err(format!("关闭开机自启失败：{e}"));
            }
        }
        // 把静默/延迟选项一次原子写进 settings，前端启动时据此判断要不要弹窗
        let mut patch = serde_json::Map::new();
        patch.insert("autostart_silent".to_string(), Value::Bool(silent));
        patch.insert("autostart_delay_sec".to_string(), Value::from(delay));
        if let Err(error) = merge_settings_values(&app, patch) {
            let rollback = match previous_entry {
                Some(command) => run.set_value(RUN_ENTRY, &command).map_err(|e| e.to_string()),
                None => match run.delete_value(RUN_ENTRY) {
                    Ok(()) => Ok(()),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    Err(e) => Err(e.to_string()),
                },
            };
            return match rollback {
                Ok(()) => Err(format!("{error}；开机自启注册表已回滚")),
                Err(rollback_error) => Err(format!(
                    "{error}；开机自启注册表回滚也失败：{rollback_error}"
                )),
            };
        }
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
    save_settings_value(&app, "accel_keep_window_open", Value::Bool(enable))
}

/// 全量模式（默认关闭）：关闭时保持极简界面与现有 HTTP 下载体验，
/// 开启后才启用队列管理、代理管理、MCP、BitTorrent 与 Firefox 扩展入口。
pub fn full_mode_enabled<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> bool {
    read_settings_value(app, "full_mode_enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

#[tauri::command]
pub fn get_full_mode(app: tauri::AppHandle) -> bool {
    full_mode_enabled(&app)
}

#[tauri::command]
pub fn set_full_mode(app: tauri::AppHandle, enabled: bool) -> Result<(), String> {
    save_settings_value(&app, "full_mode_enabled", Value::Bool(enabled))
}

/// 读取「站点学习」开关（默认开启）。
#[tauri::command]
pub fn get_site_learning(app: tauri::AppHandle) -> bool {
    read_settings_value(&app, "accel_site_learning")
        .and_then(|v| v.as_bool())
        .unwrap_or(true)
}

/// 设置「站点学习」：关闭后不再记录/应用按域名的连接策略，已有缓存保留不删。
#[tauri::command]
pub fn set_site_learning(app: tauri::AppHandle, enable: bool) -> Result<(), String> {
    save_settings_value(&app, "accel_site_learning", Value::Bool(enable))?;
    nx_dl_engine::segment_coordinator::set_site_learning(enable);
    Ok(())
}

/// 启动/任务开始前把持久化的开关同步进引擎（命令之外的外部改动兜底）。
pub fn apply_site_learning_setting<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    let enabled = read_settings_value(app, "accel_site_learning")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    nx_dl_engine::segment_coordinator::set_site_learning(enabled);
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
    save_settings_value(&app, "ui_language", Value::String(v))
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
    match read_settings_value(app, "exit_behavior").and_then(|v| v.as_str().map(|s| s.to_string()))
    {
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
    save_settings_value(&app, "exit_behavior", Value::String(behavior))
}

/// 只允许打开内置白名单中的 HTTPS 页面，避免前端任意 URL 调起系统浏览器。
fn external_url_allowed(raw: &str) -> bool {
    const ALLOWED: [&str; 3] = [
        "https://gitcode.com/Lunath/Lunath_Download_Tool",
        "https://microsoftedge.microsoft.com/addons/detail/lunath_download_expand/",
        "https://developer.microsoft.com/microsoft-edge/webview2/",
    ];
    let Ok(parsed) = url::Url::parse(raw) else {
        return false;
    };
    parsed.scheme() == "https"
        && ALLOWED
            .iter()
            .any(|prefix| raw == *prefix || raw.starts_with(prefix))
}

#[tauri::command]
pub fn open_external_url(url: String) -> Result<(), String> {
    let url = url.trim();
    if !external_url_allowed(url) {
        return Err("该外部链接不在允许列表中".into());
    }
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let url_wide: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
        let verb: Vec<u16> = "open\0".encode_utf16().collect();
        let hinst = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                url_wide.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        if hinst as isize <= 32 {
            return Err(format!("打开浏览器失败（错误码 {}）", hinst as isize));
        }
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = url;
        Err("仅支持 Windows".into())
    }
}

/// 供其它模块原子合并多个设置字段（保留其它 key，BOM tolerant，带写锁）。
pub fn merge_settings_values<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    patch: serde_json::Map<String, Value>,
) -> Result<(), String> {
    if patch.is_empty() {
        return Ok(());
    }
    let _guard = SETTINGS_WRITE_LOCK
        .lock()
        .map_err(|_| "设置写入锁已中毒".to_string())?;
    let path = settings_path(app)?;
    merge_settings_values_locked(&path, patch)
}

/// 删除一个设置 key（保留其它 key）。功能自检写入探针后用它清理。
pub fn remove_settings_key<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    key: &str,
) -> Result<(), String> {
    let _guard = SETTINGS_WRITE_LOCK
        .lock()
        .map_err(|_| "设置写入锁已中毒".to_string())?;
    let path = settings_path(app)?;
    let mut json = read_settings_for_update(&path)?;
    let removed = json
        .as_object_mut()
        .map(|obj| obj.remove(key))
        .unwrap_or(None);
    if removed.is_some() {
        write_settings_atomic(&path, &json)?;
    }
    Ok(())
}

/// settings.json 的完整路径（自检结果与诊断信息展示用）。
pub fn settings_path_display<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> String {
    settings_path(app)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|e| e)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "lunath-settings-{name}-{}-{}",
            std::process::id(),
            SETTINGS_FILE_SEQ.fetch_add(1, Ordering::Relaxed)
        ))
    }

    #[test]
    fn 原子写入创建目录并保留完整_json() {
        let dir = test_dir("atomic");
        let path = dir.join("settings.json");
        write_settings_atomic(&path, &serde_json::json!({ "keep": true })).unwrap();
        let mut patch = serde_json::Map::new();
        patch.insert("threads".to_string(), serde_json::json!(24));
        patch.insert("manual".to_string(), serde_json::json!(true));
        merge_settings_values_locked(&path, patch).unwrap();
        let saved = parse_settings(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["keep"], true);
        assert_eq!(saved["threads"], 24);
        assert_eq!(saved["manual"], true);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn 损坏_json_备份后报错且不覆盖原文件() {
        let dir = test_dir("corrupt");
        let path = dir.join("settings.json");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, "{ broken json").unwrap();
        let error = read_settings_for_update(&path).unwrap_err();
        assert!(error.contains("已备份"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ broken json");
        let backup = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.to_string_lossy().contains(".corrupt-"))
            .expect("应生成损坏文件备份");
        assert_eq!(std::fs::read_to_string(backup).unwrap(), "{ broken json");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn 读取兼容_utf8_bom() {
        let parsed = parse_settings("\u{feff}{\"theme-mode\":\"dark\"}").unwrap();
        assert_eq!(parsed["theme-mode"], "dark");
    }

    #[test]
    fn ipc_读取区分缺失键与损坏文件() {
        let dir = test_dir("checked-read");
        let path = dir.join("settings.json");
        assert_eq!(read_checked_value_at(&path, "theme-mode").unwrap(), None);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, "{ broken json").unwrap();
        let error = read_checked_value_at(&path, "theme-mode").unwrap_err();
        assert!(error.contains("已备份"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ broken json");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn external_urls_are_strictly_allowlisted() {
        assert!(external_url_allowed(
            "https://gitcode.com/Lunath/Lunath_Download_Tool"
        ));
        assert!(external_url_allowed(
            "https://microsoftedge.microsoft.com/addons/detail/lunath_download_expand/abc"
        ));
        assert!(!external_url_allowed("http://gitcode.com/Lunath/Lunath_Download_Tool"));
        assert!(!external_url_allowed(
            "https://gitcode.com.evil.example/Lunath/Lunath_Download_Tool"
        ));
        assert!(!external_url_allowed("file:///C:/Windows/System32/cmd.exe"));
    }
}
