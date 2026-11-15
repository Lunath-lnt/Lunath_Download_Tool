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

    let Some(res) = resource_dir() else {
        return InstallResult {
            success: false,
            install_dir: dir.to_string_lossy().into_owned(),
            message: "无法定位安装器所在目录".into(),
        };
    };

    // payload：主程序 exe
    let payload = res.join(PAYLOAD_NAME);
    if !payload.exists() {
        return InstallResult {
            success: false,
            install_dir: dir.to_string_lossy().into_owned(),
            message: format!("安装包内缺少 {PAYLOAD_NAME}，请重新下载完整安装包"),
        };
    }

    if let Err(e) = fs::create_dir_all(&dir) {
        return InstallResult {
            success: false,
            install_dir: dir.to_string_lossy().into_owned(),
            message: format!("创建安装目录失败：{e}"),
        };
    }

    // 主程序：正在运行的文件无法覆盖，先尝试删掉旧的
    let target = dir.join(PAYLOAD_NAME);
    if target.exists() {
        let _ = fs::remove_file(&target);
    }
    if let Err(e) = fs::copy(&payload, &target) {
        return InstallResult {
            success: false,
            install_dir: dir.to_string_lossy().into_owned(),
            message: format!("复制主程序失败：{e}"),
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

    let out = std::process::Command::new("powershell")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &script])
        .output();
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
