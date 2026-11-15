//! settings.json 读写工具。
//!
//! 前端用 @tauri-apps/plugin-store 的 LazyStore 写 settings.json，
//! 后端要与前端共用同一份文件，因此这里直接按 JSON 读写，
//! 并且**保留文件里的其它 key**（前端可能同时在写别的设置项）。

use serde_json::Value;
use std::sync::Mutex;
use tauri::Manager;

/// 写锁：前端与后端都可能并发改同一份文件，串行化避免互相覆盖。
static SETTINGS_WRITE_LOCK: Mutex<()> = Mutex::new(());

/// settings.json 的绝对路径（放在应用数据目录）。
fn settings_path(app: &tauri::AppHandle) -> Option<std::path::PathBuf> {
    let dir = app.path().app_data_dir().ok()?;
    Some(dir.join("settings.json"))
}

/// 解析 settings.json 内容。
///
/// 容忍 UTF-8 BOM：Windows 上用 PowerShell `Set-Content -Encoding UTF8` 或
/// 部分编辑器写出的文件会带 BOM，serde_json 直接解析会失败，
/// 于是设置项全部静默失效（表现为主题不生效、配置读不到）。
fn parse_settings(content: &str) -> Option<Value> {
    let trimmed = content.strip_prefix('\u{feff}').unwrap_or(content);
    serde_json::from_str(trimmed).ok()
}

/// 读取指定 key 的值；键不存在或文件损坏时返回 None。
pub fn read_settings_value(app: &tauri::AppHandle, key: &str) -> Option<Value> {
    let path = settings_path(app)?;
    let content = std::fs::read_to_string(path).ok()?;
    let json = parse_settings(&content)?;
    json.get(key).cloned()
}

/// 写入指定 key（保留文件中的其它 key）。
pub fn save_settings_value(app: &tauri::AppHandle, key: &str, value: Value) {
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
            let _ = std::fs::write(&path, content);
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (app, key, value);
    }
}
