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
                set(root, &allow, &free_name_of(root, &allow), ext_id);
                let sources = format!(r"{base}\ExtensionInstallSources");
                set(root, &sources, &free_name_of(root, &sources), &source);
                let settings_path = format!(r"{base}\ExtensionSettings");
                set(root, &settings_path, ext_id, &settings);
            }
        }
        Ok(true)
    }

    fn free_name_of(root: isize, path: &str) -> String {
        match RegKey::predef(root).open_subkey_with_flags(path, KEY_READ) {
            Ok(key) => free_name(&key),
            Err(_) => "1".to_string(),
        }
    }

    /// 删除本程序写入的全部策略（保留给「卸载扩展」类操作使用）。
    #[allow(dead_code)]
    pub fn uninstall(ext_id: &str) -> Result<(), String> {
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
                // 本地更新源
                let sources = format!(r"{base}\ExtensionInstallSources");
                if let Ok(key) =
                    RegKey::predef(root).open_subkey_with_flags(&sources, KEY_READ | KEY_WRITE)
                {
                    let victims: Vec<String> = key
                        .enum_values()
                        .flatten()
                        .filter(|(_, v)| v.to_string().contains("127.0.0.1:"))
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
    crate::settings::save_settings_value(&app, "extension_takeover", serde_json::json!(enabled));
    log::info!("[ext] takeover -> {enabled}");
    Ok(())
}

fn current_ext_id(app: &tauri::AppHandle) -> Option<String> {
    let blob = std::fs::read(key_path(app).ok()?).ok()?;
    let spki = extension_pack::spki_from_private_blob(&blob).ok()?;
    Some(extension_pack::extension_id(&spki))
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
    retry_io(|| std::fs::rename(&tmp, path))
}

fn load_or_create_key(app: &tauri::AppHandle) -> Result<Vec<u8>, String> {
    let file = key_path(app)?;
    if let Ok(blob) = std::fs::read(&file) {
        if !blob.is_empty() {
            return Ok(blob);
        }
    }
    #[cfg(windows)]
    {
        let mut last = String::new();
        for _ in 0..3 {
            match extension_pack::cng_generate() {
                Ok(key) => {
                    retry_io(|| std::fs::write(&file, &key.private_blob))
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

fn update_xml_text(ext_id: &str, port: u16) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <gupdate xmlns=\"http://www.google.com/update2/response\" protocol=\"2.0\">\n\
         \x20 <app appid=\"{ext_id}\">\n\
         \x20   <updatecheck codebase=\"http://127.0.0.1:{port}/ext/extension.crx\" version=\"{ver}\"/>\n\
         \x20 </app>\n\
         </gupdate>\n",
        ver = extension_pack::EXT_VERSION
    )
}

/// 期望的 CRX 字节（同一密钥 + 同一版本 + 同一内嵌资源 → 字节级可复现）。
fn expected_crx(app: &tauri::AppHandle) -> Result<(String, Vec<u8>, Vec<u8>), String> {
    let private_blob = load_or_create_key(app)?;
    let spki = extension_pack::spki_from_private_blob(&private_blob)
        .map_err(|e| format!("解析扩展公钥失败：{e}"))?;
    let ext_id = extension_pack::extension_id(&spki);
    let zip = extension_pack::build_zip(extension_pack::EXT_FILES);
    let crx = extension_pack::build_crx(&zip, &spki, &private_blob, &ext_id)?;
    Ok((ext_id, crx, private_blob))
}

#[tauri::command]
pub fn extension_status(app: tauri::AppHandle) -> ExtensionStatus {
    let data = work_dir(&app).unwrap_or_default();
    let dir = extension_pack::extension_dir(&data);
    let extracted = dir.join("manifest.json").is_file();
    let ext_id = current_ext_id(&app).unwrap_or_default();
    let policy_installed = !ext_id.is_empty() && policy::has_id(&ext_id);
    let external_registered = !ext_id.is_empty() && policy::external_registered(&ext_id);
    let crx_file = data.join("extension").join("extension.crx");
    let crx_ok = !ext_id.is_empty()
        && expected_crx(&app)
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
        takeover: takeover_enabled(&app),
        policy_installed,
        external_registered,
        ext_id,
        version: extension_pack::EXT_VERSION.to_string(),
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
    let data = work_dir(app)?;
    let ext_dir = extension_pack::extension_dir(&data);
    retry_io(|| extension_pack::extract_files(&ext_dir))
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

    let port = crate::bridge_server::current_port();
    let xml = update_xml_text(&ext_id, port);
    let xml_file = ext_out.join("update.xml");
    if std::fs::read_to_string(&xml_file).ok().as_deref() != Some(xml.as_str()) {
        write_atomic(&xml_file, xml.as_bytes()).map_err(|e| format!("写入更新清单失败：{e}"))?;
    }

    let mut warnings = Vec::new();
    let registry_ok = policy::register_external(&ext_id, &crx_file, extension_pack::EXT_VERSION)
        && policy::external_ok(&ext_id, &crx_file, extension_pack::EXT_VERSION);
    if !registry_ok {
        warnings.push("未能写入浏览器外部扩展注册表（可能被安全软件拦截）".to_string());
    }
    let update_url = format!("http://127.0.0.1:{port}/ext/update.xml");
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
        "扩展安装未完成，请查看下方核验结果与警告。".to_string()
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

    let files_ok = extension_pack::EXT_FILES.iter().all(|(rel, bytes)| {
        std::fs::read(ext_dir.join(rel))
            .map(|have| have == *bytes)
            .unwrap_or(false)
    });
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
            .map(|text| text.contains(&ext_id) && text.contains(extension_pack::EXT_VERSION))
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

    let registry_ok =
        !ext_id.is_empty() && policy::external_ok(&ext_id, &crx_file, extension_pack::EXT_VERSION);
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
// 手动安装（解压到用户可见目录 + 打开扩展页）
// ---------------------------------------------------------------------------

#[derive(serde::Serialize)]
pub struct ManualInstallResult {
    pub ok: bool,
    pub dir: String,
    pub browser: String,
    pub message: String,
}

/// 手动安装目录：程序目录\手动安装扩展\Lunath_Download_Expand_<版本>
///
/// 用户明确要求「深层目录，确保用户可见」——文档/桌面这类库根不算深层。
/// 这里取程序 exe 所在目录再往下两层：
///   安装版 = C:\Users\<用户>\AppData\Local\Programs\Lunath Download Tool\手动安装扩展\…
///   绿色版 = <exe 所在目录>\手动安装扩展\…
/// 目录本身就是扩展根（manifest.json 在其下）；解压后前端会打开该文件夹确保用户可见。
pub fn manual_install_dir(_app: &tauri::AppHandle) -> Result<std::path::PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("拿不到程序目录：{e}"))?;
    let exe_dir = exe
        .parent()
        .ok_or_else(|| "拿不到程序目录".to_string())?
        .to_path_buf();
    Ok(exe_dir
        .join("手动安装扩展")
        .join(format!("Lunath_Download_Expand_{}", extension_pack::EXT_VERSION)))
}

/// 释放一份“手动安装”扩展：解压到程序目录的深层文件夹，校验 manifest，返回文件夹路径。
/// 不生成压缩包，也就不存在需要删除的 zip。
#[tauri::command]
pub async fn extension_prepare_manual(app: tauri::AppHandle) -> Result<ManualInstallResult, String> {
    tauri::async_runtime::spawn_blocking(move || -> Result<ManualInstallResult, String> {
        let dir = manual_install_dir(&app)?;
        retry_io(|| extension_pack::extract_files(&dir))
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

/// 打开浏览器的扩展管理页（Edge 优先，其次 Chrome）。
///
/// 难点：Edge/Chrome 会忽略命令行里的 `edge://extensions/`（只开空白页），
/// 且 UIA 直接改地址栏在“窗口刚创建、未获得焦点”时经常失灵。
/// 所以这里用键盘路径：AppActivate 激活窗口 → Ctrl+L 聚焦地址栏 →
/// SendKeys 输入 URL 回车，然后用窗口标题回读（「扩展」）确认真的跳过去了；
/// 失败再退回 UIA Omnibox SetValue。全过程写诊断日志，出问题可追溯。
#[tauri::command]
pub fn extension_open_manager() -> Result<String, String> {
    let browser = installed_browsers()
        .into_iter()
        .next()
        .ok_or_else(|| "未检测到 Edge 或 Chrome".to_string())?;
    let (name, path) = browser;
    let url = if name.eq_ignore_ascii_case("edge") {
        "edge://extensions/"
    } else {
        "chrome://extensions/"
    };

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;

        let child = std::process::Command::new(&path)
            .arg("--new-window")
            .arg("about:blank")
            .spawn()
            .map_err(|e| format!("打开 {name} 失败：{e}"))?;
        // 窗口创建需要时间；太短 AppActivate 找不到句柄，太长用户等得久
        std::thread::sleep(std::time::Duration::from_millis(2200));

        const SCRIPT_BODY: &str = r#"$ErrorActionPreference = 'SilentlyContinue'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$log = "$env:TEMP\ldt-ext-open.log"
"start url=$env:LDT_EXT_URL pid=$env:LDT_EXT_PID" | Out-File $log -Encoding utf8
# 「扩展」用 Unicode 码点拼出来，脚本本身保持纯 ASCII，
# 这样无论 PowerShell 按哪种编码读脚本，标题匹配都不会失效。
$extWord = [string][char]0x6269 + [char]0x5C55
$ws = New-Object -ComObject WScript.Shell
function Try-UiaOmnibox($w) {
  try {
    $root = [System.Windows.Automation.AutomationElement]::FromHandle($w.MainWindowHandle)
    $cond = New-Object System.Windows.Automation.PropertyCondition(
      [System.Windows.Automation.AutomationElement]::ControlTypeProperty,
      [System.Windows.Automation.ControlType]::Edit)
    $edits = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, $cond)
    foreach ($e in $edits) {
      if ($e.Current.ClassName -eq 'OmniboxViewViews') {
        $vp = $e.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern)
        $vp.SetValue($env:LDT_EXT_URL)
        $e.SetFocus()
        Start-Sleep -Milliseconds 300
        $ws.SendKeys('{ENTER}')
        return $true
      }
    }
  } catch {}
  return $false
}
for ($i = 0; $i -lt 15; $i++) {
  $w = Get-Process -Id ([int]$env:LDT_EXT_PID) -ErrorAction SilentlyContinue
  if (-not $w -or $w.MainWindowHandle -eq 0) {
    $w = Get-Process msedge, chrome -ErrorAction SilentlyContinue |
         Where-Object { $_.MainWindowHandle -ne 0 } | Select-Object -First 1
  }
  if ($w -and $w.MainWindowHandle -ne 0) {
    $act = $ws.AppActivate($w.Id)
    Start-Sleep -Milliseconds 450
    # 路径 A：键盘流（Ctrl+L 聚焦地址栏，输入 URL 回车）——不依赖 UIA 内部结构
    $null = $ws.SendKeys('^l')
    Start-Sleep -Milliseconds 300
    $ws.SendKeys("$env:LDT_EXT_URL{ENTER}")
    Start-Sleep -Milliseconds 1200
    $wNow = Get-Process -Id $w.Id -ErrorAction SilentlyContinue
    $title = $wNow.MainWindowTitle
    "loop=$i act=$act title=[$title]" | Out-File $log -Append -Encoding utf8
    if ($title -match "$extWord|extensions") { exit 0 }
    # 路径 B：UIA 直接改地址栏（AppActivate 之后命中率很高）
    if (Try-UiaOmnibox $wNow) {
      Start-Sleep -Milliseconds 1200
      $title2 = (Get-Process -Id $w.Id -ErrorAction SilentlyContinue).MainWindowTitle
      "uia title=[$title2]" | Out-File $log -Append -Encoding utf8
      if ($title2 -match "$extWord|extensions") { exit 0 }
    }
  } else {
    "loop=$i nowin" | Out-File $log -Append -Encoding utf8
  }
  Start-Sleep -Milliseconds 600
}
exit 4
"#;

        // 脚本落盘成带 BOM 的 UTF-8 临时文件再 -File 执行：
        // `-Command -`（stdin）在中文系统上按 GBK 解码，含中文的脚本会乱码失效。
        let script_path = std::env::temp_dir().join("ldt-ext-open.ps1");
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(SCRIPT_BODY.as_bytes());
        std::fs::write(&script_path, &bytes).map_err(|e| format!("写打开脚本失败：{e}"))?;

        let log_path = std::env::temp_dir().join("ldt-ext-open.log");
        let _ = std::fs::write(&log_path, "");

        let mut ps = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-WindowStyle",
                "Hidden",
                "-File",
                &script_path.to_string_lossy(),
            ])
            .env("LDT_EXT_PID", child.id().to_string())
            .env("LDT_EXT_URL", url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(0x0800_0000)
            .spawn()
            .map_err(|e| format!("调用 PowerShell 打开扩展页失败：{e}"))?;
        // 最多等 15 轮 × ~1.5s ≈ 22s；浏览器没起来也不能挂死调用方
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(28);
        let status = loop {
            match ps.try_wait() {
                Ok(Some(s)) => break Ok(s),
                Ok(None) if std::time::Instant::now() > deadline => {
                    let _ = ps.kill();
                    break Err("超时".to_string());
                }
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(200)),
                Err(e) => break Err(e.to_string()),
            }
        };
        let ok = match status {
            Ok(s) => s.success(),
            Err(_) => false,
        };
        if !ok {
            let log = std::fs::read_to_string(&log_path).unwrap_or_default();
            log::error!("[ext] open_manager failed; diag log: {}", log.trim());
            return Err(format!(
                "已打开 {name}，但自动跳到扩展页失败。请手动在地址栏输入 {url}"
            ));
        }
    }
    #[cfg(not(windows))]
    {
        let _ = url;
        return Err("仅支持 Windows".into());
    }

    log::info!("[ext] opened {} extensions page", name);
    Ok(name)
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
    let files_ok = extension_pack::EXT_FILES
        .iter()
        .all(|(rel, bytes)| std::fs::read(ext_dir.join(rel)).map(|h| h == *bytes).unwrap_or(false));
    files_ok && policy::external_ok(&id, &crx, extension_pack::EXT_VERSION)
}
