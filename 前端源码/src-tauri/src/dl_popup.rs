//! 下载进度展示窗口。
//!
//! 形态（设置里二选一，可关）：
//! - popup：每个下载任务一个独立小窗（NDM 式），标题栏是文件名，
//!   下面有状态/大小/速度/剩余时间/分段块进度条/暂停继续取消。
//!   浏览器扩展交来的任务自动弹窗，主窗口保持不动。
//! - off：不弹任何窗口，进度只在下载器页面看。
//!
//! 设置键（settings.json）：`accel_progress_mode` = "popup" | "off"（默认 popup）。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{LazyLock, Mutex};
use tauri::Emitter;
use tauri::Manager;

/// 弹窗创建串行锁：快速连续建窗时 WebView2 环境存在竞争，可能造出「窗口壳在、
/// 内容永远白屏」的僵尸窗（webview 初始化失败）。创建段互斥降低触发概率。
static CREATE_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

/// 「已建窗但 webview 尚未回报任何打点」登记表：超时未回报视为初始化失败。
struct PendingWin {
    name: String,
    url: String,
    retries: u32,
}
static PENDING: LazyLock<Mutex<HashMap<String, PendingWin>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// 全项目窗口共用的 WebView2 启动参数（与 tauri.conf.json 逐字一致）。
/// 不一致会导致 WebView2 环境不匹配、窗口创建失败。
pub const WINDOW_BROWSER_ARGS: &str = "--disable-features=MediaSessionService,HardwareMediaKeyHandling,msWebOOUI,msPdfOOUI,msSmartScreenProtection,msEdgeAutofill,msEdgeShopping,msEdgeWallet --autoplay-policy=no-user-gesture-required --disable-background-networking --disable-client-side-phishing-detection --disable-component-update --disable-default-apps --disable-backgrounding-occluded-windows --disable-renderer-backgrounding --disable-extensions --disable-sync";

/// 弹窗级联偏移序号：递增计数器，避免窗口关闭后基准回退造成位置跳动
static POPUP_SEQ: AtomicU32 = AtomicU32::new(0);

/// 进度展示模式读取（默认 popup）
fn progress_mode(app: &tauri::AppHandle) -> String {
    match crate::settings::read_settings_value(app, "accel_progress_mode") {
        Some(serde_json::Value::String(s)) => match s.as_str() {
            "popup" | "off" => s.to_string(),
            _ => "popup".to_string(),
        },
        _ => "popup".to_string(),
    }
}

/// 任务 ID → 窗口 label。任务 ID 是去重后的文件名（可能含非法字符），
/// 统一 hash 成短标签，同一任务天然幂等（不会重复开窗）。
fn popup_label(task_id: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325; // FNV-1a
    for b in task_id.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("dlpop-{:016x}", hash)
}

/// 现在是否该弹窗：桥接来源的任务始终弹（用户不在主窗口前，
/// 浏览器发起的下载需要一个独立窗口告诉他进度）；
/// 界面手动加的任务只在主窗口不可见时才弹 —— 主窗口就在眼前时再叠一层只会挡界面。
fn should_show_popup(app: &tauri::AppHandle, source: &str) -> bool {
    source == "bridge" || {
        app.get_webview_window("main")
            .map(|w| !w.is_visible().unwrap_or(false) || w.is_minimized().unwrap_or(false))
            .unwrap_or(false)
    }
}

/// 为新任务打开下载弹窗（幂等：同一任务只开一个，重复调用聚焦到已有窗口）
pub fn show_task_popup(
    app: &tauri::AppHandle,
    task_id: &str,
    file_name: &str,
    url: &str,
    source: &str,
) {
    let mode = progress_mode(app);
    if mode == "off" {
        return;
    }
    if !should_show_popup(app, source) {
        return;
    }
    if let Err(e) = ensure_popup_window(app, task_id, file_name, url, 0) {
        log::warn!("[dl-popup] 打开下载弹窗失败: {}", e);
    }
}

fn ensure_popup_window(
    app: &tauri::AppHandle,
    task_id: &str,
    file_name: &str,
    url: &str,
    retries: u32,
) -> Result<(), String> {
    use tauri::{WebviewUrl, WebviewWindowBuilder};

    let label = popup_label(task_id);
    if let Some(win) = app.get_webview_window(&label) {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
        return Ok(());
    }

    // t0：窗口创建时刻（epoch 毫秒）。弹窗页据此回报「窗口出现 → 内容可见」的耗时，
    // 真机验证脚本直接读打点文件，不用靠外部工具掐表。
    let t0 = now_ms();
    // v1.2.0 修复：theme-mode 缺省或为 "system" 时也要跟随系统深色。
    // 旧实现只认显式 "dark"，而绝大多数用户从没手动切过主题（settings.json 里
    // 根本没有 theme-mode 键），Windows 深色模式下弹窗被判成 light——主窗黑、
    // 弹窗白，正是用户投诉的"阴间拼贴"之一。判定收敛到 popup_theme_dark。
    let is_dark = popup_theme_dark(app);
    let is_en = crate::settings::read_settings_value(app, "ui_language")
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .map(|s| s == "en")
        .unwrap_or(false);
    // 独立轻量入口：popup.html 只加载 React + tauri api，不再等整套主界面产物。
    let query = format!(
        "popup.html?id={}&name={}&t0={}&theme={}&lang={}",
        urlencoding::encode(task_id),
        urlencoding::encode(file_name),
        t0,
        if is_dark { "dark" } else { "light" },
        if is_en { "en" } else { "zh" }
    );
    // 骨架：不依赖主前端产物（i18n/主题那套要几百毫秒），WebView 首次绘制就有
    // 文件名/来源/状态，窗口不再是白屏。弹窗页首帧把它移除。
    let (label_url, label_status, label_size, status_text) = skeleton_labels(app);
    let meta = serde_json::json!({
        "id": task_id,
        "name": file_name,
        "url": url,
        "labelUrl": label_url,
        "labelStatus": label_status,
        "labelSize": label_size,
        "statusText": status_text,
    });
    let script = SKELETON_JS
        .replace("__T0__", &t0.to_string())
        .replace("__META__", &meta.to_string());
    // 级联偏移用递增序号：窗口关掉后序号不回退，位置不会跳
    let idx = POPUP_SEQ.fetch_add(1, Ordering::Relaxed) as f64;
    let builder = WebviewWindowBuilder::new(app, &label, WebviewUrl::App(query.into()))
        .title(file_name)
        .inner_size(460.0, 420.0)
        .min_inner_size(410.0, 330.0)
        .decorations(false)
        .resizable(true)
        .maximizable(false)
        .skip_taskbar(false)
        .shadow(true)
        .background_color(popup_bg(app))
        .initialization_script(script)
        .additional_browser_args(WINDOW_BROWSER_ARGS);

    let builder = if idx > 0.0 {
        builder.position(160.0 + idx * 26.0, 120.0 + idx * 26.0)
    } else {
        builder.center()
    };

    let win = {
        let _create = CREATE_LOCK.lock().unwrap();
        builder.build().map_err(|e| e.to_string())?
    };
    let _ = win.set_size(tauri::PhysicalSize::new(580, 520));
    let _ = win.show();
    let _ = win.set_focus();

    // 存活看门狗：弹窗页任何打点（骨架/挂载/绘制）都算 webview 活着。
    // 8 秒无任何回报 → webview 初始化失败（白屏僵尸窗），销毁后重建一次。
    {
        PENDING.lock().unwrap().insert(
            task_id.to_string(),
            PendingWin { name: file_name.to_string(), url: url.to_string(), retries },
        );
    }
    let app2 = app.clone();
    let aid = task_id.to_string();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(8));
        let entry = PENDING.lock().unwrap().remove(&aid);
        let Some(entry) = entry else { return; };
        log::warn!("[dl-popup] webview 8s 未回报（白屏僵尸窗），销毁重建: {aid}");
        if let Some(win) = app2.get_webview_window(&popup_label(&aid)) {
            let _ = win.destroy();
        }
        if entry.retries == 0 {
            if let Err(e) = ensure_popup_window(&app2, &aid, &entry.name, &entry.url, 1) {
                log::warn!("[dl-popup] 重建失败: {e}");
            }
        }
    });
    // 不再短暂置顶 + 起线程 sleep：置顶切换会触发窗口管理器重排，是弹窗慢半拍的来源。
    // show + focus 已足够让用户看到窗口，且无额外线程/延时。

    Ok(())
}

/// 关闭某个任务的弹窗（任务被移除时由前端触发命令）
pub fn close_task_popup(app: &tauri::AppHandle, task_id: &str) {
    let label = popup_label(task_id);
    if let Some(win) = app.get_webview_window(&label) {
        let _ = win.close();
    }
}

// ---------------------------------------------------------------------------
// Tauri 命令
// ---------------------------------------------------------------------------

/// 手动打开某个任务的弹窗（下载器页「弹窗预览」按钮等场景）
#[tauri::command]
pub fn accel_popup_open(app: tauri::AppHandle, id: String, file_name: String) -> Result<(), String> {
    let mode = progress_mode(&app);
    if mode == "off" {
        return Err("下载进度展示已设为「不展示」，请先在设置里开启".into());
    }
    // 手动开窗场景（下载器页预览按钮）只有 id 与文件名，来源留空
    ensure_popup_window(&app, &id, &file_name, "", 0)
}

/// 手动关闭某个任务的弹窗
#[tauri::command]
pub fn accel_popup_close(app: tauri::AppHandle, id: String) -> Result<(), String> {
    close_task_popup(&app, &id);
    Ok(())
}

/// 进度展示模式写入（前端设置卡调用；读侧在 progress_mode）
#[tauri::command]
pub fn accel_progress_mode_set(app: tauri::AppHandle, mode: String) -> Result<(), String> {
    if !matches!(mode.as_str(), "popup" | "off") {
        return Err(format!("未知模式: {}", mode));
    }
    crate::settings::save_settings_value(&app, "accel_progress_mode", serde_json::json!(mode));
    Ok(())
}

/// 弹窗骨架注入脚本（在页面任何脚本之前执行）。
///
/// 独立弹窗走的是主前端产物（含 i18n/主题等一整套初始化），首帧要等几百毫秒；
/// 骨架让「窗口出现到看见任务信息」压缩到 WebView 首次绘制，随后由弹窗页首帧移除。
/// 占位符：__T0__ 开窗时刻（epoch 毫秒）、__META__ 任务元信息。
const SKELETON_JS: &str = r##"(function () {
  try {
    var T0 = __T0__;
    var META = __META__;
    window.__DLP = { t0: T0, skelMs: -1 };
    function esc(s) {
      return String(s == null ? "" : s).replace(/[&<>"']/g, function (c) {
        return { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c];
      });
    }
    function hostOf(u) {
      try { return new URL(u).host; } catch (e) { return ""; }
    }
    function isDark() {
      try { return localStorage.getItem("chakra-ui-color-mode") === "dark"; } catch (e) { return false; }
    }
    function paint() {
      if (document.getElementById("dlp-skel")) return;
      var dark = isDark();
      var bg = dark ? "#1c1e24" : "#ffffff";
      var fg = dark ? "#f2f4f8" : "#2d3748";
      var sub = dark ? "#a0aec0" : "#718096";
      var card = dark ? "rgba(255,255,255,0.04)" : "rgba(0,0,0,0.03)";
      var line = dark ? "rgba(255,255,255,0.09)" : "rgba(0,0,0,0.08)";
      var track = dark ? "#2a2d36" : "#edf2f7";
      var accent = "#3B82F6";
      var css =
        "#dlp-skel{position:fixed;left:0;top:0;right:0;bottom:0;z-index:2147483647;background:" + bg +
        ";color:" + fg + ";font:13px/1.5 'Segoe UI','Microsoft YaHei',system-ui,sans-serif;display:flex;flex-direction:column;user-select:none}" +
        "#dlp-skel .tb{height:40px;display:flex;align-items:center;gap:8px;padding:0 12px;border-bottom:1px solid " + line + ";background:" + card + "}" +
        "#dlp-skel .nm{font-weight:600;flex:1;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}" +
        "#dlp-skel .bd{flex:1;padding:16px;box-sizing:border-box}" +
        "#dlp-skel .row{background:" + card + ";border-radius:10px;padding:12px;display:flex;flex-direction:column;gap:8px;box-sizing:border-box}" +
        "#dlp-skel .l{display:flex;justify-content:space-between;gap:10px}" +
        "#dlp-skel .l span{color:" + sub + ";min-width:104px;flex-shrink:0}" +
        "#dlp-skel .l b{font-weight:500;color:" + fg + ";overflow:hidden;text-overflow:ellipsis;white-space:nowrap}" +
        "#dlp-skel .bar{height:16px;border-radius:6px;background:" + track + ";overflow:hidden;margin-top:14px}" +
        "#dlp-skel .bar i{display:block;height:100%;width:30%;background:linear-gradient(90deg," + accent + "88," + accent + ");animation:dlp 1.2s ease-in-out infinite}" +
        "@keyframes dlp{0%{transform:translateX(-110%)}100%{transform:translateX(340%)}}";
      var st = document.createElement("style");
      st.textContent = css;
      (document.head || document.documentElement).appendChild(st);
      var d = document.createElement("div");
      d.id = "dlp-skel";
      d.setAttribute("aria-hidden", "true");
      d.innerHTML =
        '<div class="tb"><div class="nm">' + esc(META.name) + "</div></div>" +
        '<div class="bd"><div class="row">' +
        '<div class="l"><span>' + esc(META.labelUrl) + "</span><b>" + esc(hostOf(META.url)) + "</b></div>" +
        '<div class="l"><span>' + esc(META.labelStatus) + "</span><b style=\"color:" + accent + "\">" + esc(META.statusText) + "</b></div>" +
        '<div class="l"><span>' + esc(META.labelSize) + "</span><b>&mdash;</b></div>" +
        "</div><div class=\"bar\"><i></i></div></div>";
      document.body.appendChild(d);
      window.__DLP.skelMs = Date.now() - T0;
      reportSkel(window.__DLP.skelMs);
    }
    // 把「窗口创建 -> 骨架可见」的毫秒数回报后端打点（IPC 可能还没就绪，轮询重试）
    function reportSkel(ms) {
      var tries = 0;
      function attempt() {
        try {
          var inv = window.__TAURI_INTERNALS__ && window.__TAURI_INTERNALS__.invoke;
          if (inv) {
            inv("accel_popup_timing", { id: META.id, phase: "skeleton", ms: ms }).catch(function () {});
            return;
          }
        } catch (e) {}
        if (++tries < 80) { setTimeout(attempt, 50); }
      }
      attempt();
    }
    function whenBody() {
      if (document.body) { paint(); return; }
      var mo = new MutationObserver(function () {
        if (document.body) { mo.disconnect(); paint(); }
      });
      try { mo.observe(document.documentElement, { childList: true, subtree: true }); } catch (e) {}
      var n = 0;
      var iv = setInterval(function () {
        if (document.body) { clearInterval(iv); paint(); }
        else if (++n > 100) { clearInterval(iv); }
      }, 30);
    }
    if (document.readyState === "loading") { whenBody(); } else { paint(); }
    // 兜底：页面异常时不让骨架一直盖着（正常路径由页面首帧移除）
    setTimeout(function () {
      var el = document.getElementById("dlp-skel");
      if (el) { el.parentNode.removeChild(el); }
    }, 12000);
  } catch (e) {}
})();"##;

/// 弹窗骨架用的界面文案（跟随设置里的界面语言）。
fn skeleton_labels(app: &tauri::AppHandle) -> (&'static str, &'static str, &'static str, &'static str) {
    let en = crate::settings::read_settings_value(app, "ui_language")
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .map(|s| s == "en")
        .unwrap_or(false);
    if en {
        ("Link", "Status", "Size", "Preparing\u{2026}")
    } else {
        ("\u{94FE}\u{63A5}", "\u{72B6}\u{6001}", "\u{5927}\u{5C0F}", "\u{6B63}\u{5728}\u{51C6}\u{5907}\u{2026}")
    }
}

/// 弹窗首帧底色：读设置里的主题模式，避免深色主题下先闪一下白。
/// 判定与 ensure_popup_window 共用 popup_theme_dark（含 system 跟随）。
fn popup_bg(app: &tauri::AppHandle) -> tauri::window::Color {
    if popup_theme_dark(app) {
        tauri::window::Color(28, 30, 36, 255)
    } else {
        tauri::window::Color(255, 255, 255, 255)
    }
}

/// 弹窗应否按深色渲染：显式 dark/light 优先，"system" 或未设置时跟随系统。
fn popup_theme_dark(app: &tauri::AppHandle) -> bool {
    match crate::settings::read_settings_value(app, "theme-mode")
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .as_deref()
    {
        Some("dark") => true,
        Some("light") => false,
        _ => system_prefers_dark(),
    }
}

/// 当前 Unix 毫秒时间戳。
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 系统是否处于深色模式（HKCU\...\Themes\Personalize\AppsUseLightTheme == 0）。
/// 读不到（异常/非 Windows）按浅色处理。
#[cfg(windows)]
fn system_prefers_dark() -> bool {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ};
    use winreg::RegKey;
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(
            r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
            KEY_READ,
        )
        .and_then(|k| k.get_value::<u32, _>("AppsUseLightTheme"))
        .map(|v| v == 0)
        .unwrap_or(false)
}

#[cfg(not(windows))]
fn system_prefers_dark() -> bool {
    false
}

/// 弹窗加载耗时打点（真机验证用）：前端把「窗口创建 → 各阶段」的毫秒数回报，
/// 这里同时写普通日志与 %TEMP%/lunath-popup-timing.log，便于自动化脚本直接读取。
#[tauri::command]
pub fn accel_popup_timing(id: String, phase: String, ms: f64) {
    // 任何打点都代表 webview 已在执行脚本，解除白屏看门狗。
    PENDING.lock().unwrap().remove(&id);
    let at = now_ms();
    log::info!("[popup-timing] task={id} phase={phase} ms={ms:.1} at={at}");
    let path = std::env::temp_dir().join("lunath-popup-timing.log");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        use std::io::Write;
        // at 与 ms 一起写出：at-ms 即窗口创建时刻，可与提交下载的墙钟时间对齐
        let _ = writeln!(f, "{} {} {:.1} {}", id, phase, ms, at);
    }
}

/// 任务移除广播（弹窗页据此关闭自己）
pub fn emit_task_removed<R: tauri::Runtime>(app: &tauri::AppHandle<R>, id: &str) {
    let _ = app.emit("accel-task-removed", id);
}
