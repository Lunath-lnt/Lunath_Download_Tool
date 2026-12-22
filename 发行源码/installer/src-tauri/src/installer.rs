//! 安装器后端：安装 / 卸载 / 快捷方式 / 注册表。
//!
//! 安装流程：
//! 1. 校验内嵌载荷（payload.zip 的 SHA-256），不通过就中止
//! 2. 把载荷解压到目标目录（默认 %LOCALAPPDATA%\Programs\Lunath Download Tool）
//! 3. 自身复制一份作为卸载器
//! 4. 建开始菜单与桌面快捷方式
//! 5. 写卸载注册表项
//!
//! 卸载流程见 [`do_uninstall`]：程序文件、快捷方式、卸载项、开机自启项、浏览器扩展登记、
//! 运行日志与 WebView2 缓存一并清理；设置与下载历史默认保留，可勾选彻底删除。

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

/// 系统自带工具一律按 SystemRoot 下的绝对路径调用。
/// 安装器可能从 PATH 里没有 System32 的环境启动（被精简过 PATH 的终端、某些启动壳），
/// 只写程序名会报「找不到程序」——快捷方式静默创建失败就是这么来的。
fn sys_tool(relative: &str) -> PathBuf {
    std::env::var("SystemRoot")
        .map(|r| PathBuf::from(r).join("System32").join(relative))
        .unwrap_or_else(|_| PathBuf::from(relative))
}

/// 主程序是否正在运行（按映像名查）。绿色版文件名不同，不占安装目录，不算在内。
///
/// 运行中的 exe 被系统占用：安装时解压覆盖会报「拒绝访问」，卸载时删不掉主程序，
/// 两种都会留下半装/半卸的状态。装/卸之前先把话说明白。
#[cfg(target_os = "windows")]
fn app_running() -> bool {
    use std::os::windows::process::CommandExt;
    let needle = PAYLOAD_APP_EXE.to_ascii_lowercase();
    std::process::Command::new(sys_tool("tasklist.exe"))
        .args(["/FI", &format!("IMAGENAME eq {PAYLOAD_APP_EXE}"), "/NH", "/FO", "CSV"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .any(|l| l.to_ascii_lowercase().contains(&needle))
        })
        // tasklist 不可用时不拦：真被占用会在解压/删除那一步报出来
        .unwrap_or(false)
}

#[cfg(not(target_os = "windows"))]
fn app_running() -> bool {
    false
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

    if app_running() {
        return InstallResult {
            success: false,
            install_dir: dir.to_string_lossy().into_owned(),
            message: format!(
                "{APP_NAME} 正在运行，安装文件被占用。\n请先退出程序（右键任务栏右下角的托盘图标 → 退出），再点「开始安装」。"
            ),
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
    let shortcut_err = create_shortcuts(&target);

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
/// 直接调系统自带的 ShellLink COM 对象写 .lnk：不引第三方库，也不借 PowerShell
/// 的 WScript.Shell——光起一次 PowerShell 就要近两秒，COM 几十毫秒就写完，
/// 而且不依赖 PATH 里有没有 PowerShell。
fn create_shortcuts(target: &Path) -> Option<String> {
    let start_menu = dirs::data_dir()
        .map(|d| d.join("Microsoft").join("Windows").join("Start Menu").join("Programs"))
        .unwrap_or_else(|| PathBuf::from("."));
    let desktop = dirs::desktop_dir().unwrap_or_else(|| PathBuf::from("."));
    let start_lnk = start_menu.join(format!("{APP_NAME}.lnk"));
    let desktop_lnk = desktop.join(format!("{APP_NAME}.lnk"));

    #[cfg(target_os = "windows")]
    {
        // COM 有线程套间要求：单开一个线程做完就退，不受调用方所在线程的影响
        let worker = std::thread::Builder::new()
            .name("ldt-shortcuts".into())
            .spawn({
                let target = target.to_path_buf();
                move || write_shortcuts_com(&target, &[&start_lnk, &desktop_lnk])
            });
        match worker {
            Ok(h) => h.join().unwrap_or_else(|_| Some("快捷方式线程异常退出".into())),
            Err(e) => Some(e.to_string()),
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (target, &start_lnk, &desktop_lnk);
        None
    }
}

/// 在当前线程上初始化 COM，写完全部 .lnk 再反初始化；任何一个失败都带着路径报出来。
#[cfg(target_os = "windows")]
fn write_shortcuts_com(target: &Path, links: &[&Path]) -> Option<String> {
    use windows::core::{Interface, PCWSTR};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED, IPersistFile,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

    fn wide(p: &Path) -> Vec<u16> {
        p.to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect()
    }

    unsafe {
        let com_ready = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let result: windows::core::Result<()> = (|| {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            let target_w = wide(target);
            link.SetPath(PCWSTR(target_w.as_ptr()))?;
            let work_w = wide(target.parent().unwrap_or(Path::new(".")));
            link.SetWorkingDirectory(PCWSTR(work_w.as_ptr()))?;
            link.SetIconLocation(PCWSTR(target_w.as_ptr()), 0)?;
            let file: IPersistFile = link.cast()?;
            for l in links {
                let link_w = wide(l);
                file
                    .Save(PCWSTR(link_w.as_ptr()), true)
                    .map_err(|e| {
                        windows::core::Error::new(
                            e.code(),
                            &format!("{}（写入 {}）", e.message(), l.display()),
                        )
                    })?;
            }
            Ok(())
        })();
        if com_ready {
            CoUninitialize();
        }
        result.err().map(|e| e.to_string())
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
                // 「应用和功能」列表里的图标：指向主程序，不带这一项会显示成通用图标
                let _ = k.set_value("DisplayIcon", &format!("{},0", target.to_string_lossy()));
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

/// 主程序的数据目录名（%APPDATA% 与 %LOCALAPPDATA% 下同名）。
const APP_DATA_DIR: &str = "LunathDownloadTool";

/// 安装器的 WebView2 数据目录（Tauri 按标识名建在 %LOCALAPPDATA% 下，装完卸完都用不着）。
fn installer_webview_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("com.lunathdownloadtool.installer")
}

/// 卸载：删文件、删快捷方式、删注册表项、清运行痕迹。
///
/// 顺序有讲究：
/// 1. 主程序在运行就停手（运行中的 exe 删不掉，会卸成半截）；
/// 2. 先让主程序清掉它写进注册表的浏览器扩展登记——这一步要用到主程序 exe，
///    必须排在删文件前面。程序卸载后桥接服务就没了，登记不删的话浏览器里会
///    留下一个「由组织管理」、用户自己关不掉的扩展；
/// 3. 开机自启项（设置页写的 HKCU Run 值）一并删除，不留指向不存在文件的启动项；
///    系统对本程序的运行记录（MuiCache 等以完整路径为名的值）同样清掉；
/// 4. 运行日志与 WebView2 缓存是程序自己生成的，不是用户的东西，默认就删；
///    设置、下载历史与加速数据在 %APPDATA%\LunathDownloadTool 与
///    %LOCALAPPDATA%\LunathDownloadTool，默认保留，用户勾选后才整目录删除；
/// 5. 卸载器自身正在运行删不掉，连同安装目录交给进程退出后的收尾任务（见
///    [`spawn_post_exit_cleanup`]）。
#[tauri::command]
pub fn do_uninstall(install_dir: String, purge_user_data: Option<bool>) -> Result<(), String> {
    let dir = PathBuf::from(install_dir.trim());
    if !dir.exists() {
        return Err("安装目录不存在，可能已经卸载过了".into());
    }
    if app_running() {
        return Err(format!(
            "{APP_NAME} 正在运行，无法卸载。\n请先退出程序（右键任务栏右下角的托盘图标 → 退出）再试。"
        ));
    }

    // 浏览器扩展登记：交给主程序自己清（它知道本机的扩展 ID）。清不干净不阻塞卸载。
    let app_exe = dir.join(PAYLOAD_APP_EXE);
    if app_exe.is_file() {
        #[cfg(target_os = "windows")]
        let status = {
            use std::os::windows::process::CommandExt;
            std::process::Command::new(&app_exe)
                .arg("--cleanup-extension")
                .creation_flags(CREATE_NO_WINDOW)
                .status()
        };
        #[cfg(not(target_os = "windows"))]
        let status = std::process::Command::new(&app_exe).arg("--cleanup-extension").status();
        if let Ok(st) = status {
            if !st.success() {
                // 非零 = 有登记没删掉（多半是 HKLM 里的策略需要管理员权限）
                log::warn!("部分浏览器扩展登记未能删除: code={:?}", st.code());
            }
        }
    }
    // 值已清空后，把剩下的空策略键也删掉（别的软件往里写的东西不动）
    remove_empty_policy_keys();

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

    // 注册表：卸载项 + 开机自启项
    #[cfg(target_os = "windows")]
    {
        use winreg::enums::KEY_READ;
        let r = RegKey::predef(HKEY_CURRENT_USER);
        let _ = r.delete_subkey(UNINSTALL_KEY);
        if let Ok(run) = r.open_subkey_with_flags(AUTOSTART_RUN_KEY, KEY_READ) {
            // 只删指向本程序的那一条，同名但指向别的程序的值不动
            let ours = run
                .get_value::<String, _>(AUTOSTART_RUN_ENTRY)
                .map(|v| v.to_ascii_lowercase().contains(&PAYLOAD_APP_EXE.to_ascii_lowercase()))
                .unwrap_or(false);
            if ours {
                // 删除走预定义根键（自带完全访问）；只读句柄上 delete_value 会失败
                let _ = r.delete_value(format!(r"{AUTOSTART_RUN_KEY}\{AUTOSTART_RUN_ENTRY}"));
            }
        }
    }

    // 系统对本程序的运行记录
    remove_app_compat_traces(&dir);

    // 运行数据不能在这里删：卸载器窗口自己的 WebView2 缓存也在 %LOCALAPPDATA%，
    // 先删会让页面/窗口失效，getCurrentWindow().close() 就关不掉。
    // 统一挪到卸载器进程退出后的收尾任务。
    let mut extra_dirs = vec![installer_webview_dir()];
    if let Some((local, roaming)) = app_data_dirs() {
        extra_dirs.extend(uninstall_data_targets(
            &local,
            &roaming,
            purge_user_data.unwrap_or(false),
        ));
    }

    // 文件：先删主程序；卸载器自身正在运行，Windows 不允许删正在执行的 exe，
    // 连同安装目录与安装器缓存交给进程退出后的收尾任务（见 spawn_post_exit_cleanup）。
    let _ = fs::remove_file(dir.join(PAYLOAD_NAME));
    let _ = remove_dir_all_with_retry(&dir.join("logs"), 3, 150);
    spawn_post_exit_cleanup(&dir.join(UNINSTALLER_NAME), &extra_dirs);

    Ok(())
}

/// 删文件或目录，被占用时稍等再试（WebView2 的浏览器进程在主程序退出后还会活一小会儿）。
fn remove_dir_all_with_retry(path: &Path, attempts: u32, delay_ms: u64) -> std::io::Result<()> {
    let mut last = Ok(());
    for _ in 0..attempts {
        if !path.exists() {
            return Ok(());
        }
        last = if path.is_dir() {
            fs::remove_dir_all(path)
        } else {
            fs::remove_file(path)
        };
        if last.is_ok() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(delay_ms));
    }
    last
}

/// 主程序的数据目录（本地与漫游两个）。
fn app_data_dirs() -> Option<(PathBuf, PathBuf)> {
    Some((
        dirs::data_local_dir()?.join(APP_DATA_DIR),
        dirs::data_dir()?.join(APP_DATA_DIR),
    ))
}

/// 卸载时允许删除的数据目标。
///
/// 默认只清 WebView 缓存、日志、端口记录与浏览器扩展运行时；
/// `download-history.json`、`settings.json`、`accel-engine/` 等用户数据默认保留。
/// 只有用户明确勾选彻底删除时才把整个本地/漫游应用数据目录纳入。
fn uninstall_data_targets(local: &Path, roaming: &Path, purge: bool) -> Vec<PathBuf> {
    if purge {
        return vec![local.to_path_buf(), roaming.to_path_buf()];
    }
    vec![
        local.join("EBWebView"),
        local.join("logs"),
        local.join("lunath-download-tool.log"),
        local.join("bridge-port.txt"),
        local.join("extension"),
        local.join("browser-extension"),
        local.join("extension-key.bin"),
        roaming.join("extension"),
        roaming.join("browser-extension"),
        roaming.join("extension-key.bin"),
        roaming.join("bridge-token.txt"),
        roaming.join("mcp-token.txt"),
    ]
}

/// 系统对程序的运行记录：资源管理器的 MuiCache、程序兼容性助手以完整路径为名记着
/// 程序名与发行者，程序删掉后这些值就成了指向不存在文件的垃圾。只删名字以安装目录开头的值。
fn remove_app_compat_traces(dir: &Path) {
    #[cfg(target_os = "windows")]
    {
        use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE};
        const TRACES: [&str; 3] = [
            r"Software\Classes\Local Settings\Software\Microsoft\Windows\Shell\MuiCache",
            r"Software\Microsoft\Windows NT\CurrentVersion\AppCompatFlags\Compatibility Assistant\Store",
            r"Software\Microsoft\Windows NT\CurrentVersion\AppCompatFlags\Layers",
        ];
        let prefix = format!(
            "{}\\",
            dir.to_string_lossy().trim_end_matches('\\')
        )
        .to_ascii_lowercase();
        let root = RegKey::predef(HKEY_CURRENT_USER);
        for path in TRACES {
            let Ok(key) = root.open_subkey_with_flags(path, KEY_READ | KEY_WRITE) else {
                continue;
            };
            let victims: Vec<String> = key
                .enum_values()
                .flatten()
                .map(|(n, _)| n)
                .filter(|n| n.to_ascii_lowercase().starts_with(&prefix))
                .collect();
            for name in victims {
                let _ = key.delete_value(&name);
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = dir;
}

/// 浏览器扩展策略键：主程序 --cleanup-extension 已把本程序的值删净，这里把剩下的空键也删掉。
/// 只删「既没有值也没有子键」的键，别的软件写进同一个键的策略不受影响。
fn remove_empty_policy_keys() {
    #[cfg(target_os = "windows")]
    {
        use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ};
        // 与主程序 extension_install.rs 的 POLICY_BASES 保持一致
        const BASES: [&str; 2] = [
            r"Software\Policies\Google\Chrome",
            r"Software\Policies\Microsoft\Edge",
        ];
        const KINDS: [&str; 4] = [
            "ExtensionInstallForcelist",
            "ExtensionInstallAllowlist",
            "ExtensionInstallSources",
            "ExtensionSettings",
        ];
        for base in BASES {
            for kind in KINDS {
                let path = format!(r"{base}\{kind}");
                for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
                    let root = RegKey::predef(hive);
                    if let Ok(key) = root.open_subkey_with_flags(&path, KEY_READ) {
                        if key.enum_values().next().is_none() && key.enum_keys().next().is_none() {
                            let _ = root.delete_subkey(&path);
                        }
                    }
                }
            }
        }
    }
}

/// PowerShell 单引号字符串字面量（里面的单引号写成两个）。
fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// 载荷里安装时写进安装目录的文件（相对路径，不含目录项）。
/// 卸载时按这份清单逐个删，而不是把安装目录整个清空——
/// 用户要是把程序装进了一个本来就有东西的文件夹，别的文件不能跟着遭殃。
fn payload_file_names() -> Vec<String> {
    let mut names = Vec::new();
    if let Ok(mut archive) = zip::ZipArchive::new(std::io::Cursor::new(PAYLOAD_ZIP)) {
        for i in 0..archive.len() {
            if let Ok(file) = archive.by_index(i) {
                if file.is_file() {
                    if let Ok(name) = file.name() {
                        names.push(name.replace('\\', "/"));
                    }
                }
            }
        }
    }
    if names.is_empty() {
        names.push(PAYLOAD_APP_EXE.to_string());
    }
    names
}

/// 生成收尾脚本正文（纯函数，便于单测）。
///
/// 脚本含中文路径，所以带 BOM：Windows PowerShell 只认带 BOM 的 UTF-8，
/// 否则会按系统代码页解析，中文路径变乱码就删不到了。
/// 语法按 Windows PowerShell 5.1 写——数组最后一项后面不能带逗号（5.1 报
/// Missing expression after ','，整个脚本一行都不执行；7.x 允许，很容易踩）。
///
/// - `files`：安装目录下要删的文件（相对路径，安装器自己写进去的）
/// - `dirs`：整个都归本程序的目录（安装目录下的 logs、安装器的 WebView2 缓存）
/// - 安装目录本身只在清空后才删；里面还有别的东西就原样留着
fn cleanup_script(pid: u32, install_dir: &str, files: &[String], dirs: &[String]) -> String {
    let lines = |items: &[String]| {
        items
            .iter()
            .map(|s| format!("    {}", ps_quote(s)))
            .collect::<Vec<_>>()
            .join(",\n")
    };
    let (file_lines, dir_lines) = (lines(files), lines(dirs));
    format!(
        r#"{BOM}# Lunath Download Tool 卸载收尾：删除安装器写进安装目录的文件、卸载器自身与安装器缓存。
# 卸载器退出前这些文件被占用，所以等进程结束后反复清理，清干净即结束。
# 安装目录里若还有用户自己的文件，目录原样保留。
$ErrorActionPreference = 'SilentlyContinue'
Wait-Process -Id {pid} -ErrorAction SilentlyContinue
$dir = {dir}
$files = @(
{files}
)
$dirs = @(
{dirs}
)
for ($i = 0; $i -lt 60; $i++) {{
    foreach ($f in $files) {{
        $p = Join-Path $dir $f
        if (Test-Path -LiteralPath $p -PathType Leaf) {{ Remove-Item -LiteralPath $p -Force }}
    }}
    foreach ($d in $dirs) {{
        if (Test-Path -LiteralPath $d) {{ Remove-Item -LiteralPath $d -Recurse -Force }}
    }}
    $left = $false
    foreach ($f in $files) {{ if (Test-Path -LiteralPath (Join-Path $dir $f)) {{ $left = $true }} }}
    foreach ($d in $dirs) {{ if (Test-Path -LiteralPath $d) {{ $left = $true }} }}
    if (-not $left) {{ break }}
    Start-Sleep -Milliseconds 250
}}
if (Test-Path -LiteralPath $dir -PathType Container) {{
    try {{ [System.IO.Directory]::Delete($dir, $false) }} catch {{}}
}}
Remove-Item -LiteralPath $PSCommandPath -Force
"#,
        BOM = "\u{feff}",
        pid = pid,
        dir = ps_quote(install_dir),
        files = file_lines,
        dirs = dir_lines,
    )
}

/// 开机自启项所在位置（与主程序 settings.rs 里的常量一致）。
#[cfg(target_os = "windows")]
const AUTOSTART_RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(target_os = "windows")]
const AUTOSTART_RUN_ENTRY: &str = "LunathDownloadTool";

/// 进程退出后的收尾清理：删卸载器自身、安装器写进安装目录的其余文件、安装器缓存，
/// 安装目录清空后一并删掉（里面有用户自己的文件就留着）。
///
/// Windows 不允许删除正在运行的 exe，卸载器就放在安装目录里，所以这一步必须等本进程退出。
/// 仍然用「计划任务」：由任务计划服务拉起，完全脱离本进程的生命周期
/// （spawn 出来的 cmd 会随父进程退出被一起终止，卸载器就永远删不掉）。
///
/// 旧做法是让 cmd 固定睡 3 秒再 `rmdir /s /q` 整个安装目录；现在任务跑的是一段
/// PowerShell 脚本：先等卸载器进程结束，再每 250 毫秒清一次，清干净立刻结束
/// （实测 2 秒上下），最长等 15 秒；只删安装器自己写进去的文件，安装目录空了才删目录。
/// 脚本最后删掉自己，任务定义随即删除，不留痕迹。
fn spawn_post_exit_cleanup(uninstaller: &Path, extra_dirs: &[PathBuf]) {
    let Some(dir) = uninstaller.parent() else {
        return;
    };
    let mut files = payload_file_names();
    files.push(UNINSTALLER_NAME.to_string());
    let mut dirs: Vec<String> = vec![dir.join("logs").to_string_lossy().to_string()];
    dirs.extend(extra_dirs.iter().map(|d| d.to_string_lossy().to_string()));
    let script = cleanup_script(std::process::id(), &dir.to_string_lossy(), &files, &dirs);

    let script_path = std::env::temp_dir().join(format!(
        "ldt-uninstall-cleanup-{}.ps1",
        std::process::id()
    ));
    if fs::write(&script_path, script.as_bytes()).is_err() {
        return;
    }
    let ps = sys_tool(r"WindowsPowerShell\v1.0\powershell.exe");
    let tr = format!(
        "\"{}\" -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File \"{}\"",
        ps.to_string_lossy(),
        script_path.to_string_lossy()
    );

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let task = format!("LunathDownloadTool_Uninstall_{}", std::process::id());
        // 收尾任务是尽力而为：计划任务起不来也不能让卸载失败，所以结果只写日志
        let schtasks = |args: &[&str]| {
            let res = std::process::Command::new(sys_tool("schtasks.exe"))
                .args(args)
                .creation_flags(CREATE_NO_WINDOW)
                .output();
            if !matches!(&res, Ok(o) if o.status.success()) {
                log::warn!("计划任务操作未成功: {} {:?}", args[0], res.map(|o| o.status.code()));
            }
        };
        schtasks(&[
            "/Create", "/TN", &task, "/TR", &tr, "/SC", "ONCE", "/ST", "00:00", "/F",
        ]);
        schtasks(&["/Run", "/TN", &task]);
        // 任务定义用完即删：不留垃圾在用户的计划任务列表里。
        // /Run 之后立刻删定义 —— 任务已被调度器接手，删定义不影响它执行。
        schtasks(&["/Delete", "/TN", &task, "/F"]);
    }
    #[cfg(not(target_os = "windows"))]
    let _ = tr;
}

/// 当前是否处于「卸载器模式」（安装器以 --uninstall 参数启动）
#[tauri::command]
pub fn is_uninstall_mode() -> bool {
    std::env::args().any(|a| a == "--uninstall")
}

/// 返回当前安装目录（界面用它预填）。
///
/// - 卸载模式：卸载器就放在安装目录里，以自身所在目录为准。旧实现一律返回默认目录，
///   用户当初装在别的目录时，卸载会去删一个不存在的默认目录并提示「已经卸载过了」。
/// - 安装模式：上次装过就沿用上次的目录（升级落在原地，卸载项与快捷方式不用挪），
///   没装过才是默认目录。
#[tauri::command]
pub fn current_install_dir() -> String {
    if is_uninstall_mode() {
        if let Some(dir) = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        {
            return dir.to_string_lossy().into_owned();
        }
    }
    if let Some(prev) = previous_install_dir() {
        return prev;
    }
    default_install_dir().to_string_lossy().into_owned()
}

/// 上次安装时写进卸载项的目录；目录还在才认。
fn previous_install_dir() -> Option<String> {
    #[cfg(target_os = "windows")]
    {
        use winreg::enums::{HKEY_CURRENT_USER, KEY_READ};
        let dir: String = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(UNINSTALL_KEY, KEY_READ)
            .ok()?
            .get_value("InstallLocation")
            .ok()?;
        let trimmed = dir.trim();
        if trimmed.is_empty() {
            return None;
        }
        let mut path = PathBuf::from(trimmed);
        // v1.3.1 及更早把 InstallLocation 写成了主程序的完整路径，不是目录。
        if path.is_file() {
            path = path.parent()?.to_path_buf();
        }
        if !path.join(PAYLOAD_APP_EXE).is_file() {
            return None;
        }
        Some(path.to_string_lossy().into_owned())
    }
    #[cfg(not(target_os = "windows"))]
    {
        None
    }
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
        let name = file
            .name()
            .map_err(|e| format!("读取载荷条目名称失败: {e}"))?
            .replace('\\', "/");
        let Some(relative) = safe_payload_relative_path(&name) else {
            continue; // 安全：跳过绝对路径、盘符、父目录与其它前缀
        };
        let outpath = target.join(relative);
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

/// 只接受普通相对路径组件；拒绝 `/abs`、`C:/drive`、UNC、`..`、`.` 空路径。
fn safe_payload_relative_path(name: &str) -> Option<PathBuf> {
    let normalized = name.replace('\\', "/");
    let path = Path::new(&normalized);
    if normalized.starts_with('/') || path.is_absolute() {
        return None;
    }
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::Normal(part) => out.push(part),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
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

    #[test]
    fn cleanup_script_is_valid_powershell_51() {
        let files = vec![
            "Lunath Download Tool.exe".to_string(),
            "卸载 Lunath Download Tool.exe".to_string(),
        ];
        let dirs = vec![
            r"C:\装 'x'\Lunath Download Tool\logs".to_string(),
            r"C:\Users\a\AppData\Local\com.lunathdownloadtool.installer".to_string(),
        ];
        let script = cleanup_script(4242, r"C:\装 'x'\Lunath Download Tool", &files, &dirs);
        assert!(script.starts_with('\u{feff}'), "必须带 BOM，否则 5.1 按代码页解析中文路径");
        assert!(script.contains("Wait-Process -Id 4242 "), "要等本进程退出");
        assert!(script.contains(r"$dir = 'C:\装 ''x''\Lunath Download Tool'"), "安装目录要转义单引号");

        let array = |name: &str| -> Vec<String> {
            let head = format!("{name} = @(\n");
            let start = script.find(&head).expect("缺数组") + head.len();
            let end = script[start..].find("\n)").expect("数组没有收尾") + start;
            script[start..end].lines().map(|l| l.trim_start_matches(' ').to_string()).collect()
        };
        let file_lines = array("$files");
        let dir_lines = array("$dirs");
        assert_eq!(file_lines, vec!["'Lunath Download Tool.exe',", "'卸载 Lunath Download Tool.exe'"]);
        assert_eq!(dir_lines.len(), 2, "logs 与安装器缓存两个目录");
        for (i, line) in file_lines.iter().enumerate() {
            assert_eq!(line.ends_with(','), i < file_lines.len() - 1, "只有非最后一项后面带逗号（Windows PowerShell 5.1 不接受尾逗号）：{line}");
        }
        for (i, line) in dir_lines.iter().enumerate() {
            assert_eq!(line.ends_with(','), i < dir_lines.len() - 1, "只有非最后一项后面带逗号：{line}");
        }
        assert!(dir_lines[0].contains(r"'C:\装 ''x''\Lunath Download Tool\logs'"), "路径里的单引号要写成两个");

        assert!(script.contains("Join-Path $dir $f"), "安装目录里的文件按相对路径逐个删");
        assert!(script.contains("[System.IO.Directory]::Delete($dir, $false)"), "安装目录只在空了的时候才删（非递归）");
        assert!(!script.contains("Remove-Item -LiteralPath $dir "), "不能递归清空安装目录：里面可能有用户自己的文件");
        assert!(script.trim_end().ends_with("Remove-Item -LiteralPath $PSCommandPath -Force"), "脚本最后要删掉自己");
    }

    #[test]
    fn default_uninstall_preserves_history_and_settings() {
        let local = Path::new(r"C:\Users\a\AppData\Local\LunathDownloadTool");
        let roaming = Path::new(r"C:\Users\a\AppData\Roaming\LunathDownloadTool");
        let targets = uninstall_data_targets(local, roaming, false);
        assert!(!targets.iter().any(|p| p == local || p == roaming));
        assert!(!targets.iter().any(|p| {
            let n = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
            n == "download-history.json" || n == "settings.json" || n == "accel-engine"
        }));
        for name in ["extension", "browser-extension", "extension-key.bin"] {
            assert!(targets.contains(&local.join(name)), "默认卸载应清理本地扩展运行时：{name}");
            assert!(targets.contains(&roaming.join(name)), "默认卸载应清理漫游扩展运行时：{name}");
        }
        assert!(targets.contains(&roaming.join("bridge-token.txt")));
        assert!(targets.contains(&roaming.join("mcp-token.txt")));
        let purge = uninstall_data_targets(local, roaming, true);
        assert_eq!(purge, vec![local.to_path_buf(), roaming.to_path_buf()]);
    }

    #[test]
    fn payload_file_names_are_our_own_files() {
        let names = payload_file_names();
        assert!(names.contains(&PAYLOAD_APP_EXE.to_string()), "清单里必须有主程序：{names:?}");
        assert!(names.iter().all(|n| !n.is_empty() && !n.ends_with('/')), "只收文件，不收目录：{names:?}");
        assert!(names.iter().all(|n| !n.starts_with('/') && !n.split('/').any(|p| p == "..")), "不能出现绝对路径或穿越：{names:?}");
    }

    #[test]
    fn payload_relative_paths_reject_drive_roots_and_parent_components() {
        assert!(safe_payload_relative_path("文档/使用协议.md").is_some());
        for bad in ["/etc/passwd", r"\Windows\x", "C:/Users/x", r"C:\Users\x", "//server/share/a", "../x", "a/../../b", ""] {
            assert!(safe_payload_relative_path(bad).is_none(), "应拒绝不安全路径: {bad}");
        }
    }
}
