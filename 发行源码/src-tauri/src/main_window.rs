//! 主窗口位置与尺寸持久化。
//!
//! 与设置项共用 settings.json 的 `main-window` 键（保留其它 key）：
//! 关闭/退出时保存位置与客户区尺寸，下次启动恢复。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tauri::{AppHandle, Emitter, Manager, Runtime};

/// 读取保存的主窗口位置（物理坐标）。
pub fn read_saved_position<R: Runtime>(app: &AppHandle<R>) -> Option<(i32, i32)> {
    let dir = app.path().app_data_dir().ok()?;
    let path = dir.join("settings.json");
    let content = std::fs::read_to_string(path).ok()?;
    let json: serde_json::Value = serde_json::from_str(&content).ok()?;
    let main = json.get("main-window")?;
    let x = main.get("position_x")?.as_i64()? as i32;
    let y = main.get("position_y")?.as_i64()? as i32;
    Some((x, y))
}

/// 读取保存的主窗口客户区尺寸（物理像素）；过小的记录视为损坏，忽略。
fn read_saved_size<R: Runtime>(app: &AppHandle<R>) -> Option<(u32, u32)> {
    let dir = app.path().app_data_dir().ok()?;
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("settings.json")).ok()?).ok()?;
    let main = json.get("main-window")?;
    let w = main.get("width")?.as_u64()? as u32;
    let h = main.get("height")?.as_u64()? as u32;
    if w < 400 || h < 300 {
        return None;
    }
    Some((w, h))
}

/// 将主窗口位置与客户区尺寸写入 settings.json 的 `main-window` 键。
pub fn persist_position<R: Runtime>(app: &AppHandle<R>, x: i32, y: i32, width: u32, height: u32) {
    let mut win = serde_json::Map::new();
    win.insert("position_x".to_string(), serde_json::json!(x));
    win.insert("position_y".to_string(), serde_json::json!(y));
    win.insert("width".to_string(), serde_json::json!(width));
    win.insert("height".to_string(), serde_json::json!(height));
    let mut patch = serde_json::Map::new();
    patch.insert("main-window".to_string(), serde_json::json!(win));
    // 与主设置共用写锁与 BOM 容忍解析，避免退出时全量覆盖用户刚改的配置。
    if let Err(e) = crate::settings::merge_settings_values(app, patch) {
        log::warn!("[main-window] 保存窗口位置失败: {e}");
    }
}

/// 判断物理坐标是否落在任一显示器区域内（含 10px 容差）。
pub fn is_on_any_monitor<R: Runtime>(app: &AppHandle<R>, pos: (i32, i32)) -> bool {
    let Some(monitors) = app.available_monitors().ok() else {
        return false;
    };
    monitors.iter().any(|m| {
        let r = m.position();
        let s = m.size();
        let x = pos.0;
        let y = pos.1;
        x + 10 >= r.x && x - 10 <= r.x + s.width as i32
            && y + 10 >= r.y && y - 10 <= r.y + s.height as i32
    })
}

/// 恢复主窗口位置：有保存记录且仍在屏幕内 → 恢复；否则居中到主显示器。
pub fn restore_position<R: Runtime>(app: &AppHandle<R>) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    if let Some(pos) = read_saved_position(app) {
        if is_on_any_monitor(app, pos) {
            let _ = window.set_position(tauri::Position::Physical(tauri::PhysicalPosition {
                x: pos.0,
                y: pos.1,
            }));
            log::info!("[main-window] restore saved position {:?}", pos);
            return;
        }
    }
    if let Some(monitor) = app.primary_monitor().ok().flatten() {
        let p = monitor.position();
        let s = monitor.size();
        if let Ok(ws) = window.outer_size() {
            let x = p.x + (s.width as i32 - ws.width as i32) / 2;
            let y = p.y + (s.height as i32 - ws.height as i32) / 2;
            let _ = window.set_position(tauri::Position::Physical(
                tauri::PhysicalPosition { x, y },
            ));
        }
    }
}

/// 保存主窗口当前位置：跳过最大化/最小化等异常状态。
pub fn save_current_position<R: Runtime>(app: &AppHandle<R>) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    if window.is_maximized().unwrap_or(false) || window.is_minimized().unwrap_or(false) {
        return;
    }
    let Some(pos) = window.outer_position().ok() else {
        return;
    };
    let size = window.inner_size().unwrap_or(tauri::PhysicalSize::new(1280, 860));
    persist_position(app, pos.x, pos.y, size.width, size.height);
}

/// 启动时恢复主窗口尺寸：用户手动调过的尺寸要记住，没有记录则用默认值。
pub fn restore_size<R: Runtime>(app: &AppHandle<R>) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let scale = window.scale_factor().unwrap_or(1.0);
    let min_w = (MIN_WINDOW_W * scale).round() as u32;
    let min_h = (MIN_WINDOW_H * scale).round() as u32;
    let (w, h) = match read_saved_size(app) {
        Some((w, h)) if w >= min_w && h >= min_h => (w, h),
        _ => (
            (FIX_WINDOW_W * scale).round() as u32,
            (FIX_WINDOW_H * scale).round() as u32,
        ),
    };
    let _ = window.set_size(tauri::PhysicalSize::new(w, h));
    log::info!("[main-window] size ensured: {w}x{h} physical (scale={scale})");
}

/// 主窗口最小客户区尺寸（逻辑像素）。
const MIN_WINDOW_W: f64 = 900.0;
const MIN_WINDOW_H: f64 = 600.0;
/// 主窗口默认客户区尺寸（逻辑像素，创建/纠正时乘缩放因子）。
const FIX_WINDOW_W: f64 = 1280.0;
const FIX_WINDOW_H: f64 = 860.0;

/// 尺寸兜底：可见主窗比声明的下限还小时强制纠正。
pub fn enforce_min_size<R: Runtime>(app: &AppHandle<R>) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    // 退出时窗口刚被藏掉会收到一次尺寸为 0 的 Resized 事件，对着隐藏窗口
    // 反复 set_size 没有意义，还会把下个进程的恢复尺寸搅乱。
    if !window.is_visible().unwrap_or(true) {
        return;
    }
    // v1.3.2：最小化状态下 Windows 报的是 197x33 这类标题栏尺寸，不是真实客户区。
    // 旧实现把它当「尺寸异常」去 set_size(1280x860)，用户把自己调好的窗口最小化
    // 再恢复，尺寸就被改掉了（日志里成对出现「主窗口尺寸异常 197x33」）。
    if window.is_minimized().unwrap_or(false) {
        return;
    }
    let scale = window.scale_factor().unwrap_or(1.0);
    match window.outer_size() {
        Ok(size) => {
            let min_w = (MIN_WINDOW_W * scale).round() as u32;
            let min_h = (MIN_WINDOW_H * scale).round() as u32;
            if size.width < min_w || size.height < min_h {
                log::warn!(
                    "[main-window] 主窗口尺寸异常 {}x{}（期望至少 {}x{}，scale={}），强制纠正",
                    size.width,
                    size.height,
                    min_w,
                    min_h,
                    scale
                );
                let scale = window.scale_factor().unwrap_or(1.0);
                let _ = window.set_size(tauri::PhysicalSize::new(
                    (FIX_WINDOW_W * scale).round() as u32,
                    (FIX_WINDOW_H * scale).round() as u32,
                ));
            }
        }
        Err(e) => log::warn!("[main-window] 读取主窗口尺寸失败: {e}"),
    }
}

/// 「每次询问」的一次性序号：用户选择 / 超时兜底都要让旧序号失效，
/// 否则连续点两次关闭会留下一个过期的兜底定时器把窗口藏掉。
static EXIT_ASK_GEN: AtomicU64 = AtomicU64::new(0);

/// 询问一次「关闭程序还是最小化到托盘」。
///
/// 只有「每次询问」模式会走这里；设置为「最小化到托盘」时直接藏窗口，
/// 不再弹首次说明框（旧实现把说明做成询问框，用户每次关闭都看到它，
/// 表现成「设置了托盘仍每次询问」）。
///
/// 前端监听 `ldt:ask-exit` 弹询问框，用户点完调用 `resolve_exit_choice`（带回本次
/// 询问的序号）。
/// 8 秒没人应答（例如前端崩了、用户没理）就按最小化到托盘处理：窗口一定关得掉，
/// 进程也一定不会变成叫不回来的后台幽灵。超时后会发 `ldt:exit-ask-closed` 让
/// 前端把对话框收起，并作废这次序号——之后再点到的旧对话框不会被当成有效回答。
pub fn request_exit_choice<R: Runtime>(app: &AppHandle<R>) {
    let generation = EXIT_ASK_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    if app
        .emit(
            "ldt:ask-exit",
            serde_json::json!({ "mode": "ask", "gen": generation }),
        )
        .is_err()
    {
        log::warn!("[exit] 询问事件发不出去，按最小化到托盘处理");
        crate::tray::hide_main(app);
        return;
    }
    let app2 = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(EXIT_ASK_TIMEOUT_SECS)).await;
        if EXIT_ASK_GEN.load(Ordering::SeqCst) == generation {
            log::info!("[exit] 询问超时无人应答，按最小化到托盘处理");
            // 作废这次序号：迟到的回答一律按过期处理
            EXIT_ASK_GEN.fetch_add(1, Ordering::SeqCst);
            crate::tray::hide_main(&app2);
            let _ = app2.emit("ldt:exit-ask-closed", ());
        }
    });
}

/// 「每次询问」等多久没人答就按最小化到托盘收尾（前端同值）。
pub const EXIT_ASK_TIMEOUT_SECS: u64 = 8;

#[derive(Debug, PartialEq, Eq)]
enum ExitChoice {
    Close,
    Tray,
    Cancel,
}

fn parse_exit_choice(action: &str) -> Option<ExitChoice> {
    match action {
        "close" => Some(ExitChoice::Close),
        "tray" => Some(ExitChoice::Tray),
        "cancel" => Some(ExitChoice::Cancel),
        _ => None,
    }
}

/// 前端回答「每次询问」的结果；取消只撤销超时兜底，不改变窗口状态。
///
/// `gen` 是询问时发下去的序号：与当前序号不一致说明这次询问已经被超时收尾
/// 或被更新的一次询问取代，回答直接忽略。
#[tauri::command]
pub fn resolve_exit_choice(app: AppHandle, action: String, gen: Option<u64>) {
    let Some(choice) = parse_exit_choice(&action) else {
        log::error!("[exit] 未知关闭动作: {action}");
        return;
    };
    if let Some(gen) = gen {
        if gen != EXIT_ASK_GEN.load(Ordering::SeqCst) {
            log::info!("[exit] 忽略过期询问的回答: action={action} gen={gen}");
            return;
        }
    }
    // 让可能存在的超时兜底失效
    EXIT_ASK_GEN.fetch_add(1, Ordering::SeqCst);
    match choice {
        ExitChoice::Close => {
            log::info!("[exit] 用户选择关闭程序");
            begin_exit(&app);
        }
        ExitChoice::Tray => {
            log::info!("[exit] 用户选择最小化到托盘");
            if !crate::tray::ensure_tray(&app) {
                log::error!("[exit] 托盘图标不可用，窗口保持打开（未最小化到托盘）");
                let _ = app.emit("ldt:tray-unavailable", ());
                return;
            }
            crate::tray::hide_main(&app);
        }
        ExitChoice::Cancel => log::info!("[exit] 用户取消关闭"),
    }
}

/// 各 DPI 档位的图标（与 icon.ico 同一母版，按目标像素直接渲染，无二次缩放）。
const ICON_SETS: &[(u32, &[u8])] = &[
    (16, include_bytes!("../icons/16x16.png")),
    (20, include_bytes!("../icons/20x20.png")),
    (24, include_bytes!("../icons/24x24.png")),
    (28, include_bytes!("../icons/28x28.png")),
    (32, include_bytes!("../icons/32x32.png")),
    (36, include_bytes!("../icons/36x36.png")),
    (40, include_bytes!("../icons/40x40.png")),
    (48, include_bytes!("../icons/48x48.png")),
    (56, include_bytes!("../icons/56x56.png")),
    (64, include_bytes!("../icons/64x64.png")),
    (96, include_bytes!("../icons/96x96.png")),
    (128, include_bytes!("../icons/128x128.png")),
    (256, include_bytes!("../icons/256x256.png")),
];

/// 按当前缩放挑最接近的物理像素档，返回 PNG 字节。
pub fn dpi_icon_bytes(scale: f64) -> &'static [u8] {
    let target = (16.0 * scale).round().max(16.0) as i64;
    ICON_SETS
        .iter()
        .min_by_key(|(s, _)| (*s as i64 - target).abs())
        .map(|(_, b)| *b)
        .unwrap_or(ICON_SETS[0].1)
}

/// 显式设置窗口图标：Windows 任务栏按钮用的是窗口图标，
/// 默认给 32px 位图再让系统缩到 16/20/24 会糊；这里按 DPI 直接给精确尺寸。
pub fn apply_dpi_window_icon<R: Runtime>(app: &AppHandle<R>) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let scale = window.scale_factor().unwrap_or(1.0);
    if let Ok(img) = tauri::image::Image::from_bytes(dpi_icon_bytes(scale)) {
        let _ = window.set_icon(img);
        log::info!("[main-window] icon set for scale {scale:.2}");
    }
}

/// 立即隐藏所有 WebView 窗口。退出前先藏，避免清理期间窗口还挂在屏幕上。
pub fn hide_all_windows<R: Runtime>(app: &AppHandle<R>) {
    for (label, window) in app.webview_windows() {
        if let Err(e) = window.hide() {
            log::warn!("[exit] 隐藏窗口 {label} 失败: {e}");
        }
    }
}

/// 统一退出路径：先把窗口藏掉（用户看到的是瞬间关闭），再让 Tauri 正常退出；
/// 实测 Windows 上 app.exit(0) 卡在 WebView2 销毁/清理会耗 4.5 秒以上、甚至
/// 永久不返回（隐藏后进程仍在后台挂着，再启动会被单实例转发到一个没有窗口的
/// 僵尸进程），所以 1.5 秒还没退出就直接强制结束进程兜底。
pub fn begin_exit<R: Runtime>(app: &AppHandle<R>) {
    log::info!("[exit] 开始退出：隐藏窗口 → app.exit(0)，1.5 秒未返回则强制结束");
    hide_all_windows(app);
    // 托盘图标先摘掉：清理最长可能拖 1.5 秒，留着一个点不动的图标会让用户
    // 以为「点了退出没反应」又去点第二次。
    let _ = app.remove_tray_by_id(crate::tray::TRAY_ID);
    crate::dl_popup::allow_popup_close();
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(30));
        let app_for_exit = app.clone();
        // 清理放到独立线程调用，避免阻塞做兜底计时的这个线程
        std::thread::spawn(move || app_for_exit.exit(0));
        std::thread::sleep(std::time::Duration::from_millis(1500));
        log::warn!("[exit] 清理超时（app.exit 未返回），强制结束进程");
        std::process::exit(0);
    });
}

/// 关闭事件处理器是否已经挂上（功能自检用：没挂上 = 关闭行为设置全部失效）。
static EXIT_HANDLER_WIRED: AtomicBool = AtomicBool::new(false);

/// 关闭事件处理器是否已挂上。
pub fn exit_handler_wired() -> bool {
    EXIT_HANDLER_WIRED.load(Ordering::SeqCst)
}

/// 主窗口接线：关闭 → 按设置的退出行为处理（关闭程序 / 最小化到托盘 / 每次询问）；
/// 尺寸变化 → 纠正下限；DPI 变化 → 换对应尺寸图标。
pub fn wire_main_window<R: Runtime>(app: &AppHandle<R>) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let win = window.clone();
    window.on_window_event(move |event| match event {
        tauri::WindowEvent::CloseRequested { api, .. } => {
            save_current_position(win.app_handle());
            api.prevent_close();
            match crate::settings::read_exit_behavior(win.app_handle()).as_str() {
                "tray" => {
                    log::info!("[exit] 退出行为=最小化到托盘");
                    // v1.3.2：藏窗口前确认托盘图标真的在。没有托盘还把窗口藏掉，
                    // 进程就成了叫不回来的后台幽灵——用户只能去任务管理器结束它，
                    // 看起来就是「设置了托盘，关掉还是等于退出」。托盘建不出来时
                    // 窗口保持可见，并把原因写进日志和自检结果。
                    if !crate::tray::ensure_tray(win.app_handle()) {
                        log::error!("[exit] 托盘图标不可用，窗口保持打开（未最小化到托盘）");
                        let _ = win.app_handle().emit("ldt:tray-unavailable", ());
                        return;
                    }
                    // v1.3.2 修订：托盘模式直接藏窗口，不再弹「首次说明」框。
                    // 旧说明框长得像询问框，用户每次关闭都以为设置没生效；
                    // 托盘图标的位置写在设置页和使用说明里。
                    crate::tray::hide_main(win.app_handle());
                    log::info!("[exit] 窗口已隐藏到托盘，进程继续运行（托盘图标在任务栏右下角）");
                }
                "ask" => request_exit_choice(win.app_handle()),
                _ => {
                    // 实测：在窗口事件回调里直接 exit(0)，WebView2 销毁 + Tauri
                    // 清理要 4.5 秒左右，窗口一直留在屏幕上，用户看到的就是
                    // 「点了叉半天不关」。这里先把所有窗口藏掉（视觉上立即关闭），
                    // 退出交给后台线程，事件循环可以立刻回去处理清理。
                    log::info!("[exit] 退出行为=关闭程序");
                    begin_exit(win.app_handle());
                }
            }
        }
        tauri::WindowEvent::Resized(_) => {
            enforce_min_size(win.app_handle());
        }
        tauri::WindowEvent::ScaleFactorChanged { .. } => {
            apply_dpi_window_icon(win.app_handle());
        }
        _ => {}
    });
    EXIT_HANDLER_WIRED.store(true, Ordering::SeqCst);
    enforce_min_size(app);
    restore_size(app);
    // 位置恢复必须在尺寸之后：窗口尺寸还是 0 时 set_position 会被 Windows 忽略
    restore_position(app);
    apply_dpi_window_icon(app);
}

/// 启动时把窗口放到一个**确定可见**的位置与尺寸。
///
/// 实测坑（2026-11-16）：tauri.conf 里 visible:false + decorations:false 的窗口，
/// 在 Windows 上首次创建时可能拿到 0×0 的客户区，UIA 读到的位置是 Infinity、
/// rect 是 18×18 —— 表现为"程序启动了但窗口看不见/点不到"。
/// 根因是 Tauri 的 minWidth/minHeight 只约束用户拖动时的下限，
/// 不保证初始尺寸；visible:false 时窗口还没被 show 过。
///
/// 这里显式 set_size + 居中，把窗口拉到确定可见的位置。
pub fn ensure_visible_geometry<R: Runtime>(app: &AppHandle<R>) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    // 尺寸异常（0 或远小于下限）才纠正，正常尺寸不动，避免每次启动都跳位置
    let need_fix = match window.outer_size() {
        Ok(size) => {
            let scale = window.scale_factor().unwrap_or(1.0);
            let min_w = (MIN_WINDOW_W * scale).round() as u32;
            let min_h = (MIN_WINDOW_H * scale).round() as u32;
            size.width < min_w || size.height < min_h
        }
        Err(_) => true,
    };
    if need_fix {
        let scale = window.scale_factor().unwrap_or(1.0);
        let w = (FIX_WINDOW_W.round() as f64 * scale) as u32;
        let h = (FIX_WINDOW_H.round() as f64 * scale) as u32;
        let _ = window.set_size(tauri::PhysicalSize::new(w, h));
        log::info!("[main-window] 初始几何异常，已纠正为 {w}x{h} physical");
    }
    // 位置无效（Windows 给出 Infinity/Infinity）时强制居中
    let pos_invalid = match window.outer_position() {
        Ok(p) => p.x == i32::MIN || p.y == i32::MIN || p.x.abs() > 100_000 || p.y.abs() > 100_000,
        Err(_) => true,
    };
    if pos_invalid {
        if let Ok(monitor) = window.primary_monitor() {
            if let Some(monitor) = monitor {
                let mp = monitor.position();
                let ms = monitor.size();
                if let Ok(ws) = window.outer_size() {
                    let x = mp.x + (ms.width as i32 - ws.width as i32) / 2;
                    let y = mp.y + (ms.height as i32 - ws.height as i32) / 2;
                    let _ = window.set_position(tauri::Position::Physical(tauri::PhysicalPosition {
                        x,
                        y,
                    }));
                    log::info!("[main-window] 初始位置无效，已居中到 {x},{y}");
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// v1.3.1：主窗口「空壳」自检
// ---------------------------------------------------------------------------

/// 主窗口前端是否真的跑起来了。
///
/// Tauri 在 webview 创建失败时**不会**让 get_webview_window 返回 None：窗口对象
/// 照样存在，只是里面没有内核，eval/invoke 全部石沉大海。实测（0x800736B1）里进程
/// 就带着这样一个空壳窗口常驻托盘：托盘有图标、点不开、设置页进不去，浏览器扩展
/// 把下载交过来却永远拿不到弹窗。这里让前端挂载完主动报到一次作为「真的能用」的证据。
static MAIN_WINDOW_READY: AtomicBool = AtomicBool::new(false);

/// 主窗口是否真的能用了（扩展桥接用它决定要不要接管下载）。
pub fn main_window_ready() -> bool {
    MAIN_WINDOW_READY.load(Ordering::SeqCst)
}

/// 前端挂载完成后调用一次（见 src/main.tsx）。
#[tauri::command]
pub fn window_ready() {
    MAIN_WINDOW_READY.store(true, Ordering::SeqCst);
    log::info!("[BOOT] 主窗口前端已就绪");
}

/// 主窗口就绪看门狗：15 秒内前端没报到，说明窗口是空壳，说明原因后退出。
///
/// 不退出的话，桥接服务会继续监听并被扩展当成可用桌面端：扩展取消浏览器原生下载、
/// 桌面端又弹不出窗口，用户看到的就是「点了下载没反应、等很久也没有文件」。
pub fn supervise_main_window(app: AppHandle) {
    std::thread::spawn(move || {
        for _ in 0..150 {
            if MAIN_WINDOW_READY.load(Ordering::SeqCst) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
            if app.get_webview_window(crate::APP_LABEL).is_none() {
                // 窗口对象都没建出来：由 setup 开头的同步检查负责提示，这里不重复弹框。
                return;
            }
        }
        if MAIN_WINDOW_READY.load(Ordering::SeqCst) {
            return;
        }
        report_missing_webview();
        // 先摘掉托盘图标：进程已经不可能再把界面拉起来，留一个点不动的图标只会
        // 让用户以为程序还在跑。
        let _ = app.remove_tray_by_id(crate::tray::TRAY_ID);
        // 实测：WebView2 创建失败后事件循环卡在 wry 内部，app.exit(1) 迟迟不生效
        // （进程带着托盘图标又活了 60 秒以上）。这里直接结束进程，宁可跳过退出清理，
        // 也不要把一个点不动的托盘图标留给用户。
        app.exit(1);
        std::thread::sleep(std::time::Duration::from_millis(800));
        std::process::exit(1);
    });
}

/// WebView2 运行时损坏、主窗口创建失败时的兜底提示。
///
/// 这条路径上不能依赖任何前端/WebView：只用 Win32 MessageBox 把原因说清楚，
/// 然后由调用方退出进程。静默启动（开机自启）不弹框，只写日志，避免打扰。
pub fn report_missing_webview() {
    log::error!(
        "[BOOT] 主窗口创建失败：WebView2 运行时不可用。常见原因：Application\\<版本>\\<版本>.manifest 缺失（错误 0x800736B1）。本进程即将退出，浏览器下载将回退为原生下载。"
    );
    if crate::settings::is_silent_mode() {
        return;
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            MessageBoxW, MB_ICONERROR, MB_OK, MB_SETFOREGROUND,
        };
        let text: Vec<u16> =
            "Lunath Download Tool 无法创建界面。\n\n原因：本机 Microsoft Edge WebView2 运行时损坏（缺少版本清单文件，错误 0x800736B1）。\n\n修复：到 https://developer.microsoft.com/microsoft-edge/webview2/ 重新安装 Evergreen Standalone Installer，装好后重新启动本程序。\n\n本程序现在退出；这期间浏览器下载会自动回退为浏览器原生下载。"
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
        let title: Vec<u16> = "Lunath Download Tool"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                text.as_ptr(),
                title.as_ptr(),
                MB_OK | MB_ICONERROR | MB_SETFOREGROUND,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_choice_distinguishes_cancel_from_close() {
        assert_eq!(parse_exit_choice("close"), Some(ExitChoice::Close));
        assert_eq!(parse_exit_choice("tray"), Some(ExitChoice::Tray));
        assert_eq!(parse_exit_choice("cancel"), Some(ExitChoice::Cancel));
        assert_eq!(parse_exit_choice(""), None);
    }
}
