//! 浏览器扩展安装（企业策略 + 自托管 CRX3）。
//!
//! 旧做法让用户开「开发者模式」再「加载已解压的扩展程序」——这既是 Chrome/Edge
//! 报「不安全 / 未在商店中列出」的根源，也会在浏览器重启后被禁用。现在改为：
//!
//!   1. 扩展文件内嵌在 exe 里（安装目录/绿色版都不再依赖同目录扩展文件夹）
//!   2. 首次启用时生成本机 RSA 密钥，打包并签名出 CRX3
//!   3. 桥接服务（127.0.0.1:端口）提供 update.xml 与 CRX
//!   4. 写入 HKCU 的 ExtensionInstallForcelist 策略，浏览器按策略静默安装
//!
//! 策略只写当前用户、只写本程序自己的那一项；关闭开关时原样删掉。
//! 浏览器不会把策略下发的扩展当「开发者模式扩展」，因此不再出现不安全提示。

use std::path::PathBuf;
use tauri::Manager;

use crate::extension_pack;

/// 安装/自动升级全局串行锁：两条路径同时写同一份 CRX/注册表会互踩临时文件，
/// 失败回滚还可能删掉另一条刚写好的安装。
static INSTALL_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 应用数据目录下的扩展工作区。
fn work_dir(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let data = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("拿不到应用数据目录：{e}"))?;
    std::fs::create_dir_all(&data).map_err(|e| format!("创建应用数据目录失败：{e}"))?;
    Ok(data)
}

fn key_path(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    Ok(work_dir(app)?.join("extension-key.bin"))
}

fn crx_path(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    Ok(work_dir(app)?.join("extension").join("extension.crx"))
}

fn update_xml_path(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    Ok(work_dir(app)?.join("extension").join("update.xml"))
}

/// 当前写入的更新清单内容（桥接服务读取后原样返回）。
pub fn read_update_xml(app: &tauri::AppHandle) -> Option<String> {
    let path = update_xml_path(app).ok()?;
    std::fs::read_to_string(path).ok()
}

pub fn read_crx(app: &tauri::AppHandle) -> Option<Vec<u8>> {
    let path = crx_path(app).ok()?;
    std::fs::read(path).ok()
}

// ---------------------------------------------------------------------------
// 浏览器策略（HKCU）
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod policy {
    use std::path::Path;
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE};
    use winreg::RegKey;

    /// Chromium 系浏览器的策略根（HKCU/HKLM 都尝试：非托管机器上部分版本
    /// 只认 HKLM，管理员身份运行时写 HKLM 就能生效）。
    const POLICY_BASES: [&str; 2] = [
        r"Software\Policies\Google\Chrome",
        r"Software\Policies\Microsoft\Edge",
    ];
    /// 外部扩展注册表根（浏览器启动时读取 path/version 并安装本地 CRX）。
    const EXTERNAL_BASES: [&str; 2] = [
        r"Software\Google\Chrome\Extensions",
        r"Software\Microsoft\Edge\Extensions",
    ];

    fn hives() -> [isize; 2] {
        [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
    }

    fn free_name(key: &RegKey) -> String {
        for i in 1..=99 {
            if key.get_value::<String, _>(&i.to_string()).is_err() {
                return i.to_string();
            }
        }
        "99".to_string()
    }

    /// 写入一个字符串值（HKLM 无权限时静默跳过）。
    fn set(root: isize, path: &str, name: &str, value: &str) {
        if let Ok((key, _)) = RegKey::predef(root).create_subkey(path) {
            let _ = key.set_value(name, &value);
        }
    }

    fn read_any(root: isize, path: &str, id: &str) -> bool {
        RegKey::predef(root)
            .open_subkey_with_flags(path, KEY_READ)
            .map(|key| {
                key.enum_values()
                    .flatten()
                    .any(|(_, v)| v.to_string().contains(id))
            })
            .unwrap_or(false)
    }

    /// 策略里是否已经有本扩展（force-install 条目）。
    pub fn has_id(ext_id: &str) -> bool {
        POLICY_BASES.iter().any(|base| {
            let path = format!(r"{base}\ExtensionInstallForcelist");
            hives().iter().any(|root| read_any(*root, &path, ext_id))
        })
    }

    /// 外部扩展注册表是否已写入（浏览器会据此安装本地 CRX）。
    pub fn external_registered(ext_id: &str) -> bool {
        EXTERNAL_BASES.iter().any(|base| {
            let path = format!(r"{base}\{ext_id}");
            hives()
                .iter()
                .any(|root| RegKey::predef(*root).open_subkey_with_flags(&path, KEY_READ).is_ok())
        })
    }

    /// 写入全部策略：
    ///   - ExtensionInstallForcelist：托管设备上静默安装（非托管机器会被浏览器标 BLOCKED）
    ///   - ExtensionInstallAllowlist  ：允许该 ID
    ///   - ExtensionInstallSources    ：允许本地更新源发起安装
    ///   - ExtensionSettings          ：显式 force_installed + update_url
    /// 非托管机器上真正落地靠外部扩展注册表；策略只是"在有条件时更彻底"。
    pub fn install(ext_id: &str, update_url: &str) -> Result<bool, String> {
        // 从 http://127.0.0.1:5212/update.xml 取 origin
        let origin = update_url
            .rsplit_once('/')
            .map(|(o, _)| o)
            .unwrap_or(update_url);
        let entry = format!("{ext_id};{update_url}");
        let settings = format!(
            r#"{{"installation_mode":"force_installed","update_url":"{update_url}"}}"#
        );
        let source = format!("{origin}/*");

        for base in POLICY_BASES {
            for root in hives() {
                let forcelist = format!(r"{base}\ExtensionInstallForcelist");
                if let Ok((key, _)) = RegKey::predef(root).create_subkey(&forcelist) {
                    let existing = key
                        .enum_values()
                        .flatten()
                        .find(|(_, v)| v.to_string().contains(ext_id))
                        .map(|(n, _)| n);
                    let name = existing.unwrap_or_else(|| free_name(&key));
                    let _ = key.set_value(&name, &entry);
                }
                let allow = format!(r"{base}\ExtensionInstallAllowlist");
                set_list(root, &allow, ext_id);
                let sources = format!(r"{base}\ExtensionInstallSources");
                set_list(root, &sources, &source);
                let settings_path = format!(r"{base}\ExtensionSettings");
                set(root, &settings_path, ext_id, &settings);
            }
        }
        Ok(true)
    }

    /// 往列表型策略里写一条：已经有内容相同的值就沿用它的名字，不再追加；
    /// 旧版本积下来的重复值顺手清掉，只留一条。
    /// （原来每装一次就新起一个序号，同一台机器上会越积越多条一模一样的值。）
    fn set_list(root: isize, path: &str, value: &str) {
        let Ok((key, _)) = RegKey::predef(root).create_subkey(path) else {
            return;
        };
        let mut same: Vec<String> = key
            .enum_values()
            .flatten()
            .filter(|(_, v)| v.to_string() == value)
            .map(|(n, _)| n)
            .collect();
        let name = if same.is_empty() {
            free_name(&key)
        } else {
            // 第一条留下（重写一遍），其余相同的删掉
            for extra in same.drain(1..) {
                let _ = key.delete_value(&extra);
            }
            same.remove(0)
        };
        let _ = key.set_value(&name, &value);
    }

    /// 删除本程序写入的全部策略（保留给「卸载扩展」类操作使用）。
    #[allow(dead_code)]
    pub fn uninstall(ext_id: &str, update_secret: Option<&str>) -> Result<(), String> {
        for base in POLICY_BASES {
            for root in hives() {
                for kind in [
                    "ExtensionInstallForcelist",
                    "ExtensionInstallAllowlist",
                ] {
                    let path = format!(r"{base}\{kind}");
                    if let Ok(key) = RegKey::predef(root).open_subkey_with_flags(&path, KEY_READ | KEY_WRITE) {
                        let victims: Vec<String> = key
                            .enum_values()
                            .flatten()
                            .filter(|(_, v)| v.to_string().contains(ext_id))
                            .map(|(n, _)| n)
                            .collect();
                        for name in victims {
                            let _ = key.delete_value(&name);
                        }
                    }
                }
                // 扩展级设置（值名就是扩展 ID）
                let settings = format!(r"{base}\ExtensionSettings");
                if let Ok(key) =
                    RegKey::predef(root).open_subkey_with_flags(&settings, KEY_READ | KEY_WRITE)
                {
                    let _ = key.delete_value(ext_id);
                }
                // 本地更新源：只认本程序写的那一种（回环地址 + /ext/*），
                // 别的软件登记的回环安装源不碰
                let sources = format!(r"{base}\ExtensionInstallSources");
                if let Ok(key) =
                    RegKey::predef(root).open_subkey_with_flags(&sources, KEY_READ | KEY_WRITE)
                {
                    let victims: Vec<String> = key
                        .enum_values()
                        .flatten()
                        .filter(|(_, v)| {
                            let s = v.to_string();
                            let token_match = update_secret.is_some_and(|token| {
                                s.starts_with("http://127.0.0.1:")
                                    && s.ends_with(&format!("/ext/{token}/*"))
                            });
                            token_match || s == "http://127.0.0.1:5212/ext/*"
                        })
                        .map(|(n, _)| n)
                        .collect();
                    for name in victims {
                        let _ = key.delete_value(&name);
                    }
                }
            }
        }
        Ok(())
    }

    /// 注册外部扩展：浏览器启动时按 path/version 安装本地 CRX（无需开发者模式）。
    pub fn register_external(ext_id: &str, crx: &Path, version: &str) -> bool {
        let crx_text = crx.to_string_lossy().to_string();
        let mut ok = false;
        for base in EXTERNAL_BASES {
            for root in hives() {
                let path = format!(r"{base}\{ext_id}");
                if let Ok((key, _)) = RegKey::predef(root).create_subkey(&path) {
                    let _ = key.set_value("path", &crx_text);
                    let _ = key.set_value("version", &version);
                    ok = true;
                }
            }
        }
        ok
    }

    /// 回读外部扩展注册表，确认 path/version 与期望一致。
    pub fn external_ok(ext_id: &str, crx: &Path, version: &str) -> bool {
        let want_path = crx.to_string_lossy().to_string();
        EXTERNAL_BASES.iter().any(|base| {
            let path = format!(r"{base}\{ext_id}");
            hives().iter().any(|root| {
                RegKey::predef(*root)
                    .open_subkey_with_flags(&path, KEY_READ)
                    .map(|key| {
                        let got_path = key.get_value::<String, _>("path").ok();
                        let got_ver = key.get_value::<String, _>("version").ok();
                        got_path.as_deref() == Some(want_path.as_str())
                            && got_ver.as_deref() == Some(version)
                    })
                    .unwrap_or(false)
            })
        })
    }

    /// 移除外部扩展注册表项（保留给「卸载扩展」类操作使用）。
    #[allow(dead_code)]
    pub fn unregister_external(ext_id: &str) {
        for base in EXTERNAL_BASES {
            for root in hives() {
                let path = format!(r"{base}\{ext_id}");
                let _ = RegKey::predef(root).delete_subkey_all(&path);
            }
        }
    }

    /// 卸载用：按 CRX 路径清外部扩展登记，不依赖扩展 ID——旧版本可能用过别的
    /// 密钥、登记在另一个 ID 下，只认「path 指向本程序数据目录」这一条。
    /// 返回删掉的项数。
    pub fn unregister_external_by_crx_dir(crx_dir: &Path, known_id: &str) -> usize {
        let prefix = crx_dir.to_string_lossy().to_lowercase();
        if prefix.is_empty() {
            return 0;
        }
        let mut removed = 0;
        for base in EXTERNAL_BASES {
            for root in hives() {
                let Ok(key) = RegKey::predef(root).open_subkey_with_flags(base, KEY_READ) else {
                    continue;
                };
                let ids: Vec<String> = key.enum_keys().flatten().collect();
                for id in ids {
                    let path = format!(r"{base}\{id}");
                    let Ok(sub) = RegKey::predef(root).open_subkey_with_flags(&path, KEY_READ)
                    else {
                        continue;
                    };
                    let crx: String = sub.get_value("path").unwrap_or_default();
                    let ours = crx.to_lowercase().starts_with(&prefix)
                        || (!known_id.is_empty() && id.eq_ignore_ascii_case(known_id));
                    if ours && RegKey::predef(root).delete_subkey_all(&path).is_ok() {
                        removed += 1;
                    }
                }
            }
        }
        removed
    }

    /// 清理后还剩多少登记项（卸载程序用来判断是否删干净）。
    pub fn leftovers(ext_id: &str) -> usize {
        let mut left = 0;
        for base in POLICY_BASES {
            for root in hives() {
                for kind in [
                    "ExtensionInstallForcelist",
                    "ExtensionInstallAllowlist",
                ] {
                    let path = format!(r"{base}\{kind}");
                    if read_any(root, &path, ext_id) {
                        left += 1;
                    }
                }
                let settings = format!(r"{base}\ExtensionSettings");
                if let Ok(key) = RegKey::predef(root).open_subkey_with_flags(&settings, KEY_READ) {
                    if key.get_value::<String, _>(ext_id).is_ok() {
                        left += 1;
                    }
                }
            }
        }
        if external_registered(ext_id) {
            left += 1;
        }
        left
    }
}

#[cfg(not(windows))]
mod policy {
    use std::path::Path;
    pub fn has_id(_id: &str) -> bool {
        false
    }
    pub fn external_registered(_id: &str) -> bool {
        false
    }
    pub fn install(_id: &str, _url: &str) -> Result<bool, String> {
        Err("仅支持 Windows".into())
    }
    pub fn uninstall(_id: &str) -> Result<(), String> {
        Ok(())
    }
    pub fn external_ok(_id: &str, _crx: &Path, _version: &str) -> bool {
        false
    }
    pub fn register_external(_id: &str, _crx: &Path, _version: &str) -> bool {
        false
    }
    pub fn unregister_external(_id: &str) {}
    pub fn unregister_external_by_crx_dir(_crx_dir: &Path, _known_id: &str) -> usize {
        0
    }
    pub fn leftovers(_id: &str) -> usize {
        0
    }
}

// ---------------------------------------------------------------------------
// 浏览器探测
// ---------------------------------------------------------------------------

/// 已安装的 Chromium 系浏览器（只报真正装了的）。
pub fn installed_browsers() -> Vec<(String, PathBuf)> {
    let pf = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".into());
    let pf86 =
        std::env::var("ProgramFiles(x86)").unwrap_or_else(|_| r"C:\Program Files (x86)".into());
    let local = std::env::var("LOCALAPPDATA").unwrap_or_default();

    let mut out: Vec<(String, PathBuf)> = Vec::new();
    let mut push = |name: &str, path: PathBuf| {
        if path.is_file() {
            out.push((name.to_string(), path));
        }
    };
    // Edge 优先：与历史行为一致，避免只装了 Chrome 时脚本按 Chrome 走却仍找 Edge 窗口。
    push(
        "Edge",
        PathBuf::from(&pf86).join(r"Microsoft\Edge\Application\msedge.exe"),
    );
    push(
        "Edge",
        PathBuf::from(&pf).join(r"Microsoft\Edge\Application\msedge.exe"),
    );
    if !local.is_empty() {
        push(
            "Edge",
            PathBuf::from(&local).join(r"Microsoft\Edge\Application\msedge.exe"),
        );
    }
    push(
        "Chrome",
        PathBuf::from(&pf).join(r"Google\Chrome\Application\chrome.exe"),
    );
    push(
        "Chrome",
        PathBuf::from(&pf86).join(r"Google\Chrome\Application\chrome.exe"),
    );
    if !local.is_empty() {
        push(
            "Chrome",
            PathBuf::from(&local).join(r"Google\Chrome\Application\chrome.exe"),
        );
    }
    out
}

// ---------------------------------------------------------------------------
// 状态 / 安装 / 核验
// ---------------------------------------------------------------------------

#[derive(serde::Serialize)]
pub struct ExtensionStatus {
    pub bridge_running: bool,
    pub port: u16,
    pub last_ping_ms: u64,
    pub ping_age_sec: i64,
    /// 扩展文件已释放
    pub extracted: bool,
    /// 文件 + CRX + 注册表三项齐全
    pub installed: bool,
    /// 应用层「启用接管」开关（扩展后台会同步）
    pub takeover: bool,
    pub policy_installed: bool,
    pub external_registered: bool,
    pub ext_id: String,
    pub version: String,
    pub browser: String,
    pub dir: String,
    /// 最近一次心跳自报的扩展版本（空串 = 没有心跳，或心跳来自不带版本号的旧版扩展）
    pub ping_version: String,
    /// 浏览器里出现过旧版扩展副本（心跳不带版本号 / 投递不带下载项 id）
    pub legacy_ext: bool,
}

impl ExtensionStatus {
    pub fn unknown() -> Self {
        Self {
            ping_version: String::new(),
            legacy_ext: crate::bridge_server::legacy_extension_seen(),
            bridge_running: crate::bridge_server::is_running(),
            port: crate::bridge_server::current_port(),
            last_ping_ms: 0,
            ping_age_sec: -1,
            extracted: false,
            installed: false,
            takeover: false,
            policy_installed: false,
            external_registered: false,
            ext_id: String::new(),
            version: extension_pack::EXT_VERSION.to_string(),
            browser: String::new(),
            dir: String::new(),
        }
    }
}

#[derive(serde::Serialize)]
pub struct ExtensionCheck {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

#[derive(serde::Serialize)]
pub struct ExtensionInstallResult {
    pub ok: bool,
    pub ext_id: String,
    pub version: String,
    pub browser: String,
    /// 同版本且完整性校验通过，未重写 CRX
    pub reused: bool,
    pub crx_written: bool,
    pub registry_ok: bool,
    pub policy_ok: bool,
    pub warnings: Vec<String>,
    pub dir: String,
    pub message: String,
}

#[derive(serde::Serialize)]
pub struct ExtensionVerifyReport {
    pub ok: bool,
    pub ext_id: String,
    pub version: String,
    pub browser: String,
    pub heartbeat_age_sec: i64,
    pub checks: Vec<ExtensionCheck>,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn heartbeat_age_sec() -> i64 {
    let last = crate::bridge_server::last_extension_ping_ms();
    if last == 0 {
        -1
    } else {
        ((now_ms() as u64).saturating_sub(last) / 1000) as i64
    }
}

/// 应用层「启用接管」：写入 settings，扩展后台通过 /extension/config 同步。
pub fn takeover_enabled<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> bool {
    crate::settings::read_settings_value(app, "extension_takeover")
        .and_then(|v| v.as_bool())
        .unwrap_or(true)
}

#[tauri::command]
pub fn extension_set_takeover(app: tauri::AppHandle, enabled: bool) -> Result<(), String> {
    crate::settings::save_settings_value(&app, "extension_takeover", serde_json::json!(enabled))?;
    log::info!("[ext] takeover -> {enabled}");
    Ok(())
}

pub(crate) fn current_ext_id(app: &tauri::AppHandle) -> Option<String> {
    ext_id_from_key(&key_path(app).ok()?)
}

/// extension-key.bin 的新格式：`dpapi:<hex>`（当前用户 DPAPI 密文）。
/// 旧版明文 RSAPRIVATEBLOB 继续可读，并在下次加载时迁移为密文。
const KEY_FILE_PREFIX: &str = "dpapi:";

fn is_protected_key_file(raw: &[u8]) -> bool {
    std::str::from_utf8(raw)
        .ok()
        .is_some_and(|text| text.trim_start().starts_with(KEY_FILE_PREFIX))
}

fn decode_key_file(raw: &[u8]) -> Result<Vec<u8>, String> {
    if let Ok(text) = std::str::from_utf8(raw) {
        if let Some(hex) = text.trim().strip_prefix(KEY_FILE_PREFIX) {
            return crate::proxy_manager::unprotect_secret_bytes_hex(hex);
        }
    }
    if raw.is_empty() {
        return Err("扩展密钥文件为空".into());
    }
    Ok(raw.to_vec())
}

fn encode_key_file(private_blob: &[u8]) -> Result<Vec<u8>, String> {
    let hex = crate::proxy_manager::protect_secret_bytes_hex(private_blob)?;
    Ok(format!("{KEY_FILE_PREFIX}{hex}").into_bytes())
}

/// 从本机私钥文件算出扩展 ID（ID 由公钥派生，装机后不变）。
fn ext_id_from_key(key_file: &std::path::Path) -> Option<String> {
    let raw = std::fs::read(key_file).ok()?;
    let blob = decode_key_file(&raw).ok()?;
    let spki = extension_pack::spki_from_private_blob(&blob).ok()?;
    Some(extension_pack::extension_id(&spki))
}

/// 卸载程序调用（`Lunath Download Tool.exe --cleanup-extension`）：清掉本程序写进
/// 注册表的浏览器扩展登记——外部扩展项和强制安装策略。
///
/// 程序卸载后桥接服务就没了，这些登记不删的话，浏览器里会留下一个
/// 「由组织管理」、用户自己关不掉也卸不掉的扩展。
/// 返回没删干净的项数（0 = 干净；非 0 多半是 HKLM 没权限，属正常）。
pub fn cleanup_for_uninstall() -> usize {
    #[cfg(windows)]
    {
        // 与 Tauri 的 app_data_dir 同口径：%APPDATA%\<identifier>
        let Some(data) = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .map(|d| d.join("LunathDownloadTool"))
        else {
            return 0;
        };
        let ext_id = ext_id_from_key(&data.join("extension-key.bin"));
        if let Some(id) = ext_id.as_deref() {
            let token = crate::bridge_server::read_stored_token(&data.join("bridge-token.txt"));
            let _ = policy::uninstall(id, token.as_deref());
        }
        policy::unregister_external_by_crx_dir(
            &data.join("extension"),
            ext_id.as_deref().unwrap_or(""),
        );
        match ext_id {
            Some(id) => policy::leftovers(&id),
            None => 0,
        }
    }
    #[cfg(not(windows))]
    {
        0
    }
}

/// 带重试的小工具（杀软/索引器偶尔会短暂占用文件）。
fn retry_io<T>(mut f: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    let mut last = None;
    for _ in 0..3 {
        match f() {
            Ok(v) => return Ok(v),
            Err(e) => {
                last = Some(e);
                std::thread::sleep(std::time::Duration::from_millis(180));
            }
        }
    }
    Err(last.unwrap())
}

fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp-write");
    retry_io(|| std::fs::write(&tmp, bytes))?;
    let result = retry_io(|| {
        #[cfg(windows)]
        {
            if path.exists() {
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
                let replaced: Vec<u16> = path
                    .as_os_str()
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect();
                let replacement: Vec<u16> = tmp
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
            } else {
                std::fs::rename(&tmp, path)
            }
        }
        #[cfg(not(windows))]
        {
            std::fs::rename(&tmp, path)
        }
    });
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn load_or_create_key(app: &tauri::AppHandle) -> Result<Vec<u8>, String> {
    let file = key_path(app)?;
    match std::fs::read(&file) {
        Ok(raw) if !raw.is_empty() => {
            let blob = decode_key_file(&raw)
                .map_err(|e| format!("读取扩展密钥失败（不会自动更换扩展 ID）：{e}"))?;
            if !is_protected_key_file(&raw) {
                // 旧版明文私钥：迁移为 DPAPI 密文。迁移失败不影响本次使用。
                if let Ok(protected) = encode_key_file(&blob) {
                    let _ = write_atomic(&file, &protected);
                }
            }
            return Ok(blob);
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("读取扩展密钥失败：{e}")),
    }
    #[cfg(windows)]
    {
        let mut last = String::new();
        for _ in 0..3 {
            match extension_pack::cng_generate() {
                Ok(key) => {
                    let protected = encode_key_file(&key.private_blob)
                        .map_err(|e| format!("加密扩展密钥失败：{e}"))?;
                    retry_io(|| write_atomic(&file, &protected))
                        .map_err(|e| format!("保存扩展密钥失败：{e}"))?;
                    return Ok(key.private_blob);
                }
                Err(e) => last = e,
            }
        }
        Err(format!("生成本机扩展密钥失败：{last}"))
    }
    #[cfg(not(windows))]
    {
        Err("仅支持 Windows".into())
    }
}

fn update_xml_text(ext_id: &str, port: u16, update_secret: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <gupdate xmlns=\"http://www.google.com/update2/response\" protocol=\"2.0\">\n\
         \x20 <app appid=\"{ext_id}\">\n\
         \x20   <updatecheck codebase=\"http://127.0.0.1:{port}/ext/{update_secret}/extension.crx\" version=\"{ver}\"/>\n\
         \x20 </app>\n\
         </gupdate>\n",
        ver = extension_pack::EXT_VERSION_NUMERIC
    )
}

/// 期望的 CRX 字节（同一密钥 + 同一版本 + 同一内嵌资源 → 字节级可复现）。
///
/// 结果进程内缓存：状态页每 5 秒轮询一次，重复打包+RSA 签名纯属浪费 CPU。
/// 密钥是机器一次性生成的，版本/资源编译期固定，缓存不会失效；
/// 仅当密钥文件缺失重建（理论上同进程内不会发生）时无需处理。
fn expected_crx(app: &tauri::AppHandle) -> Result<(String, Vec<u8>, Vec<u8>), String> {
    use std::sync::Mutex;
    static CACHE: Mutex<Option<(String, Vec<u8>, Vec<u8>)>> = Mutex::new(None);
    if let Ok(mut g) = CACHE.lock() {
        if let Some(cached) = g.as_ref() {
            return Ok(cached.clone());
        }
        let private_blob = load_or_create_key(app)?;
        let spki = extension_pack::spki_from_private_blob(&private_blob)
            .map_err(|e| format!("解析扩展公钥失败：{e}"))?;
        let ext_id = extension_pack::extension_id(&spki);
        let token = crate::bridge_server::extension_bridge_token(app)?;
        let zip = extension_pack::build_chromium_zip(&token, crate::bridge_server::current_port());
        let crx = extension_pack::build_crx(&zip, &spki, &private_blob, &ext_id)?;
        let out = (ext_id, crx, private_blob);
        *g = Some(out.clone());
        Ok(out)
    } else {
        Err("扩展缓存锁异常".into())
    }
}

#[tauri::command]
pub async fn extension_status(app: tauri::AppHandle) -> ExtensionStatus {
    // 状态查询会读密钥、算扩展 ID、逐字节比对 CRX、查注册表 —— 全部放进阻塞线程池，
    // 避免设置页 5 秒轮询时主线程卡顿（「扩展操作导致未响应」的另一来源）。
    tauri::async_runtime::spawn_blocking(move || extension_status_blocking(&app))
        .await
        .unwrap_or_else(|_| ExtensionStatus::unknown())
}

fn extension_status_blocking(app: &tauri::AppHandle) -> ExtensionStatus {
    let data = work_dir(app).unwrap_or_default();
    let dir = extension_pack::extension_dir(&data);
    let extracted = dir.join("manifest.json").is_file();
    let ext_id = current_ext_id(app).unwrap_or_default();
    let policy_installed = !ext_id.is_empty() && policy::has_id(&ext_id);
    let external_registered = !ext_id.is_empty() && policy::external_registered(&ext_id);
    let crx_file = data.join("extension").join("extension.crx");
    let crx_ok = !ext_id.is_empty()
        && expected_crx(app)
            .map(|(_, want, _)| std::fs::read(&crx_file).ok().as_deref() == Some(want.as_slice()))
            .unwrap_or(false);
    let installed = extracted && crx_ok && external_registered;
    ExtensionStatus {
        bridge_running: crate::bridge_server::is_running(),
        port: crate::bridge_server::current_port(),
        last_ping_ms: crate::bridge_server::last_extension_ping_ms(),
        ping_age_sec: heartbeat_age_sec(),
        extracted,
        installed,
        takeover: takeover_enabled(app),
        policy_installed,
        external_registered,
        ext_id,
        version: extension_pack::EXT_VERSION.to_string(),
        ping_version: crate::bridge_server::last_extension_ping_version().unwrap_or_default(),
        legacy_ext: crate::bridge_server::legacy_extension_seen(),
        browser: installed_browsers()
            .first()
            .map(|(n, _)| n.clone())
            .unwrap_or_default(),
        dir: dir.to_string_lossy().to_string(),
    }
}

/// 安装 / 修复：释放文件 → 密钥 → CRX（同版本完整则跳过）→ 更新清单 → 注册表 → 策略。
#[tauri::command]
pub async fn extension_install(app: tauri::AppHandle) -> Result<ExtensionInstallResult, String> {
    let app2 = app.clone();
    tauri::async_runtime::spawn_blocking(move || install_blocking(&app2))
        .await
        .map_err(|e| format!("扩展安装线程失败：{e}"))?
}

fn install_blocking(app: &tauri::AppHandle) -> Result<ExtensionInstallResult, String> {
    let _install_guard = INSTALL_LOCK
        .lock()
        .map_err(|_| "扩展安装锁异常".to_string())?;
    let data = work_dir(app)?;
    let ext_dir = extension_pack::extension_dir(&data);
    let token = crate::bridge_server::extension_bridge_token(app)?;
    let port = crate::bridge_server::current_port();
    retry_io(|| extension_pack::extract_files(&ext_dir, &token, port))
        .map_err(|e| format!("释放扩展文件失败：{e}"))?;

    let (ext_id, crx, _private_blob) = expected_crx(app)?;
    let ext_out = data.join("extension");
    std::fs::create_dir_all(&ext_out).map_err(|e| format!("创建扩展目录失败：{e}"))?;
    let crx_file = ext_out.join("extension.crx");

    // 同版本完整性：字节级比对；完整就跳过，不完整/缺失则整体覆盖。
    let reused = std::fs::read(&crx_file)
        .ok()
        .map(|have| have == crx)
        .unwrap_or(false);
    let mut crx_written = false;
    if !reused {
        write_atomic(&crx_file, &crx).map_err(|e| format!("写入 CRX 失败：{e}"))?;
        crx_written = true;
    }

    let update_secret = crate::bridge_server::extension_bridge_token(app)?;
    let xml = update_xml_text(&ext_id, port, &update_secret);
    let xml_file = ext_out.join("update.xml");
    if std::fs::read_to_string(&xml_file).ok().as_deref() != Some(xml.as_str()) {
        write_atomic(&xml_file, xml.as_bytes()).map_err(|e| format!("写入更新清单失败：{e}"))?;
    }

    let mut warnings = Vec::new();
    let registry_ok = policy::register_external(
        &ext_id,
        &crx_file,
        extension_pack::EXT_VERSION_NUMERIC,
    ) && policy::external_ok(
        &ext_id,
        &crx_file,
        extension_pack::EXT_VERSION_NUMERIC,
    );
    if !registry_ok {
        warnings.push("未能写入浏览器外部扩展注册表（可能被安全软件拦截）".to_string());
    }
    let update_url = format!("http://127.0.0.1:{port}/ext/{update_secret}/update.xml");
    let policy_ok = match policy::install(&ext_id, &update_url) {
        Ok(_) => policy::has_id(&ext_id),
        Err(e) => {
            warnings.push(format!("策略写入未完成：{e}"));
            false
        }
    };
    if !policy_ok {
        warnings.push("策略未生效（个人电脑上浏览器会忽略非商店扩展的强制安装，属正常）".to_string());
    }

    let browser = installed_browsers()
        .first()
        .map(|(n, _)| n.clone())
        .unwrap_or_default();
    let ok = registry_ok && ext_dir.join("manifest.json").is_file() && crx_file.is_file();
    // v1.2.0：自动安装检测。安装后本地核验不通过就整体回滚，不留半装状态。
    if !ok {
        let update_secret = crate::bridge_server::extension_bridge_token(app).ok();
        let _ = policy::uninstall(&ext_id, update_secret.as_deref());
        policy::unregister_external(&ext_id);
        let _ = std::fs::remove_dir_all(&ext_dir);
        let _ = std::fs::remove_file(&crx_file);
        let _ = std::fs::remove_file(&xml_file);
    }
    let message = if ok {
        let base = if reused {
            "同版本扩展已完整，未重写；注册表已核验。".to_string()
        } else if crx_written {
            "扩展已安装/修复：CRX 已重写并通过完整性校验。".to_string()
        } else {
            "扩展已安装；注册表已核验。".to_string()
        };
        format!("{base} 重启浏览器后生效；若扩展页显示未启用，点一次开关即可。")
    } else {
        "自动检测未通过，已删除本次安装的扩展文件；请重试或手动安装。".to_string()
    };

    log::info!(
        "[ext] install id={ext_id} version={} port={port} reused={reused} crx_written={crx_written} registry={registry_ok} policy={policy_ok}",
        extension_pack::EXT_VERSION
    );

    Ok(ExtensionInstallResult {
        ok,
        ext_id,
        version: extension_pack::EXT_VERSION.to_string(),
        browser,
        reused,
        crx_written,
        registry_ok,
        policy_ok,
        warnings,
        dir: ext_dir.to_string_lossy().to_string(),
        message,
    })
}

/// 启动时自动升级「本程序此前装过」的旧版自托管扩展。
///
/// 背景：用户机器上可能残留 1.2.2 的外部扩展注册表（点击工具栏无反应）。
/// 新版程序若等用户手动点「修复」，旧图标会一直留着。这里只处理
/// **本程序自己写过外部注册表、且 CRX 还在** 的情况：版本不是 EXT_VERSION
/// 就静默重签/重写一次；从未装过扩展的用户不会被强制安装。
pub fn auto_repair_if_stale(app: &tauri::AppHandle) -> Result<bool, String> {
    let crx = crx_path(app)?;
    if !crx.exists() {
        return Ok(false);
    }
    let (ext_id, _, _) = expected_crx(app)?;
    #[cfg(windows)]
    {
        if !policy::external_registered(&ext_id) {
            return Ok(false);
        }
        if policy::external_ok(
            &ext_id,
            &crx,
            extension_pack::EXT_VERSION_NUMERIC,
        ) {
            return Ok(false);
        }
        log::info!(
            "[ext] 检测到旧版扩展注册（{}），自动升级到 {}",
            ext_id,
            extension_pack::EXT_VERSION
        );
        let res = install_blocking(app)?;
        Ok(res.ok)
    }
    #[cfg(not(windows))]
    {
        let _ = ext_id;
        Ok(false)
    }
}

/// 安装后核验：文件、密钥、CRX、更新清单、注册表、策略、桥接、心跳逐项给结论。
#[tauri::command]
pub async fn extension_verify(app: tauri::AppHandle) -> Result<ExtensionVerifyReport, String> {
    let app2 = app.clone();
    tauri::async_runtime::spawn_blocking(move || verify_blocking(&app2))
        .await
        .map_err(|e| format!("扩展核验线程失败：{e}"))?
}

fn verify_blocking(app: &tauri::AppHandle) -> Result<ExtensionVerifyReport, String> {
    let data = work_dir(app)?;
    let ext_dir = extension_pack::extension_dir(&data);
    let crx_file = data.join("extension").join("extension.crx");
    let xml_file = data.join("extension").join("update.xml");
    let mut checks = Vec::new();

    let token = crate::bridge_server::extension_bridge_token(app)?;
    let port = crate::bridge_server::current_port();
    let files_ok = extension_pack::chromium_files_ok(&ext_dir, &token, port);
    checks.push(ExtensionCheck {
        name: "扩展文件".into(),
        ok: files_ok,
        detail: if files_ok {
            "全部与内嵌资源一致".into()
        } else {
            "有文件缺失或被改动".into()
        },
    });

    let key_ok = key_path(app).map(|p| p.is_file()).unwrap_or(false);
    let ext_id = current_ext_id(app).unwrap_or_default();
    checks.push(ExtensionCheck {
        name: "本机密钥".into(),
        ok: key_ok && !ext_id.is_empty(),
        detail: if key_ok && !ext_id.is_empty() {
            format!("ID {ext_id}")
        } else {
            "密钥缺失或不可读".into()
        },
    });

    let expected = expected_crx(app);
    let crx_ok = match (&expected, std::fs::read(&crx_file)) {
        (Ok((_, want, _)), Ok(have)) => have == *want,
        _ => false,
    };
    checks.push(ExtensionCheck {
        name: "CRX 签名/完整性".into(),
        ok: crx_ok,
        detail: if crx_ok {
            "与当前密钥、版本、内嵌资源完全一致".into()
        } else {
            "CRX 缺失、版本不符或内容不完整".into()
        },
    });

    let xml_ok = ext_id.is_empty()
        || std::fs::read_to_string(&xml_file)
            .map(|text| text.contains(&ext_id) && text.contains(extension_pack::EXT_VERSION_NUMERIC))
            .unwrap_or(false);
    checks.push(ExtensionCheck {
        name: "更新清单".into(),
        ok: xml_ok,
        detail: if xml_ok {
            format!("版本 {}", extension_pack::EXT_VERSION)
        } else {
            "update.xml 缺失或版本不符".into()
        },
    });

    let registry_ok = !ext_id.is_empty()
        && policy::external_ok(
            &ext_id,
            &crx_file,
            extension_pack::EXT_VERSION_NUMERIC,
        );
    checks.push(ExtensionCheck {
        name: "外部扩展注册表".into(),
        ok: registry_ok,
        detail: if registry_ok {
            "path/version 已回读确认".into()
        } else {
            "注册表项缺失或指向错误".into()
        },
    });

    let policy_ok = !ext_id.is_empty() && policy::has_id(&ext_id);
    checks.push(ExtensionCheck {
        name: "浏览器策略".into(),
        ok: policy_ok,
        detail: if policy_ok {
            "已写入".into()
        } else {
            "未生效（个人电脑常见，不影响外部注册表安装）".into()
        },
    });

    let bridge_ok = crate::bridge_server::is_running();
    checks.push(ExtensionCheck {
        name: "本机桥接".into(),
        ok: bridge_ok,
        detail: if bridge_ok {
            format!("127.0.0.1:{}", crate::bridge_server::current_port())
        } else {
            "桥接未运行".into()
        },
    });

    let age = heartbeat_age_sec();
    checks.push(ExtensionCheck {
        name: "扩展连接".into(),
        ok: age >= 0 && age < 120,
        detail: if age < 0 {
            "尚未收到扩展心跳（需浏览器启用扩展）".into()
        } else {
            format!("{age}s 前收到心跳")
        },
    });

    let ok = files_ok && key_ok && crx_ok && xml_ok && registry_ok;
    Ok(ExtensionVerifyReport {
        ok,
        ext_id,
        version: extension_pack::EXT_VERSION.to_string(),
        browser: installed_browsers()
            .first()
            .map(|(n, _)| n.clone())
            .unwrap_or_default(),
        heartbeat_age_sec: age,
        checks,
    })
}

// ---------------------------------------------------------------------------
// 手动安装（解压到用户可见目录 + 复制文件夹路径）
// ---------------------------------------------------------------------------

#[derive(serde::Serialize)]
pub struct ManualInstallResult {
    pub ok: bool,
    pub dir: String,
    pub browser: String,
    pub message: String,
}

/// 手动安装目录：程序目录\手动安装扩展\Lunath-Extension_<版本>
///
/// 用户明确要求「深层目录，确保用户可见」——文档/桌面这类库根不算深层。
/// 这里取程序 exe 所在目录再往下两层：
///   安装版 = C:\Users\<用户>\AppData\Local\Programs\Lunath Download Tool\手动安装扩展\…
///   绿色版 = <exe 所在目录>\手动安装扩展\…
/// 目录本身就是扩展根（manifest.json 在其下）；解压后前端把文件夹路径复制给用户，由用户粘贴到扩展页。
pub fn manual_install_dir(_app: &tauri::AppHandle) -> Result<std::path::PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("拿不到程序目录：{e}"))?;
    let exe_dir = exe
        .parent()
        .ok_or_else(|| "拿不到程序目录".to_string())?
        .to_path_buf();
    Ok(exe_dir
        .join("手动安装扩展")
        .join(format!("Lunath-Extension_{}", extension_pack::EXT_VERSION)))
}

/// 释放一份“手动安装”扩展：解压到程序目录的深层文件夹，校验 manifest，返回文件夹路径。
/// 不生成压缩包，也就不存在需要删除的 zip。
#[tauri::command]
pub async fn extension_prepare_manual(app: tauri::AppHandle) -> Result<ManualInstallResult, String> {
    tauri::async_runtime::spawn_blocking(move || -> Result<ManualInstallResult, String> {
        let dir = manual_install_dir(&app)?;
        let token = crate::bridge_server::extension_bridge_token(&app)?;
        let port = crate::bridge_server::current_port();
        retry_io(|| extension_pack::extract_files(&dir, &token, port))
            .map_err(|e| format!("释放扩展文件失败：{e}"))?;
        if !dir.join("manifest.json").is_file() {
            return Err(format!("扩展目录不完整：{}", dir.display()));
        }
        let browser = installed_browsers()
            .first()
            .map(|(n, _)| n.clone())
            .unwrap_or_default();
        log::info!("[ext] manual package ready: {}", dir.display());
        Ok(ManualInstallResult {
            ok: true,
            dir: dir.to_string_lossy().to_string(),
            browser,
            message: "扩展已解压到程序目录的深层文件夹，路径已复制。请在扩展页点「加载解压缩的扩展」，选择这个文件夹。"
                .to_string(),
        })
    })
    .await
    .map_err(|e| format!("准备手动安装目录失败：{e}"))?
}

/// Firefox 手动加载目录。Firefox 的临时扩展不读取 Chromium 外部扩展注册表，
/// 因此这里释放 Firefox 清单与本机令牌，用户在 about:debugging 中载入 manifest.json。
#[tauri::command]
pub async fn extension_prepare_firefox(
    app: tauri::AppHandle,
) -> Result<ManualInstallResult, String> {
    tauri::async_runtime::spawn_blocking(move || -> Result<ManualInstallResult, String> {
        let exe = std::env::current_exe().map_err(|e| format!("拿不到程序目录：{e}"))?;
        let exe_dir = exe.parent().ok_or_else(|| "拿不到程序目录".to_string())?;
        let dir = exe_dir
            .join("手动安装扩展")
            .join(format!("Lunath-Extension_{}_Firefox", extension_pack::EXT_VERSION));
        let token = crate::bridge_server::extension_bridge_token(&app)?;
        let port = crate::bridge_server::current_port();
        retry_io(|| extension_pack::extract_firefox_files(&dir, &token, port))
            .map_err(|e| format!("释放 Firefox 扩展文件失败：{e}"))?;
        if !dir.join("manifest.json").is_file() {
            return Err(format!("Firefox 扩展目录不完整：{}", dir.display()));
        }
        Ok(ManualInstallResult {
            ok: true,
            dir: dir.to_string_lossy().to_string(),
            browser: "Firefox".into(),
            message: "Firefox 扩展已准备到深层目录（含本机连接令牌）。打开 about:debugging#/runtime/this-firefox，临时载入 manifest.json。".into(),
        })
    })
    .await
    .map_err(|e| format!("准备 Firefox 扩展失败：{e}"))?
}

pub fn policy_ready(app: &tauri::AppHandle) -> bool {
    let Some(id) = current_ext_id(app) else {
        return false;
    };
    let data = match work_dir(app) {
        Ok(d) => d,
        Err(_) => return false,
    };
    let crx = data.join("extension").join("extension.crx");
    let ext_dir = extension_pack::extension_dir(&data);
    let Ok(token) = crate::bridge_server::extension_bridge_token(app) else {
        return false;
    };
    let files_ok = extension_pack::chromium_files_ok(
        &ext_dir,
        &token,
        crate::bridge_server::current_port(),
    );
    files_ok && policy::external_ok(&id, &crx, extension_pack::EXT_VERSION_NUMERIC)
}

#[cfg(test)]
mod key_file_tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn protected_key_file_roundtrips_and_legacy_plaintext_stays_readable() {
        let blob: Vec<u8> = (0u8..=255).collect();
        let encoded = encode_key_file(&blob).unwrap();
        assert!(is_protected_key_file(&encoded));
        assert_ne!(encoded, blob, "the private blob must not be stored in plaintext");
        assert!(std::str::from_utf8(&encoded)
            .unwrap()
            .trim_start()
            .starts_with(KEY_FILE_PREFIX));
        assert_eq!(decode_key_file(&encoded).unwrap(), blob);

        // 旧版直接保存的明文 RSAPRIVATEBLOB 仍按原样读取，由调用方迁移。
        assert!(!is_protected_key_file(&blob));
        assert_eq!(decode_key_file(&blob).unwrap(), blob);
    }
}
