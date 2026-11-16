//! 浏览器扩展的一键安装辅助。
//!
//! 现实约束：Chrome / Edge 不允许外部程序静默安装扩展（除企业策略下发或
//! 商店签名包）。所以这里的「一键」做的是把用户从四步里省掉三步：
//!   1) 找到随程序分发的扩展目录（安装目录 / 绿色版目录 / 开发目录）
//!   2) 复制到固定位置 %APPDATA%\LunathDownloadTool\browser-extension
//!   3) 启动已安装的 Chrome / Edge 并打开扩展管理页
//!   4) 把该目录路径回传前端（前端自动复制到剪贴板并给出两步图文提示）

use std::path::{Path, PathBuf};
use tauri::Manager;

/// 安装结果，交给前端展示与复制。
#[derive(serde::Serialize)]
pub struct ExtensionInstallResult {
    /// 是否成功准备好扩展目录
    pub ok: bool,
    /// 扩展目录绝对路径
    pub dir: String,
    /// 浏览器名（Chrome / Edge / 未检测到）
    pub browser: String,
    /// 浏览器可执行文件路径
    pub browser_path: String,
    /// 是否已拉起浏览器的扩展管理页
    pub opened: bool,
    /// 给用户看的明文说明
    pub message: String,
}

/// 扩展目录的候选位置（按优先级）。
fn candidate_dirs(app: &tauri::AppHandle) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            out.push(dir.join("浏览器扩展"));
            out.push(dir.join("resources").join("浏览器扩展"));
            if let Some(up) = dir.parent() {
                out.push(up.join("浏览器扩展"));
            }
        }
    }
    if let Ok(res) = app.path().resource_dir() {
        out.push(res.join("浏览器扩展"));
    }
    // 开发期：源码树里的 浏览器扩展/
    out.push(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("浏览器扩展"),
    );
    out
}

/// 目录里是否有 MV3 扩展的清单文件。
fn is_extension_dir(dir: &Path) -> bool {
    dir.join("manifest.json").is_file()
}

/// 递归复制目录（扩展只有几个小文件，不需要第三方 crate）。
fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let src = entry.path();
        let dst = to.join(entry.file_name());
        if src.is_dir() {
            copy_dir(&src, &dst)?;
        } else {
            std::fs::copy(&src, &dst)?;
        }
    }
    Ok(())
}

/// 在常见安装位置找 Chrome / Edge。
fn find_browser() -> Option<(String, PathBuf)> {
    let mut chrome: Vec<PathBuf> = Vec::new();
    let mut edge: Vec<PathBuf> = Vec::new();

    let pf = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".into());
    let pf86 =
        std::env::var("ProgramFiles(x86)").unwrap_or_else(|_| r"C:\Program Files (x86)".into());
    let local = std::env::var("LOCALAPPDATA").unwrap_or_default();

    chrome.push(PathBuf::from(&pf).join(r"Google\Chrome\Application\chrome.exe"));
    chrome.push(PathBuf::from(&pf86).join(r"Google\Chrome\Application\chrome.exe"));
    if !local.is_empty() {
        chrome.push(PathBuf::from(&local).join(r"Google\Chrome\Application\chrome.exe"));
    }
    edge.push(PathBuf::from(&pf86).join(r"Microsoft\Edge\Application\msedge.exe"));
    edge.push(PathBuf::from(&pf).join(r"Microsoft\Edge\Application\msedge.exe"));
    if !local.is_empty() {
        edge.push(PathBuf::from(&local).join(r"Microsoft\Edge\Application\msedge.exe"));
    }

    // 优先 Edge（Windows 自带，命中率最高），再 Chrome
    for (name, list) in [("Edge", edge), ("Chrome", chrome)] {
        for p in list {
            if p.is_file() {
                return Some((name.to_string(), p));
            }
        }
    }
    None
}

/// 浏览器扩展的当前连接状态。
///
/// 只回答一件事：扩展到底装上并连上了没有。装上与否看本机是否已释放扩展文件，
/// 连上与否看桥接服务最近有没有收到扩展心跳 —— 用户报「一键安装失效」时，
/// 界面要能直接指出卡在哪一步，而不是让人猜。
#[derive(serde::Serialize)]
pub struct ExtensionStatus {
    /// 本机桥接服务是否在跑
    pub bridge_running: bool,
    /// 桥接端口
    pub port: u16,
    /// 最近一次收到扩展心跳的 Unix 毫秒（0 = 从未收到）
    pub last_ping_ms: u64,
    /// 距上次心跳的秒数；从未收到为 -1
    pub ping_age_sec: i64,
    /// 扩展文件是否已释放到本机固定位置
    pub extracted: bool,
    /// 释放位置
    pub dir: String,
}

/// 查询扩展状态。
#[tauri::command]
pub fn extension_status(app: tauri::AppHandle) -> ExtensionStatus {
    let dir = app.path().app_data_dir().ok().map(|d| d.join("browser-extension"));
    let extracted = dir
        .as_ref()
        .map(|d| d.join("manifest.json").is_file())
        .unwrap_or(false);
    let last = crate::bridge_server::last_extension_ping_ms();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    ExtensionStatus {
        bridge_running: crate::bridge_server::is_running(),
        port: crate::bridge_server::current_port(),
        last_ping_ms: last,
        ping_age_sec: if last == 0 {
            -1
        } else {
            (now.saturating_sub(last) / 1000) as i64
        },
        extracted,
        dir: dir.map(|d| d.to_string_lossy().to_string()).unwrap_or_default(),
    }
}

/// 一键安装浏览器扩展。
#[tauri::command]
pub fn install_browser_extension(app: tauri::AppHandle) -> Result<ExtensionInstallResult, String> {
    // 1. 找到随程序分发的扩展
    let source = candidate_dirs(&app)
        .into_iter()
        .find(|d| is_extension_dir(d))
        .ok_or_else(|| {
            "找不到随程序分发的「浏览器扩展」目录。若你是解压安装，请确认扩展目录与主程序在同一层。"
                .to_string()
        })?;

    // 2. 复制到固定位置（跨版本稳定，浏览器记住的路径不会因为换目录而失效）
    let target = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("拿不到应用数据目录：{e}"))?
        .join("browser-extension");
    if target.exists() {
        let _ = std::fs::remove_dir_all(&target);
    }
    copy_dir(&source, &target).map_err(|e| format!("复制扩展文件失败：{e}"))?;

    // 3. 拉起浏览器的扩展管理页
    let mut browser = "未检测到".to_string();
    let mut browser_path = String::new();
    let mut opened = false;
    if let Some((name, path)) = find_browser() {
        browser = name.clone();
        browser_path = path.to_string_lossy().to_string();
        match std::process::Command::new(&path)
            .arg("chrome://extensions/")
            .spawn()
        {
            Ok(_) => opened = true,
            Err(e) => log::warn!("[ext] 启动 {name} 失败: {e}"),
        }
    }

    let message = if opened {
        format!("已复制扩展文件并打开 {browser} 的扩展管理页。开启「开发者模式」后点「加载已解压的扩展程序」，粘贴路径即可。")
    } else {
        "已复制扩展文件。请手动打开浏览器的扩展管理页（chrome://extensions），开启「开发者模式」后点「加载已解压的扩展程序」，粘贴路径即可。".to_string()
    };

    log::info!("[ext] 扩展已就绪: {:?} -> {:?} (browser={browser}, opened={opened})", source, target);

    Ok(ExtensionInstallResult {
        ok: true,
        dir: target.to_string_lossy().to_string(),
        browser,
        browser_path,
        opened,
        message,
    })
}
