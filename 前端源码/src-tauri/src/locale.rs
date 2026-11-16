//! 读取系统语言标识（前端 i18n 用它决定初始语言）。
//!
//! 不引第三方 crate：Windows 读 GetUserDefaultLocaleName 的语言标记，
//! 其它平台退回 POSIX 的 LC_ALL / LANG 环境变量。

#[tauri::command]
pub fn get_system_locale() -> String {
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::Globalization::GetUserDefaultLocaleName;
        // LOCALE_NAME_MAX_LENGTH = 85，缓冲区给足余量
        let mut buf = [0u16; 128];
        // SAFETY: buf 长度按 API 约定给出，写入量由 API 自行约束
        let ok = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
        if ok != 0 {
            let s = String::from_utf16_lossy(&buf);
            let s = s.trim_end_matches('\0');
            if !s.is_empty() {
                return s.to_string();
            }
        }
        "zh-CN".to_string()
    }
    #[cfg(not(target_os = "windows"))]
    {
        for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
            if let Ok(v) = std::env::var(key) {
                if !v.trim().is_empty() {
                    return v.trim().to_string();
                }
            }
        }
        "zh-CN".to_string()
    }
}
