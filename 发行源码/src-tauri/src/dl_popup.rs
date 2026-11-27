//! 下载进度展示窗口（NDM 式，独立窗口/任务）。
//!
//! 设计（v1.3.1 起，去掉窗口复用池的竞态）：
//! - 应用启动预建 **1 个** 隐藏的下载窗（只给第一个任务用），页面挂载完成后
//!   任务到来直接 show，窗口出现即有内容。
//! - 之后每个任务一个独立窗口；关闭即销毁，不再把窗口改派给别的任务。
//!   旧池化实现会因 reset/assign 竞态出现同任务 2~3 个窗、旧任务内容回灌、
//!   以及关窗时其他窗口白屏。
//! - 新窗在页面 ready 前保持隐藏（避免先闪一块纯白），ready 后由命令显示。
//!
//! 设置键（settings.json）：`accel_progress_mode` = "popup" | "off"。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{LazyLock, Mutex};
use tauri::Emitter;
use tauri::Manager;

/// 全项目窗口共用的 WebView2 启动参数（与 tauri.conf.json 逐字一致）。
///
/// v1.3.2 真机复查补上 `--disable-background-timer-throttling` 与
/// `IntensiveWakeUpThrottling`：预热窗是隐藏的，Chromium 会把隐藏页面的定时器
/// 压到 1 秒一次（隐藏满 5 分钟后压到 1 分钟一次）。实测 80ms 的任务轮询要
/// 约 1 秒才拿到任务，这既是「弹窗出得慢」的一半原因，也让窗口正好撞上
/// 「占位任务换成真实文件名」的换绑窗口（见 rebind_task）。
pub const WINDOW_BROWSER_ARGS: &str = "--disable-features=MediaSessionService,HardwareMediaKeyHandling,msWebOOUI,msPdfOOUI,msSmartScreenProtection,msEdgeAutofill,msEdgeShopping,msEdgeWallet,IntensiveWakeUpThrottling --autoplay-policy=no-user-gesture-required --disable-background-networking --disable-client-side-phishing-detection --disable-component-update --disable-default-apps --disable-backgrounding-occluded-windows --disable-renderer-backgrounding --disable-background-timer-throttling --disable-extensions --disable-sync";

/// 分配/换绑事件名：只发给对应 label 的那个窗口（emit_to），不广播。
/// v1.3.1 之前用全局广播，同期多窗时「最后一个任务」会串到所有窗口；
/// 定向发送没有这个问题，又不必等隐藏页面上被节流的轮询定时器。
pub const EVENT_ASSIGN: &str = "accel-popup-assign";

/// 把任务数据定向推给窗口自己的页面。页面没挂载完时推送会丢，页面的轮询兜底仍在。
fn push_assignment<R: tauri::Runtime>(app: &tauri::AppHandle<R>, label: &str, assignment: &PopupAssignment) {
    if let Err(e) = app.emit_to(label.to_string(), EVENT_ASSIGN, assignment.clone()) {
        log::debug!("[dl-popup] 推送任务数据到 {label} 失败（页面轮询会补上）: {e}");
    }
}

/// 级联窗口序号（位置错开）。
static POPUP_SEQ: AtomicU32 = AtomicU32::new(0);

/// 窗口 label → 待领取的任务数据（页面挂载时查询）。
static ASSIGN: LazyLock<Mutex<HashMap<String, PopupAssignment>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// 任务 id → 窗口 label（同一任务只开一个窗；空串 = 正在建窗）。
static TASK_LABEL: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// 任务 id → 弹窗 label 的只读快照，供任务栏进度聚合使用。
pub(crate) fn assigned_task_windows() -> Vec<(String, String)> {
    TASK_LABEL
        .lock()
        .unwrap()
        .iter()
        .map(|(task, label)| (task.clone(), label.clone()))
        .collect()
}

/// 已回报页面脚本就绪的窗口 label。
static READY: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

/// 预建但还没派任务的空闲窗口 label（一次性消费，不回收复用）。
static IDLE: LazyLock<Mutex<Vec<String>>> = LazyLock::new(|| Mutex::new(Vec::new()));

/// 正在后台补建空闲窗（避免并发补建出多个）。
static PREWARM_BUSY: AtomicBool = AtomicBool::new(false);

/// 每个窗口的置顶展示代次：每次 show 加一。旧的降层定时器发现代次已变就
/// 不再动手，避免「上一个任务遗留的 1 秒定时器」把刚弹出的新任务窗口降层。
static TOPMOST_GEN: LazyLock<Mutex<HashMap<String, u64>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// 弹窗首次出现的置顶保持时长。
///
/// 旧值 1 秒：从扩展投递的下载，点击发生在浏览器里，前台权限不在本进程，
/// `set_focus` 常被 Windows 的前台锁拒绝；窗口首帧 + 用户注意过来经常超过
/// 1 秒，定时器一到就降层，浏览器重新盖上来——表现就是「弹窗没有置顶」。
/// 3 秒足够覆盖首帧和用户视线转移，又不会长期占着最上层。
const POPUP_TOPMOST_HOLD_MS: u64 = 3000;

fn show_popup_in_foreground<R: tauri::Runtime>(app: &tauri::AppHandle<R>, label: &str) {
    let Some(win) = app.get_webview_window(label) else {
        return;
    };
    // 先置顶再显示：窗口第一帧就在 TOPMOST 层，避免 show 与 set_always_on_top
    // 之间那一帧先出现在普通层、被前台窗口压住。
    let _ = win.set_always_on_top(true);
    let _ = win.show();
    let _ = win.unminimize();
    // 不调用 set_focus：进度窗只负责“看得见”，不抢用户正在输入的焦点。
    // 旧实现本来就不抢焦点；视觉置顶由 TOPMOST 保证，前台锁拒绝 SetFocus
    // 也不影响这一层。
    let gen = {
        let mut map = TOPMOST_GEN.lock().unwrap();
        let g = map.entry(label.to_string()).or_insert(0);
        *g = g.wrapping_add(1);
        *g
    };
    let reset_app = app.clone();
    let reset_label = label.to_string();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(POPUP_TOPMOST_HOLD_MS));
        let current = TOPMOST_GEN.lock().unwrap().get(&reset_label).copied();
        if current != Some(gen) {
            return;
        }
        if let Some(win) = reset_app.get_webview_window(&reset_label) {
            let _ = win.set_always_on_top(false);
        }
        TOPMOST_GEN.lock().unwrap().remove(&reset_label);
    });
}

#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PopupAssignment {
    /// 这份任务数据属于哪个窗口。Tauri 2 里页面用 listen() 登记的监听属于「任意目标」，
    /// `emit_to(label, ..)` 仍会把事件送进所有弹窗页面（真机复现：两个窗口轮流显示
    /// 对方的任务）。页面按这个字段只认自己的那份。
    pub label: String,
    pub task_id: String,
    pub name: String,
    pub url: String,
    pub t0: i64,
    pub dark: bool,
    pub lang: String,
}

fn progress_mode(app: &tauri::AppHandle) -> String {
    match crate::settings::read_settings_value(app, "accel_progress_mode") {
        Some(serde_json::Value::String(s)) => match s.as_str() {
            "popup" | "off" => s.to_string(),
            _ => "popup".to_string(),
        },
        _ => "popup".to_string(),
    }
}

fn should_show_popup(app: &tauri::AppHandle) -> bool {
    progress_mode(app) == "popup"
}

/// 空闲窗目标数。连续点击（相隔几秒）1 个就够；浏览器「全部下载」或多文件同时
/// 投递时，第二个窗口不用等第一个补建完（实测现场建窗 400~600ms）。
///
/// v1.3.2 复查：常备 3 个。浏览器「链接全部下载」/批量投递时第 3 个任务
/// 不用再等现场建窗；隐藏窗共享同一个 WebView2 浏览器进程，多一个的常驻
/// 成本约几十 MB，比每次 1 秒的等待划算。
const IDLE_TARGET: usize = 3;

fn idle_count(app: &tauri::AppHandle) -> usize {
    let idle = IDLE.lock().unwrap().clone();
    idle.iter()
        .filter(|l| app.get_webview_window(l.as_str()).is_some())
        .count()
}

/// 保证手里始终有现成的空闲窗：不够就在后台补。
///
/// v1.3.1 只在启动时预热一次，第一个任务用掉之后，后面每个任务都要现场建
/// WebView2 窗口（实测 300~600ms），连着下几个文件时弹窗一个比一个慢。
/// v1.3.2 每取走一个空闲窗就补一个，连续任务的弹窗都能走「现成窗口」路径。
pub fn prewarm_pool(app: &tauri::AppHandle) {
    if !should_show_popup(app) {
        return;
    }
    if PREWARM_BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    if idle_count(app) >= IDLE_TARGET {
        PREWARM_BUSY.store(false, Ordering::SeqCst);
        return;
    }
    let warm_app = app.clone();
    std::thread::spawn(move || {
        // 窗口创建是阻塞调用（内部派发到主线程），放到独立线程，
        // 不占用下载任务的异步执行线程。
        while idle_count(&warm_app) < IDLE_TARGET {
            if let Err(e) = create_slot(&warm_app, true) {
                log::warn!("[dl-popup] 预热窗口失败（下载时会按需创建）: {e}");
                break;
            }
        }
        PREWARM_BUSY.store(false, Ordering::SeqCst);
    });
}

fn next_label() -> String {
    let idx = POPUP_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("dlpop-task-{idx}")
}

/// 建一个隐藏窗口；idle=true 时放入空闲列表供第一个任务直接使用。
fn create_slot(app: &tauri::AppHandle, idle: bool) -> Result<String, String> {
    use tauri::WebviewWindowBuilder;

    let label = next_label();
    let is_dark = popup_theme_dark(app);
    let is_en = ui_is_en(app);
    let query = format!(
        "popup.html?warm=1&theme={}&lang={}",
        if is_dark { "dark" } else { "light" },
        if is_en { "en" } else { "zh" }
    );

    let builder = WebviewWindowBuilder::new(app, &label, tauri::WebviewUrl::App(query.into()))
        .title("Lunath Download Tool")
        .inner_size(480.0, 352.0)
        .min_inner_size(460.0, 336.0)
        .decorations(false)
        .resizable(true)
        .maximizable(false)
        .skip_taskbar(false)
        .visible(false)
        .shadow(true)
        .background_color(popup_bg(app))
        .additional_browser_args(WINDOW_BROWSER_ARGS);

    let win = builder.build().map_err(|e| e.to_string())?;
    let destroyed_label = label.clone();
    win.on_window_event(move |event| {
        if matches!(event, tauri::WindowEvent::Destroyed) {
            forget_label(&destroyed_label);
        }
    });

    if idle {
        IDLE.lock().unwrap().push(label.clone());
    }

    // 白屏看门狗：8 秒内页面没回报 ready → 销毁（不展示白板）。
    let watchdog_app = app.clone();
    let watchdog_label = label.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(8));
        if READY.lock().unwrap().contains(&watchdog_label) {
            return;
        }
        // 窗口已被用户关闭/取消（hide + 后台 destroy）或已被回收：不再报警。
        if watchdog_app.get_webview_window(&watchdog_label).is_none() {
            return;
        }
        log::warn!("[dl-popup] 窗口 8s 未就绪，销毁: {watchdog_label}");
        if let Some(win) = watchdog_app.get_webview_window(&watchdog_label) {
            let _ = win.destroy();
        }
        forget_label(&watchdog_label);
    });

    let _ = win.hide();
    Ok(label)
}

/// 清理 label 的所有登记（窗口销毁时调用）。
fn forget_label(label: &str) {
    log::info!("[dl-popup] forget label={label}");
    ASSIGN.lock().unwrap().remove(label);
    READY.lock().unwrap().remove(label);
    TOPMOST_GEN.lock().unwrap().remove(label);
    IDLE.lock().unwrap().retain(|l| l != label);
    let mut map = TASK_LABEL.lock().unwrap();
    map.retain(|_, v| v != label);
}

/// 取一个空闲/新窗口；空闲列表里的窗口可能已被看门狗销毁，跳过。
fn take_window(app: &tauri::AppHandle) -> Result<String, String> {
    loop {
        let next = IDLE.lock().unwrap().pop();
        match next {
            Some(label) => {
                if app.get_webview_window(&label).is_some() {
                    return Ok(label);
                }
                forget_label(&label);
            }
            None => return create_slot(app, false),
        }
    }
}

/// 下载弹窗的位置：当前显示器正中央。
///
/// 旧实现按主窗口右上角 + 级联偏移摆，每个任务位置都不同，用户要求改成
/// 每次都在屏幕正中（多个任务同时下载就叠在同一处，由用户自己拖动）。
/// 用主窗口所在显示器；主窗口在托盘/隐藏时它仍然记得所在屏幕。
fn popup_position(app: &tauri::AppHandle) -> tauri::LogicalPosition<f64> {
    // 弹窗逻辑尺寸（与 WebviewWindowBuilder 的 inner_size 一致）。
    const POPUP_W: f64 = 480.0;
    const POPUP_H: f64 = 352.0;

    let main = app.get_webview_window("main");
    let scale = main
        .as_ref()
        .and_then(|w| w.scale_factor().ok())
        .unwrap_or(1.0);

    let monitor = main
        .as_ref()
        .and_then(|w| w.current_monitor().ok().flatten())
        .or_else(|| app.primary_monitor().ok().flatten());
    let Some(monitor) = monitor else {
        // 连显示器信息都拿不到（极少见）：退回一个安全的逻辑坐标。
        return tauri::LogicalPosition::new(160.0, 120.0);
    };

    let mp = monitor.position();
    let ms = monitor.size();
    let w = POPUP_W * scale;
    let h = POPUP_H * scale;
    let x = mp.x as f64 + ((ms.width as f64 - w) / 2.0).max(0.0);
    let y = mp.y as f64 + ((ms.height as f64 - h) / 2.0).max(0.0);
    tauri::LogicalPosition::new(x / scale, y / scale)
}

fn assign_task(
    app: &tauri::AppHandle,
    task_id: &str,
    file_name: &str,
    url: &str,
    require_alive: bool,
) -> Result<String, String> {
    // 从「宿主决定开窗」到「窗口真正 show」的耗时：池里有现成窗时应 <100ms，
    // 现场建窗时 0.9~1.2s。日志里分开记，便于判断弹窗慢在哪一段。
    let started = std::time::Instant::now();
    // 原子占位：同一任务并发 show 时只允许一个建窗。
    {
        let mut map = TASK_LABEL.lock().unwrap();
        match map.get(task_id).cloned() {
            Some(label) if !label.is_empty() => {
                drop(map);
                if app.get_webview_window(&label).is_some() {
                    show_popup_in_foreground(app, &label);
                }
                return Ok(label);
            }
            Some(_) => return Ok(String::new()),
            None => {
                map.insert(task_id.to_string(), String::new());
            }
        }
    }

    let label = match take_window(app) {
        Ok(l) => l,
        Err(e) => {
            let mut map = TASK_LABEL.lock().unwrap();
            if map.get(task_id).map(|v| v.is_empty()).unwrap_or(false) {
                map.remove(task_id);
            }
            return Err(e);
        }
    };
    // 补建空闲窗放到本次分配/show 之后（函数末尾）。旧顺序在 take_window 后立刻
    // 补建：WebView2 建窗是主线程阻塞调用，会把当前弹窗的 show 排在它后面，
    // 冷启动/池空时多等 0.5~1 秒——这正是“弹窗慢”的一部分。
    if require_alive && !crate::download_accelerator::task_alive(task_id) {
        if let Some(win) = app.get_webview_window(&label) {
            let _ = win.destroy();
        }
        forget_label(&label);
        prewarm_pool(app);
        let mut map = TASK_LABEL.lock().unwrap();
        if map.get(task_id).map(|v| v.is_empty()).unwrap_or(false) {
            map.remove(task_id);
        }
        return Ok(String::new());
    }

    let assignment = PopupAssignment {
        label: label.clone(),
        task_id: task_id.to_string(),
        name: file_name.to_string(),
        url: url.to_string(),
        t0: now_ms(),
        dark: popup_theme_dark(app),
        lang: if ui_is_en(app) { "en" } else { "zh" }.to_string(),
    };

    log::info!(
        "[dl-popup] assign label={} task={} t0={}",
        label,
        task_id,
        assignment.t0
    );
    TASK_LABEL
        .lock()
        .unwrap()
        .insert(task_id.to_string(), label.clone());
    ASSIGN.lock().unwrap().insert(label.clone(), assignment.clone());
    // 窗口一挂上任务，先把它的任务栏按钮切到对应状态（准备中/不确定）；
    // 第一帧进度到达后由 emit_snapshot 接管。
    crate::download_accelerator::sync_taskbar_progress(app);

    let win = app
        .get_webview_window(&label)
        .ok_or_else(|| format!("窗口 {label} 不存在"))?;
    let _ = win.set_title(file_name);
    // 位置：当前显示器正中。所有任务同一位置（用户要求，不再按序号级联）。
    let _ = win.set_position(popup_position(app));
    // 定向推送：页面立刻拿到任务，不必等下一次轮询（隐藏窗口的定时器可能被节流）。
    push_assignment(app, &label, &assignment);
    // 建窗/赋值期间任务被取消：立刻销毁，不给已取消任务留鬼窗。
    if require_alive && !crate::download_accelerator::task_alive(task_id) {
        let _ = win.destroy();
        forget_label(&label);
        prewarm_pool(app);
        let mut map = TASK_LABEL.lock().unwrap();
        map.remove(task_id);
        return Ok(String::new());
    }
    // 页面 ready 前保持隐藏；ready 命令会显示。
    if READY.lock().unwrap().contains(&label) {
        show_popup_in_foreground(app, &label);
        log::info!(
            "[dl-popup] shown label={} since_call_ms={} since_assign_ms={}",
            label,
            started.elapsed().as_millis(),
            now_ms() - assignment.t0
        );
    } else {
        log::info!(
            "[dl-popup] assigned(待页面 ready 后 show) label={} since_call_ms={}",
            label,
            started.elapsed().as_millis()
        );
    }
    // 不再全局广播 assign 事件：每个弹窗按自己的 label 领取任务（定向事件 + 轮询兜底），
    // 避免同期多窗时“最后一个任务”串到所有窗口（同任务名双窗的根因）。
    // 本次窗口已经 show（或交给 ready 回调 show），再把空闲池补回来。
    prewarm_pool(app);
    Ok(label)
}

pub fn show_task_popup(
    app: &tauri::AppHandle,
    task_id: &str,
    file_name: &str,
    url: &str,
    _source: &str,
) {
    if !should_show_popup(app) {
        return;
    }
    if let Err(e) = assign_task(app, task_id, file_name, url, true) {
        log::warn!("[dl-popup] 打开下载弹窗失败: {e}");
    }
}

/// 任务对应的弹窗 label（空串 = 正在建窗，None = 没开窗）。
/// 任务栏进度需要按任务找到自己的窗口，不能按全局「最后一个窗口」猜。
pub fn popup_label_for_task(task_id: &str) -> Option<String> {
    TASK_LABEL
        .lock()
        .unwrap()
        .get(task_id)
        .cloned()
        .filter(|l| !l.is_empty())
}

pub fn close_task_popup(app: &tauri::AppHandle, task_id: &str) {
    let label = TASK_LABEL.lock().unwrap().remove(task_id);
    log::info!("[dl-popup] close task={} label={:?}", task_id, label);
    if let Some(label) = label {
        if label.is_empty() {
            return;
        }
        close_label(app, &label, task_id);
    }
}

/// 按窗口 label 关闭下载弹窗：即时隐藏 + 后台销毁，并清掉它当前挂着的任务登记。
/// 调用前 `close_task_popup` 已把 `task_id` 从 TASK_LABEL 摘掉；这里再按 label 兜一遍，
/// 覆盖「按旧占位 id 找不到、窗口其实已换绑到新 id」的情况。
fn close_label(app: &tauri::AppHandle, label: &str, task_id: &str) {
    {
        let mut map = TASK_LABEL.lock().unwrap();
        map.retain(|_, v| v != label);
    }
    ASSIGN.lock().unwrap().remove(label);
    READY.lock().unwrap().remove(label);
    // 先 hide 再异步 destroy：WebView2 的销毁在 Windows 上可能阻塞数百毫秒
    // 到 1 秒（用户投诉“点取消后窗口 1 秒多才消失”）。hide 是即时的，
    // 先把窗口从屏幕上拿走，真正的资源回收放到后台线程，命令立刻返回。
    if let Some(win) = app.get_webview_window(label) {
        let _ = win.hide();
    }
    forget_label(label);
    let destroy_app = app.clone();
    let destroy_label = label.to_string();
    std::thread::spawn(move || {
        if let Some(win) = destroy_app.get_webview_window(&destroy_label) {
            let _ = win.destroy();
        }
    });
    log::info!("[dl-popup] 窗口已隐藏并转入后台销毁: {label} task={task_id}");
}

/// v1.3.1：探测结束拿到真实文件名后，把已开的弹窗从占位任务 id 重绑到新 id。
///
/// 只改登记（TASK_LABEL / PopupAssignment）与窗口标题，并把新的任务数据定向推给
/// 该窗口的页面；不 show、不新建窗口：用户关掉窗口后任务仍在后台跑，改名不能把
/// 窗口重新拉起来。
pub fn rebind_task(app: &tauri::AppHandle, old_task_id: &str, new_task_id: &str, new_task_name: &str) {
    if old_task_id == new_task_id {
        return;
    }
    let label = {
        let mut map = TASK_LABEL.lock().unwrap();
        match map.remove(old_task_id) {
            Some(label) => {
                map.insert(new_task_id.to_string(), label.clone());
                label
            }
            None => String::new(),
        }
    };
    if label.is_empty() {
        log::info!("[dl-popup] rebind {old_task_id} -> {new_task_id}: 无已开窗口，跳过");
        return;
    }
    let updated = {
        let mut assign = ASSIGN.lock().unwrap();
        assign.get_mut(&label).map(|a| {
            a.task_id = new_task_id.to_string();
            a.name = new_task_name.to_string();
            a.clone()
        })
    };
    if let Some(win) = app.get_webview_window(&label) {
        let _ = win.set_title(new_task_name);
    }
    // 立刻把新 id 推给页面。只靠页面轮询的话，页面可能先按旧 id 挂上任务屏，
    // 而旧 id 在任务表里已经不存在——旧实现在那一帧就把窗口藏掉了
    // （真机复现：同时投递两个任务，第二个任务的弹窗留在隐藏状态）。
    if let Some(assignment) = updated {
        push_assignment(app, &label, &assignment);
    }
    log::info!(
        "[dl-popup] rebind label={} task {} -> {} name={}",
        label,
        old_task_id,
        new_task_id,
        new_task_name
    );
}

/// 兼容旧调用（v1.3.0 的退出放行逻辑）；现在不拦截 CloseRequested。
pub fn allow_popup_close() {}

// ---------------------------------------------------------------------------
// Tauri 命令
// ---------------------------------------------------------------------------

#[tauri::command]
pub fn accel_popup_assignment(label: String) -> Option<PopupAssignment> {
    ASSIGN.lock().unwrap().get(&label).cloned()
}

#[tauri::command]
pub fn accel_popup_ready(app: tauri::AppHandle, label: String) {
    READY.lock().unwrap().insert(label.clone());
    let assignment = ASSIGN.lock().unwrap().get(&label).cloned();
    if let Some(assignment) = assignment {
        if app.get_webview_window(&label).is_some() {
            show_popup_in_foreground(&app, &label);
            log::info!(
                "[dl-popup] shown from ready label={} since_assign_ms={}",
                label,
                now_ms() - assignment.t0
            );
        }
    }
}

#[tauri::command]
pub fn accel_popup_open(app: tauri::AppHandle, id: String, file_name: String) -> Result<(), String> {
    if progress_mode(&app) == "off" {
        return Err("下载进度展示已设为「不展示」，请先在设置里开启".into());
    }
    assign_task(&app, &id, &file_name, "", false).map(|_| ())
}

/// 页面请求关闭自己的窗口。`id` 是页面当前认的任务 id，`label` 是窗口自己的 label。
///
/// 两者都给：任务已从占位 id 换绑到真实文件名时，按 id 查不到窗口（登记里已是新 id），
/// 旧实现这时什么都不做，窗口就留在屏幕上；有 label 就一定能关掉对应的那个窗。
#[tauri::command]
pub fn accel_popup_close(app: tauri::AppHandle, id: String, label: Option<String>) -> Result<(), String> {
    // 先按任务 id 关（常规路径）；再按窗口 label 兜底——窗口不复用，
    // 同一个 label 在整个生命周期里只属于这一次下载，按 label 关不会误伤别的任务。
    close_task_popup(&app, &id);
    if let Some(label) = label.filter(|l| !l.is_empty()) {
        if app.get_webview_window(&label).is_some() {
            close_label(&app, &label, &id);
        }
    }
    Ok(())
}

#[tauri::command]
pub fn accel_progress_mode_set(app: tauri::AppHandle, mode: String) -> Result<(), String> {
    if !matches!(mode.as_str(), "popup" | "off") {
        return Err(format!("未知模式: {}", mode));
    }
    crate::settings::save_settings_value(&app, "accel_progress_mode", serde_json::json!(mode))?;
    if mode == "popup" {
        prewarm_pool(&app);
    }
    Ok(())
}

#[tauri::command]
pub fn accel_popup_timing(id: String, phase: String, ms: f64) {
    // 只进应用日志。旧实现还往 %TEMP%\lunath-popup-timing.log 追加一行，
    // 那个文件没有任何清理机制，长期使用只增不减。
    let at = now_ms();
    log::info!("[popup-timing] task={id} phase={phase} ms={ms:.1} at={at}");
}

pub fn emit_task_removed(app: &tauri::AppHandle, id: &str) {
    let _ = app.emit("accel-task-removed", id);
    close_task_popup(app, id);
    // 任务已从注册表消失：主窗口与弹窗的任务栏进度立即按剩余任务重算，
    // 否则取消/移除后绿色进度条会停在最后一帧。
    crate::download_accelerator::sync_taskbar_progress(app);
}

fn ui_is_en(app: &tauri::AppHandle) -> bool {
    crate::settings::read_settings_value(app, "ui_language")
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .map(|s| s == "en")
        .unwrap_or(false)
}

pub(crate) fn popup_bg(app: &tauri::AppHandle) -> tauri::window::Color {
    if popup_theme_dark(app) {
        tauri::window::Color(28, 30, 36, 255)
    } else {
        tauri::window::Color(255, 255, 255, 255)
    }
}

pub(crate) fn popup_theme_dark(app: &tauri::AppHandle) -> bool {
    match crate::settings::read_settings_value(app, "theme-mode")
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .as_deref()
    {
        Some("dark") => true,
        Some("light") => false,
        _ => system_prefers_dark(),
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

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