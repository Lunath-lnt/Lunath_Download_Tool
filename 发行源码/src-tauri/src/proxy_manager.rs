//! 代理配置管理。
//!
//! 支持全局代理、按 URL/host 规则选择代理、强制直连，以及 HTTP/HTTPS/
//! SOCKS4/SOCKS4a/SOCKS5 协议。代理密码只在保存时经过 Windows DPAPI 加密，
//! 前端读取接口只返回 `has_password`，不会回传明文。

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use nx_dl_engine::proxy_config::{ProxyConfig, ProxyMode, ProxyType};
use serde::{Deserialize, Serialize};
use tauri::Manager;

static STORE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProxyProfileStored {
    id: String,
    name: String,
    protocol: String,
    host: String,
    port: u16,
    #[serde(default)]
    username: String,
    /// DPAPI 密文的十六进制表示；绝不写入日志或返回前端。
    #[serde(default)]
    password_protected: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyProfileView {
    pub id: String,
    pub name: String,
    pub protocol: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub has_password: bool,
}

impl From<&ProxyProfileStored> for ProxyProfileView {
    fn from(p: &ProxyProfileStored) -> Self {
        Self {
            id: p.id.clone(),
            name: p.name.clone(),
            protocol: p.protocol.clone(),
            host: p.host.clone(),
            port: p.port,
            username: p.username.clone(),
            has_password: !p.password_protected.is_empty(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyRule {
    pub id: String,
    /// URL 前缀、host、`*.example.com` 或含 `*` 的通配模式。
    pub pattern: String,
    /// `direct` / `system` / `proxy`
    pub action: String,
    #[serde(default)]
    pub proxy_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyPolicy {
    /// `direct` / `system` / `proxy`
    pub default_action: String,
    #[serde(default)]
    pub default_proxy_id: Option<String>,
    #[serde(default)]
    pub rules: Vec<ProxyRule>,
}

impl Default for ProxyPolicy {
    fn default() -> Self {
        Self {
            default_action: "direct".to_string(),
            default_proxy_id: None,
            rules: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct ProxyStore {
    #[serde(default)]
    profiles: Vec<ProxyProfileStored>,
    #[serde(default)]
    policy: ProxyPolicy,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyProfileInput {
    pub id: Option<String>,
    pub name: String,
    pub protocol: String,
    pub host: String,
    pub port: u16,
    #[serde(default)]
    pub username: String,
    /// `None`/空串表示保留旧密码；`clearPassword=true` 才清除。
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub clear_password: bool,
}

fn store_path(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("无法获取应用数据目录：{e}"))?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建应用数据目录失败：{e}"))?;
    Ok(dir.join("proxy-config.json"))
}

fn load_store_at(path: &Path) -> Result<ProxyStore, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(text.trim_start_matches('\u{feff}'))
            .map_err(|e| format!("代理配置损坏：{e}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(ProxyStore::default()),
        Err(e) => Err(format!("读取代理配置失败：{e}")),
    }
}

#[cfg(windows)]
fn replace_file(replaced: &Path, replacement: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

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
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn save_store_at(path: &Path, store: &ProxyStore) -> Result<(), String> {
    let body = serde_json::to_vec_pretty(store).map_err(|e| format!("序列化代理配置失败：{e}"))?;
    let tmp = path.with_extension(format!("json.tmp-{}", std::process::id()));
    std::fs::write(&tmp, body).map_err(|e| format!("写入代理配置临时文件失败：{e}"))?;
    let result = {
        #[cfg(windows)]
        {
            if path.exists() {
                replace_file(path, &tmp).map_err(|e| e.to_string())
            } else {
                std::fs::rename(&tmp, path).map_err(|e| e.to_string())
            }
        }
        #[cfg(not(windows))]
        {
            std::fs::rename(&tmp, path).map_err(|e| e.to_string())
        }
    };
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result.map_err(|e| format!("原子保存代理配置失败：{e}"))
}

fn valid_protocol(protocol: &str) -> bool {
    matches!(protocol, "http" | "https" | "socks4" | "socks4a" | "socks5")
}

fn clean_required(value: &str, label: &str, max: usize) -> Result<String, String> {
    let v = value.trim();
    if v.is_empty() || v.len() > max || v.chars().any(|c| c.is_control()) {
        return Err(format!("{label}不合法"));
    }
    Ok(v.to_string())
}

fn validate_policy(policy: &ProxyPolicy, store: &ProxyStore) -> Result<(), String> {
    let ids: std::collections::HashSet<&str> =
        store.profiles.iter().map(|p| p.id.as_str()).collect();
    let valid_action = |a: &str| matches!(a, "direct" | "system" | "proxy");
    if !valid_action(&policy.default_action) {
        return Err("默认代理动作不合法".into());
    }
    if policy.default_action == "proxy"
        && !policy
            .default_proxy_id
            .as_deref()
            .is_some_and(|id| ids.contains(id))
    {
        return Err("默认动作选择了代理，但代理配置不存在".into());
    }
    for rule in &policy.rules {
        if rule.pattern.trim().is_empty()
            || rule.pattern.len() > 512
            || rule.pattern.chars().any(|c| c.is_control())
        {
            return Err("代理规则的匹配模式不合法".into());
        }
        if !valid_action(&rule.action) {
            return Err("代理规则动作不合法".into());
        }
        if rule.action == "proxy"
            && !rule
                .proxy_id
                .as_deref()
                .is_some_and(|id| ids.contains(id))
        {
            return Err("代理规则引用了不存在的代理".into());
        }
    }
    Ok(())
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn hex_decode(raw: &str) -> Result<Vec<u8>, String> {
    if raw.len() % 2 != 0 {
        return Err("加密代理密码格式损坏".into());
    }
    let mut out = Vec::with_capacity(raw.len() / 2);
    let bytes = raw.as_bytes();
    for pair in bytes.chunks_exact(2) {
        let hi = (pair[0] as char)
            .to_digit(16)
            .ok_or_else(|| "加密代理密码格式损坏".to_string())?;
        let lo = (pair[1] as char)
            .to_digit(16)
            .ok_or_else(|| "加密代理密码格式损坏".to_string())?;
        out.push(((hi << 4) | lo) as u8);
    }
    Ok(out)
}

/// 供任务请求头持久化复用的本机 DPAPI 加密（十六进制密文）。
pub(crate) fn protect_secret(plain: &str) -> Result<String, String> {
    dpapi_protect(plain).map(|bytes| hex_encode(&bytes))
}

pub(crate) fn unprotect_secret(hex: &str) -> Result<String, String> {
    let bytes = hex_decode(hex)?;
    dpapi_unprotect(&bytes)
}

/// 原始字节版本机 DPAPI 加密（十六进制密文），用于扩展签名私钥等二进制机密。
pub(crate) fn protect_secret_bytes_hex(raw: &[u8]) -> Result<String, String> {
    dpapi_protect_bytes(raw).map(|bytes| hex_encode(&bytes))
}

pub(crate) fn unprotect_secret_bytes_hex(hex: &str) -> Result<Vec<u8>, String> {
    let bytes = hex_decode(hex)?;
    dpapi_unprotect_bytes(&bytes)
}

#[cfg(windows)]
fn dpapi_protect(plain: &str) -> Result<Vec<u8>, String> {
    dpapi_protect_bytes(plain.as_bytes())
}

#[cfg(not(windows))]
fn dpapi_protect(_plain: &str) -> Result<Vec<u8>, String> {
    Err("当前平台不支持安全保存代理密码".into())
}

#[cfg(windows)]
fn dpapi_unprotect(encrypted: &[u8]) -> Result<String, String> {
    let result = dpapi_unprotect_bytes(encrypted)?;
    String::from_utf8(result).map_err(|_| "代理密码编码损坏".to_string())
}

#[cfg(not(windows))]
fn dpapi_unprotect(_encrypted: &[u8]) -> Result<String, String> {
    Err("当前平台不支持读取代理密码".into())
}

#[cfg(windows)]
fn dpapi_protect_bytes(plain: &[u8]) -> Result<Vec<u8>, String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData,
    };

    let mut input = plain.to_vec();
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: input.len() as u32,
        pbData: input.as_mut_ptr(),
    };
    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    let ok = unsafe {
        CryptProtectData(
            &in_blob,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    input.fill(0);
    if ok == 0 {
        return Err(format!(
            "DPAPI 加密失败：{}",
            std::io::Error::last_os_error()
        ));
    }
    let result = unsafe {
        std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize).to_vec()
    };
    unsafe {
        LocalFree(out_blob.pbData as _);
    }
    Ok(result)
}

#[cfg(not(windows))]
fn dpapi_protect_bytes(_plain: &[u8]) -> Result<Vec<u8>, String> {
    Err("当前平台不支持安全保存机密".into())
}

#[cfg(windows)]
fn dpapi_unprotect_bytes(encrypted: &[u8]) -> Result<Vec<u8>, String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData,
    };

    let mut input = encrypted.to_vec();
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: input.len() as u32,
        pbData: input.as_mut_ptr(),
    };
    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    let ok = unsafe {
        CryptUnprotectData(
            &in_blob,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    input.fill(0);
    if ok == 0 {
        return Err(format!(
            "DPAPI 解密失败：{}",
            std::io::Error::last_os_error()
        ));
    }
    let result = unsafe {
        std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize).to_vec()
    };
    unsafe {
        LocalFree(out_blob.pbData as _);
    }
    Ok(result)
}

#[cfg(not(windows))]
fn dpapi_unprotect_bytes(_encrypted: &[u8]) -> Result<Vec<u8>, String> {
    Err("当前平台不支持读取机密".into())
}

/// 单个 URL 的代理选择：返回可交给 reqwest 的配置，以及不含地址/密码的说明。
pub(crate) fn proxy_config_for_url<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    url: &str,
) -> Result<(ProxyConfig, String), String> {
    let path = {
        let dir = app
            .path()
            .app_data_dir()
            .map_err(|e| format!("无法获取应用数据目录：{e}"))?;
        dir.join("proxy-config.json")
    };
    let _guard = STORE_LOCK
        .lock()
        .map_err(|_| "代理配置锁异常".to_string())?;
    let store = load_store_at(&path)?;
    drop(_guard);

    let mut selected_action = store.policy.default_action.as_str();
    let mut selected_id = store.policy.default_proxy_id.as_deref();
    for rule in &store.policy.rules {
        if proxy_rule_matches(url, &rule.pattern) {
            selected_action = rule.action.as_str();
            selected_id = rule.proxy_id.as_deref();
            break;
        }
    }
    match selected_action {
        "system" => Ok((
            ProxyConfig {
                mode: ProxyMode::System,
                ..ProxyConfig::default()
            },
            "系统代理".to_string(),
        )),
        "proxy" => {
            let profile = selected_id
                .and_then(|id| store.profiles.iter().find(|p| p.id == id))
                .ok_or_else(|| "选中的代理配置不存在".to_string())?;
            let mut password = String::new();
            if !profile.password_protected.is_empty() {
                let encrypted = hex_decode(&profile.password_protected)?;
                password = dpapi_unprotect(&encrypted)?;
            }
            let config = ProxyConfig {
                mode: ProxyMode::Manual,
                proxy_type: ProxyType::parse_str(&profile.protocol)
                    .ok_or_else(|| "代理协议不合法".to_string())?,
                host: profile.host.clone(),
                port: profile.port,
                username: profile.username.clone(),
                password,
                no_proxy_list: String::new(),
            };
            Ok((config, format!("代理：{}", profile.name)))
        }
        _ => Ok((ProxyConfig::default(), "直连".to_string())),
    }
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p = pattern.to_ascii_lowercase();
    let t = text.to_ascii_lowercase();
    let (pb, tb) = (p.as_bytes(), t.as_bytes());
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star, mut mark) = (None::<usize>, 0usize);
    while ti < tb.len() {
        if pi < pb.len() && (pb[pi] == b'?' || pb[pi] == tb[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pb.len() && pb[pi] == b'*' {
            star = Some(pi);
            pi += 1;
            mark = ti;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < pb.len() && pb[pi] == b'*' {
        pi += 1;
    }
    pi == pb.len()
}

fn proxy_rule_matches(url: &str, pattern: &str) -> bool {
    let pattern = pattern.trim();
    if pattern.contains("://") {
        return wildcard_match(pattern, url);
    }
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    let host = parsed.host_str().unwrap_or("");
    let host_port = parsed
        .port()
        .map(|p| format!("{host}:{p}"))
        .unwrap_or_else(|| host.to_string());
    let p = pattern.trim_start_matches("*.");
    if pattern.contains('*') || pattern.contains('?') {
        wildcard_match(pattern, host) || wildcard_match(pattern, &host_port)
    } else {
        host.eq_ignore_ascii_case(p) || host_port.eq_ignore_ascii_case(p)
    }
}

#[tauri::command]
pub fn proxy_list(app: tauri::AppHandle) -> Result<Vec<ProxyProfileView>, String> {
    let path = store_path(&app)?;
    let _guard = STORE_LOCK
        .lock()
        .map_err(|_| "代理配置锁异常".to_string())?;
    let store = load_store_at(&path)?;
    Ok(store.profiles.iter().map(ProxyProfileView::from).collect())
}

#[tauri::command]
pub fn proxy_save(
    app: tauri::AppHandle,
    profile: ProxyProfileInput,
) -> Result<ProxyProfileView, String> {
    let protocol = profile.protocol.trim().to_ascii_lowercase();
    if !valid_protocol(&protocol) {
        return Err("代理协议只支持 HTTP、HTTPS、SOCKS4、SOCKS4a、SOCKS5".into());
    }
    let name = clean_required(&profile.name, "代理名称", 64)?;
    let host = clean_required(&profile.host, "代理主机", 255)?;
    url::Host::parse(&host).map_err(|_| "代理主机必须是有效域名或 IP 地址".to_string())?;
    if profile.port == 0 {
        return Err("代理端口必须在 1-65535 之间".into());
    }
    if profile.username.len() > 255 || profile.username.chars().any(|c| c.is_control()) {
        return Err("代理用户名不合法".into());
    }
    let path = store_path(&app)?;
    let _guard = STORE_LOCK
        .lock()
        .map_err(|_| "代理配置锁异常".to_string())?;
    let mut store = load_store_at(&path)?;
    let id = profile
        .id
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("proxy-{}", uuid::Uuid::new_v4()));
    if id.len() > 80 || id.chars().any(|c| !c.is_ascii_alphanumeric() && c != '-') {
        return Err("代理标识不合法".into());
    }
    let existing = store.profiles.iter().position(|p| p.id == id);
    let old_encrypted = existing
        .map(|i| store.profiles[i].password_protected.clone())
        .unwrap_or_default();
    let password_protected = if profile.clear_password {
        String::new()
    } else if let Some(password) = profile.password.as_deref().filter(|p| !p.is_empty()) {
        if password.len() > 512 || password.chars().any(|c| c.is_control()) {
            return Err("代理密码不合法".into());
        }
        hex_encode(&dpapi_protect(password)?)
    } else {
        old_encrypted
    };
    let stored = ProxyProfileStored {
        id,
        name,
        protocol,
        host,
        port: profile.port,
        username: profile.username,
        password_protected,
    };
    let view = ProxyProfileView::from(&stored);
    if let Some(i) = existing {
        store.profiles[i] = stored;
    } else {
        store.profiles.push(stored);
    }
    save_store_at(&path, &store)?;
    Ok(view)
}

#[tauri::command]
pub async fn proxy_delete(app: tauri::AppHandle, id: String) -> Result<(), String> {
    let path = store_path(&app)?;
    {
        let _guard = STORE_LOCK
            .lock()
            .map_err(|_| "代理配置锁异常".to_string())?;
        let mut store = load_store_at(&path)?;
        let before = store.profiles.len();
        store.profiles.retain(|p| p.id != id);
        if store.profiles.len() == before {
            return Err("代理配置不存在".into());
        }
        if store.policy.default_proxy_id.as_deref() == Some(id.as_str()) {
            store.policy.default_action = "direct".into();
            store.policy.default_proxy_id = None;
        }
        for rule in &mut store.policy.rules {
            if rule.proxy_id.as_deref() == Some(id.as_str()) {
                rule.action = "direct".into();
                rule.proxy_id = None;
            }
        }
        save_store_at(&path, &store)?;
    }
    crate::download_accelerator::clear_site_learning_cache().await?;
    Ok(())
}

#[tauri::command]
pub fn proxy_policy_get(app: tauri::AppHandle) -> Result<ProxyPolicy, String> {
    let path = store_path(&app)?;
    let _guard = STORE_LOCK
        .lock()
        .map_err(|_| "代理配置锁异常".to_string())?;
    Ok(load_store_at(&path)?.policy)
}

#[tauri::command]
pub async fn proxy_policy_set(
    app: tauri::AppHandle,
    policy: ProxyPolicy,
) -> Result<(), String> {
    let path = store_path(&app)?;
    {
        let _guard = STORE_LOCK
            .lock()
            .map_err(|_| "代理配置锁异常".to_string())?;
        let mut store = load_store_at(&path)?;
        validate_policy(&policy, &store)?;
        store.policy = policy;
        save_store_at(&path, &store)?;
    }
    crate::download_accelerator::clear_site_learning_cache().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_and_wildcard_matching() {
        assert!(proxy_rule_matches(
            "https://sub.example.com/file",
            "*.example.com"
        ));
        assert!(proxy_rule_matches(
            "https://example.com:8443/file",
            "example.com:8443"
        ));
        assert!(proxy_rule_matches(
            "https://cdn.example.com/file",
            "https://*.example.com/*"
        ));
        assert!(!proxy_rule_matches(
            "https://example.net/file",
            "*.example.com"
        ));
    }

    #[test]
    fn policy_rejects_missing_proxy_reference() {
        let store = ProxyStore::default();
        let policy = ProxyPolicy {
            default_action: "proxy".into(),
            default_proxy_id: Some("missing".into()),
            rules: vec![],
        };
        assert!(validate_policy(&policy, &store).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn dpapi_roundtrip_does_not_store_plaintext() {
        let plain = "unit-test-not-a-real-secret";
        let encrypted = dpapi_protect(plain).unwrap();
        assert_ne!(encrypted, plain.as_bytes());
        assert_eq!(dpapi_unprotect(&encrypted).unwrap(), plain);
    }
}
