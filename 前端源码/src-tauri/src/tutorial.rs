//! 内置图文教程：教程页与 3 张截图全部 include_bytes! 进 exe，
//! 运行时按需“解密”释放到桌面（不落地任何压缩包），并保证扩展本体
//! 在文档目录就绪。应用内教程弹窗用的是同一批素材（前端打包内嵌）。

use std::path::PathBuf;

/// 教程截图（与前端 src/assets/tutorial 是同一批文件）。
const IMG_ADDRESS: &[u8] = include_bytes!("../tutorial/01-address.png");
const IMG_UNPACKED: &[u8] = include_bytes!("../tutorial/02-load-unpacked.png");
const IMG_SELECT: &[u8] = include_bytes!("../tutorial/03-select-folder.png");

/// 教程页模板：{EXT_DIR} 在导出时替换为扩展文件夹的真实路径。
const TUTORIAL_HTML: &str = include_str!("../tutorial/图文教程.html");

/// 教程导出目录：桌面\Lunath Download Tool 安装教程\
pub fn guide_dir() -> Result<PathBuf, String> {
    let desktop = dirs::desktop_dir()
        .or_else(dirs::home_dir)
        .ok_or_else(|| "找不到用户桌面目录".to_string())?;
    Ok(desktop.join("Lunath Download Tool 安装教程"))
}

#[derive(serde::Serialize)]
pub struct GuideExportResult {
    pub ok: bool,
    /// 教程导出目录（桌面）
    pub dir: String,
    /// 扩展文件夹本身（文档\…\Lunath_Download_Expand_版本）
    pub ext_dir: String,
    pub files: u32,
    pub message: String,
}

/// 把内嵌教程释放到桌面：
///   桌面\Lunath Download Tool 安装教程\图文教程.html
///                                 \images\01~03.png
///                                 \使用说明.txt
/// 全部明文写出，无 zip 无残留；重复导出直接覆盖（同内容幂等）。
#[tauri::command]
pub async fn extension_guide_export(ext_dir: String) -> Result<GuideExportResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let dir = guide_dir()?;
        let img_dir = dir.join("images");
        std::fs::create_dir_all(&img_dir).map_err(|e| format!("创建教程目录失败：{e}"))?;

        let html = TUTORIAL_HTML.replace("{EXT_DIR}", &ext_dir);
        let mut files = 0u32;
        let mut write = |rel: &str, bytes: &[u8]| -> Result<(), String> {
            let path = dir.join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| format!("创建目录失败：{e}"))?;
            }
            std::fs::write(&path, bytes).map_err(|e| format!("写出 {rel} 失败：{e}"))?;
            files += 1;
            Ok(())
        };

        write("图文教程.html", html.as_bytes())?;
        write("images/01-address.png", IMG_ADDRESS)?;
        write("images/02-load-unpacked.png", IMG_UNPACKED)?;
        write("images/03-select-folder.png", IMG_SELECT)?;
        write(
            "使用说明.txt",
            guide_readme(&ext_dir).as_bytes(),
        )?;

        log::info!("[ext] guide exported to {} ({} files)", dir.display(), files);
        Ok(GuideExportResult {
            ok: true,
            dir: dir.to_string_lossy().to_string(),
            ext_dir,
            files,
            message: "图文教程已释放到桌面。".to_string(),
        })
    })
    .await
    .map_err(|e| format!("导出教程线程失败：{e}"))?
}

fn guide_readme(ext_dir: &str) -> String {
    format!(
        "Lunath Download Tool 浏览器扩展安装教程\n\
         ========================================\n\
         \n\
         1. 双击「图文教程.html」，按里面的 5 步做（有截图，照抄即可）。\n\
         2. 扩展文件夹已经解压好：\n\
            {ext_dir}\n\
            安装时选的就是这个文件夹本身（里面有 manifest.json）。\n\
         3. Lunath Download Tool 的「设置 → 浏览器扩展 → 安装教程」里可以：\n\
            一键复制上面路径、一键打开浏览器扩展页。\n\
         \n\
         隐私：扩展只与本机 127.0.0.1 通信，不上传任何数据。\n",
        ext_dir = ext_dir
    )
}

/// 在资源管理器中打开一个文件夹（确保用户可见）。
///
/// 不走 opener 插件：其 open_path 有权限 scope，默认拒绝任意路径；
/// 这里只接受存在的目录，用 explorer 打开，无 scope 限制。
#[tauri::command]
pub fn guide_open_folder(dir: String) -> Result<(), String> {
    let path = std::path::PathBuf::from(&dir);
    if !path.is_dir() {
        return Err(format!("不是有效目录：{dir}"));
    }
    std::process::Command::new("explorer.exe")
        .arg(&path)
        .spawn()
        .map_err(|e| format!("打开文件夹失败：{e}"))?;
    Ok(())
}
