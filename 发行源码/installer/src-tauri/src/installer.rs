//! 安装器后端：安装 / 卸载 / 快捷方式 / 注册表。
//!
//! 安装流程：
//! 1. 把主程序 exe 复制到目标目录（默认 %LOCALAPPDATA%\Programs\Lunath Download Tool）
//! 2. 写卸载器 exe（自复制模式）
//! 3. 建开始菜单与桌面快捷方式
//! 4. 写卸载注册表项
//! 5. 关联 .crx 扩展包（可选，交给用户勾选）

use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};

#[cfg(target_os = "windows")]
use winreg::enums::HKEY_CURRENT_USER;
#[cfg(target_os = "windows")]
use winreg::RegKey;

const APP_NAME: &str = "Lunath Download Tool";
/// 隐藏 cmd 窗口的创建标志
#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Lunath Download Tool";
/// 主程序 exe 的文件名（打包脚本会把 payload 解压成这个名字）
pub const PAYLOAD_NAME: &str = "Lunath Download Tool.exe";
/// 卸载器 exe 的文件名
pub const UNINSTALLER_NAME: &str = "卸载 Lunath Download Tool.exe";

/// 自解压载荷：构建脚本 pack-payload.ps1 生成的 payload.zip，编译期内嵌进安装器 exe。
/// 参考 Lunath Box v13 安装器：安装器本身即完整交付物，不再依赖同目录 payload。
const PAYLOAD_ZIP: &[u8] = include_bytes!("../payload.zip");

/// ⑬ 自解压安装程序内嵌 payload.sha256：pack-installer-payload.ps1 生成，
/// 内容为 payload.zip 的 SHA-256（sha256sum 单行格式），与载荷一起编译进安装器。
/// 安装时先据此校验载荷完整性，再解压安装。
const PAYLOAD_SHA256: &str = include_str!("../payload.sha256");

/// 载荷内主程序文件名（ZIP 根目录下）。
const PAYLOAD_APP_EXE: &str = "Lunath Download Tool.exe";

/// 默认安装目录：%LOCALAPPDATA%\Programs\Lunath Download Tool
/// 用 LOCALAPPDATA 而不是 Program Files —— 后者需要管理员权限，
/// 而这个工具本身不需要提权，装到用户目录免 UAC。
pub fn default_install_dir() -> PathBuf {
    dirs::data_local_dir()
        .map(|d| d.join("Programs").join(APP_NAME))
        .unwrap_or_else(|| PathBuf::from(APP_NAME))
}

#[derive(Serialize)]
pub struct InstallResult {
    pub success: bool,
    pub install_dir: String,
    pub message: String,
}

/// 安装器自身所在目录（payload 与卸载器都在这里）
fn resource_dir() -> Option<PathBuf> {
    std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf()))
}

/// SHA-256 十六进制（小写）。
fn hex_sha256(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// ⑬ 校验载荷完整性：把内嵌 payload.sha256（sha256sum 单行格式
/// `<64 位小写十六进制>  payload.zip`）与载荷实际 SHA-256 逐字节比对。
/// 清单缺失 / 格式不对 / 文件名不符 / 哈希不匹配一律拒绝。
fn verify_payload_integrity(payload: &[u8], manifest: &str) -> Result<(), String> {
    let line = manifest
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))
        .ok_or_else(|| "payload.sha256 为空".to_string())?;
    let mut parts = line.split_whitespace();
    let expected = parts.next().unwrap_or_default();
    let name = parts.next().unwrap_or_default();
    if expected.len() != 64 || !expected.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("payload.sha256 里没有合法的 SHA-256：{line}"));
    }
    if !name.eq_ignore_ascii_case("payload.zip") {
        return Err(format!("payload.sha256 指向的文件不是 payload.zip：{name}"));
    }
    let actual = hex_sha256(payload);
    if !actual.eq_ignore_ascii_case(expected) {
        return Err(format!("载荷 SHA-256 不匹配（清单 {expected}，实际 {actual}）"));
    }
    Ok(())
}

/// 把资源目录里的主程序复制到安装目录
#[tauri::command]
pub fn do_install(install_dir: String) -> InstallResult {
    let dir = PathBuf::from(install_dir.trim());
    if dir.as_os_str().is_empty() {
        return InstallResult {
            success: false,
            install_dir: default_install_dir().to_string_lossy().into_owned(),
            message: "安装目录不能为空".into(),
        };
    }

    // ⑬ 自解压安装程序内嵌 payload.sha256，安装时校验载荷完整性：
    // 载荷被改动 / 缺损一律中止安装（先校验后解压，不完整的东西根本不落地）。
    if let Err(e) = verify_payload_integrity(PAYLOAD_ZIP, PAYLOAD_SHA256) {
        return InstallResult {
            success: false,
            install_dir: dir.to_string_lossy().into_owned(),
            message: format!("安装包完整性校验未通过，已中止安装：{e}"),
        };
    }

    let Some(res) = resource_dir() else {
        return InstallResult {
            success: false,
            install_dir: dir.to_string_lossy().into_owned(),
            message: "无法定位安装器所在目录".into(),
        };
    };

    let _ = res; // 自解压模式下不再从安装器同目录读取 payload

    if let Err(e) = fs::create_dir_all(&dir) {
        return InstallResult {
            success: false,
            install_dir: dir.to_string_lossy().into_owned(),
            message: format!("创建安装目录失败：{e}"),
        };
    }

    // 自解压：先把内嵌 payload.zip 高效解压到安装目录（含主程序与许可文本）。
    // 参考 Lunath Box 安装器：zip crate 顺序解压 + 大缓冲，释放速度远快于逐文件小 IO。
    if let Err(e) = extract_payload(&dir) {
        return InstallResult {
            success: false,
            install_dir: dir.to_string_lossy().into_owned(),
            message: format!("解压安装包失败：{e}"),
        };
    }
    let target = dir.join(PAYLOAD_APP_EXE);
    if !target.is_file() {
        return InstallResult {
            success: false,
            install_dir: dir.to_string_lossy().into_owned(),
            message: format!("安装包内缺少 {PAYLOAD_APP_EXE}"),
        };
    }

    // 卸载器：安装器自身复制过去，改名后以 --uninstall 参数运行即执行卸载
    let uninstaller = dir.join(UNINSTALLER_NAME);
    if let Ok(cur) = std::env::current_exe() {
        if cur != uninstaller {
            let _ = fs::remove_file(&uninstaller);
            let _ = fs::copy(&cur, &uninstaller);
        }
    }

    // 快捷方式
    let shortcut_err = create_shortcuts(&target, &uninstaller);

    // 注册表（卸载信息）
    let reg_err = write_uninstall_registry(&target, &uninstaller);

    let mut msg = String::from("安装完成");
    if let Some(e) = shortcut_err {
        msg.push_str(&format!("（快捷方式创建失败：{e}）"));
    }
    if let Some(e) = reg_err {
        msg.push_str(&format!("（注册表写入失败：{e}）"));
    }

    InstallResult {
        success: true,
        install_dir: dir.to_string_lossy().into_owned(),
        message: msg,
    }
}

/// 创建开始菜单与桌面快捷方式。
///
/// 用 PowerShell 的 WScript.Shell 生成 .lnk —— 不引 mslnk 之类的额外依赖，
/// 而 Windows 自带这个 COM 组件，兼容性最好。
fn create_shortcuts(target: &Path, uninstaller: &Path) -> Option<String> {
    let start_menu = dirs::data_dir()
        .map(|d| d.join("Microsoft").join("Windows").join("Start Menu").join("Programs"))
        .unwrap_or_else(|| PathBuf::from("."));
    let desktop = dirs::desktop_dir().unwrap_or_else(|| PathBuf::from("."));

    let start_lnk = start_menu.join(format!("{APP_NAME}.lnk"));
    let desktop_lnk = desktop.join(format!("{APP_NAME}.lnk"));

    let script = format!(
        r#"
$ErrorActionPreference = 'Stop'
$sh = New-Object -ComObject WScript.Shell
function New-Lnk($path, $target, $icon) {{
  $s = $sh.CreateShortcut($path)
  $s.TargetPath = $target
  $s.WorkingDirectory = (Split-Path -Parent $target)
  $s.IconLocation = $icon
  $s.Save()
}}
New-Lnk -path '{start_lnk}' -target '{target}' -icon '{target},0'
New-Lnk -path '{desktop_lnk}' -target '{target}' -icon '{target},0'
"#,
        start_lnk = start_lnk.to_string_lossy(),
        desktop_lnk = desktop_lnk.to_string_lossy(),
        target = target.to_string_lossy(),
    );

    // CREATE_NO_WINDOW：生成快捷方式用的 PowerShell 不能弹出蓝色控制台窗口。
    #[cfg(target_os = "windows")]
    use std::os::windows::process::CommandExt;
    let mut ps = std::process::Command::new("powershell");
    ps.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &script]);
    #[cfg(target_os = "windows")]
    ps.creation_flags(CREATE_NO_WINDOW);
    let out = ps.output();
    match out {
        Ok(o) if o.status.success() => None,
        Ok(o) => Some(String::from_utf8_lossy(&o.stderr).trim().to_string()),
        Err(e) => Some(e.to_string()),
    }
}

/// 写卸载注册表项，让「应用和功能」里能看到并能卸载
fn write_uninstall_registry(target: &Path, uninstaller: &Path) -> Option<String> {
    #[cfg(target_os = "windows")]
    {
        let r = RegKey::predef(HKEY_CURRENT_USER);
        match r.create_subkey(UNINSTALL_KEY) {
            Ok((k, _)) => {
                let _ = k.set_value("DisplayName", &APP_NAME);
                let _ = k.set_value("DisplayVersion", &env!("CARGO_PKG_VERSION"));
                let _ = k.set_value("Publisher", &"Lunath");
                let _ = k.set_value("InstallLocation", &target.to_string_lossy().to_string());
                let _ = k.set_value(
                    "UninstallString",
                    &format!("\"{}\" --uninstall", uninstaller.to_string_lossy()),
                );
                let _ = k.set_value(
                    "QuietUninstallString",
                    &format!("\"{}\" --uninstall --quiet", uninstaller.to_string_lossy()),
                );
                let _ = k.set_value("NoModify", &1u32);
                let _ = k.set_value("NoRepair", &1u32);
                None
            }
            Err(e) => Some(e.to_string()),
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (target, uninstaller);
        None
    }
}

/// 卸载：删文件、删快捷方式、删注册表项
#[tauri::command]
pub fn do_uninstall(install_dir: String) -> Result<(), String> {
    let dir = PathBuf::from(install_dir.trim());
    if !dir.exists() {
        return Err("安装目录不存在，可能已经卸载过了".into());
    }

    // 快捷方式
    if let Some(d) = dirs::data_dir() {
        let lnk = d
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
            .join(format!("{APP_NAME}.lnk"));
        let _ = fs::remove_file(lnk);
    }
    if let Some(d) = dirs::desktop_dir() {
        let _ = fs::remove_file(d.join(format!("{APP_NAME}.lnk")));
    }

    // 注册表
    #[cfg(target_os = "windows")]
    {
        let r = RegKey::predef(HKEY_CURRENT_USER);
        let _ = r.delete_subkey(UNINSTALL_KEY);
    }

    // 文件：先删主程序；卸载器自身正在运行，Windows 不允许删正在执行的 exe，
    // 交给前端在进程退出后用辅助进程删（见 spawn_self_delete）。
    let _ = fs::remove_file(dir.join(PAYLOAD_NAME));
    let _ = fs::remove_dir_all(dir.join("logs"));
    spawn_self_delete(&dir.join(UNINSTALLER_NAME));

    Ok(())
}

/// 进程退出后删除卸载器自身。
///
/// Windows 不允许删除正在运行的 exe，所以起一个 cmd 进程等一会儿再删。
/// 之所以要删：卸载器被复制到安装目录，删掉安装目录才能真正卸干净。
fn spawn_self_delete(uninstaller: &Path) {
    let path = uninstaller.to_string_lossy().to_string();
    let dir = uninstaller
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();

    // 用「计划任务」的方式删：schtasks 的一次性任务由 Task Scheduler 拉起，
    // 完全脱离本进程的生命周期。比 spawn 一个 cmd 子进程可靠 ——
    // 后者会随父进程退出而被一起终止，卸载器 exe 就永远删不掉。
    #[cfg(target_os = "windows")]
        use std::os::windows::process::CommandExt;
    {
        let task = format!(
            "LunathDownloadTool_Uninstall_{}",
            std::process::id()
        );
        let cmdline = format!(
            "cmd /c ping -n 4 127.0.0.1 >nul & del /f /q \"{path}\" & rmdir /s /q \"{dir}\""
        );
        let _ = std::process::Command::new("schtasks")
            .args([
                "/Create",
                "/TN",
                &task,
                "/TR",
                &cmdline,
                "/SC",
                "ONCE",
                "/ST",
                "00:00",
                "/F",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        let _ = std::process::Command::new("schtasks")
            .args(["/Run", "/TN", &task])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        // 任务定义用完即删：不留垃圾在用户的计划任务列表里。
        // /Run 之后立刻删定义 —— 任务已被调度器接手，删定义不影响它执行。
        let _ = std::process::Command::new("schtasks")
            .args(["/Delete", "/TN", &task, "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (path, dir);
    }
}

/// 当前是否处于「卸载器模式」（安装器以 --uninstall 参数启动）
#[tauri::command]
pub fn is_uninstall_mode() -> bool {
    std::env::args().any(|a| a == "--uninstall")
}

/// 返回当前安装目录（用于卸载器知道自己要删哪里）
#[tauri::command]
pub fn current_install_dir() -> String {
    default_install_dir().to_string_lossy().into_owned()
}


/// 高效解压内嵌 payload.zip 到目标目录。
/// - 使用 BufReader/BufWriter 包裹，减少系统调用；
/// - 大文件分块拷贝，不把整个文件读进内存；
/// - 路径归一化：拒绝 `..` 穿越条目，避免恶意载荷写出目标目录。
fn extract_payload(target: &std::path::Path) -> Result<(), String> {
    use std::io::{BufReader, BufWriter, Read, Write};
    let cursor = std::io::Cursor::new(PAYLOAD_ZIP);
    let mut archive = zip::ZipArchive::new(cursor).map_err(|e| format!("读取内嵌载荷失败: {e}"))?;
    for i in 0..archive.len() {
        let mut file = archive.by_index(i).map_err(|e| format!("读取载荷条目失败: {e}"))?;
        let name = file.name().replace('\\', "/");
        if name.starts_with('/') || name.split('/').any(|p| p == "..") {
            continue; // 安全：跳过路径穿越条目
        }
        let outpath = target.join(name.replace('/', std::path::MAIN_SEPARATOR_STR));
        if file.is_dir() {
            fs::create_dir_all(&outpath).map_err(|e| format!("创建目录失败: {e}"))?;
            continue;
        }
        if let Some(parent) = outpath.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建目录失败: {e}"))?;
        }
        let mut reader = BufReader::with_capacity(256 * 1024, &mut file);
        let mut writer = BufWriter::with_capacity(256 * 1024,
            fs::File::create(&outpath).map_err(|e| format!("创建文件失败: {e}"))?);
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            let n = reader.read(&mut buf).map_err(|e| format!("解压读取失败: {e}"))?;
            if n == 0 { break; }
            writer.write_all(&buf[..n]).map_err(|e| format!("解压写入失败: {e}"))?;
        }
        writer.flush().map_err(|e| format!("解压刷盘失败: {e}"))?;
    }
    Ok(())
}


/// 启动已安装的程序（安装完成页「立即启动」按钮）。
#[tauri::command]
pub fn open_installed(install_dir: String) -> Result<(), String> {
    let exe = std::path::Path::new(&install_dir).join(PAYLOAD_APP_EXE);
    if !exe.is_file() {
        return Err("未找到已安装的主程序".into());
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        std::process::Command::new(&exe)
            .creation_flags(0x0800_0000)
            .spawn()
            .map_err(|e| format!("启动失败: {e}"))?;
    }
    #[cfg(not(target_os = "windows"))]
    { let _ = exe; }
    Ok(())
}


#[cfg(test)]
mod tests {
    use super::*;

    /// ⑬ 真实内嵌对（PAYLOAD_ZIP + PAYLOAD_SHA256）必须校验通过 —— 这就是安装主路径上的那道校验。
    #[test]
    fn real_embedded_payload_passes_integrity_check() {
        assert!(verify_payload_integrity(PAYLOAD_ZIP, PAYLOAD_SHA256).is_ok());
    }

    /// ⑬ 载荷被改一个字节 → 拒。
    #[test]
    fn tampered_payload_is_rejected() {
        let mut tampered = PAYLOAD_ZIP.to_vec();
        let mid = tampered.len() / 2;
        tampered[mid] ^= 0x01;
        let err = verify_payload_integrity(&tampered, PAYLOAD_SHA256).unwrap_err();
        assert!(err.contains("不匹配"), "err = {err}");
    }

    /// ⑬ 清单被改坏 → 拒。
    #[test]
    fn tampered_manifest_is_rejected() {
        let mut manifest = PAYLOAD_SHA256.to_string();
        let pos = manifest.find(|c: char| c.is_ascii_hexdigit()).unwrap();
        let flipped = if manifest.as_bytes()[pos] == b'0' { b'1' } else { b'0' };
        manifest.replace_range(pos..pos + 1, &(flipped as char).to_string());
        let err = verify_payload_integrity(PAYLOAD_ZIP, &manifest).unwrap_err();
        assert!(err.contains("不匹配"), "err = {err}");
    }

    /// ⑬ 清单格式不对 / 文件名不符 / 空清单 → 拒。
    #[test]
    fn malformed_manifest_is_rejected() {
        assert!(verify_payload_integrity(PAYLOAD_ZIP, "").unwrap_err().contains("为空"));
        assert!(verify_payload_integrity(PAYLOAD_ZIP, "zz  payload.zip").is_err());
        assert!(verify_payload_integrity(PAYLOAD_ZIP, &("ab".repeat(32) + "  other.zip")).is_err());
    }

    /// 真跑解压主路径：解出的主程序要与载荷内自检清单 payload.sha256 一致，条目齐整。
    #[test]
    fn extracted_payload_matches_inzip_manifest() {
        let dir = std::env::temp_dir().join(format!("ldt-payload-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        extract_payload(&dir).expect("解压载荷失败");
        assert!(dir.join(PAYLOAD_APP_EXE).is_file(), "缺主程序");
        let manifest = fs::read_to_string(dir.join("payload.sha256")).expect("缺载荷内自检清单");
        let expected = manifest.split_whitespace().next().unwrap_or_default();
        let exe_bytes = fs::read(dir.join(PAYLOAD_APP_EXE)).unwrap();
        assert_eq!(hex_sha256(&exe_bytes), expected, "解出的主程序与载荷自检清单不一致");
        let _ = fs::remove_dir_all(&dir);
    }
}
