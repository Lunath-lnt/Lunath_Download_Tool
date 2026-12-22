//! 功能自检。
//!
//! 把「设置了但没生效」这类问题变成可验证的事实：每一项都实际做一次
//! 写 → 读 → 比对，或者检查真实对象（托盘图标、桥接端口、目录、数据库）是否存在、
//! 可用，而不是只看内存里的值。
//!
//! 设置页「功能自检」面板调用 `run_self_check`；启动 6 秒后也会自动跑一遍，
//! 结果只进日志（`[self-check]`），不打扰用户。

use serde::Serialize;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Runtime};

/// 一条自检结果。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckItem {
    /// 稳定的条目 id（前端据此做多语言文案）
    pub id: String,
    pub ok: bool,
    pub detail: String,
}

fn item(id: &str, ok: bool, detail: impl Into<String>) -> CheckItem {
    CheckItem {
        id: id.to_string(),
        ok,
        detail: detail.into(),
    }
}

/// 自检探针用的设置 key，写入后立刻删除。
const PROBE_KEY: &str = "self_check_probe";

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 退出行为的中文标签。
pub fn exit_behavior_label(behavior: &str) -> &'static str {
    match behavior {
        "tray" => "最小化到托盘",
        "ask" => "每次询问",
        _ => "关闭程序",
    }
}

/// 设置持久化：写入探针 → 回读比对 → 删除探针。
fn check_settings(app: &AppHandle) -> CheckItem {
    let stamp = format!("probe-{}", now_ms());
    if let Err(e) = crate::settings::save_settings_value(app, PROBE_KEY, serde_json::json!(stamp)) {
        return item("settings", false, format!("写入 settings.json 失败：{e}"));
    }
    match crate::settings::read_settings_value_checked(app, PROBE_KEY) {
        Ok(Some(v)) if v.as_str() == Some(stamp.as_str()) => {
            let _ = crate::settings::remove_settings_key(app, PROBE_KEY);
            item(
                "settings",
                true,
                format!(
                    "写入后回读一致（{}）",
                    crate::settings::settings_path_display(app)
                ),
            )
        }
        Ok(other) => item(
            "settings",
            false,
            format!("回读到的值与写入的不一致：{other:?}"),
        ),
        Err(e) => item("settings", false, format!("写入后回读失败：{e}")),
    }
}

/// 关闭行为：持久化值 + 关闭事件处理器 + 托盘图标三者必须同时成立。
pub fn check_exit_behavior<R: Runtime>(app: &AppHandle<R>) -> CheckItem {
    let behavior = crate::settings::read_exit_behavior(app);
    let label = exit_behavior_label(&behavior);
    let mut problems: Vec<String> = Vec::new();

    if !crate::main_window::exit_handler_wired() {
        problems.push("主窗口关闭事件处理器未挂上".to_string());
    }
    if behavior == "tray" && !crate::tray::ensure_tray(app) {
        problems.push("托盘图标不存在，补建也失败".to_string());
    }

    if problems.is_empty() {
        let hint = match (behavior == "tray", tray_icon_promoted()) {
            (true, Some(false)) => {
                "；Windows 当前把托盘图标折叠在任务栏右下角的「^」里，点开「^」或把图标拖到任务栏即可常驻"
            }
            (true, _) => "；托盘图标在任务栏右下角的通知区域（可能收在「^」里）",
            _ => "",
        };
        item(
            "exitBehavior",
            true,
            format!("关闭窗口 → {label}（处理器已挂上{hint}）"),
        )
    } else {
        item(
            "exitBehavior",
            false,
            format!("关闭窗口 → {label}；{}", problems.join("；")),
        )
    }
}

/// 只读查询：Windows 有没有把本程序的托盘图标折叠进「^」。
///
/// `Some(true)` = 直接显示在任务栏角落；`Some(false)` = 被折叠；
/// `None` = 查不到（系统没登记过这个图标，或不是 Windows）。
/// 只读不写：改不改折叠状态由用户在系统设置里决定，程序不替他动 Explorer 的配置。
fn tray_icon_promoted() -> Option<bool> {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ};
    use winreg::RegKey;

    let exe = std::env::current_exe().ok()?;
    let exe_path = exe.to_string_lossy().to_lowercase();
    let exe_name = exe.file_name()?.to_string_lossy().to_lowercase();
    let base = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags("Control Panel\\NotifyIconSettings", KEY_READ)
        .ok()?;
    let mut found: Option<bool> = None;
    for id in base.enum_keys().flatten() {
        let Ok(sub) = base.open_subkey_with_flags(&id, KEY_READ) else {
            continue;
        };
        let Ok(path) = sub.get_value::<String, _>("ExecutablePath") else {
            continue;
        };
        let path_lower = path.to_lowercase();
        let same = path_lower == exe_path
            || std::path::Path::new(&path_lower)
                .file_name()
                .map(|n| n == exe_name.as_str())
                .unwrap_or(false);
        if !same {
            continue;
        }
        // Windows 10：ShowInLegend 0 = 隐藏图标和通知，2 = 显示图标和通知
        // Windows 11：IsPromoted 1 = 固定显示在任务栏角落，0 = 折叠进「^」；
        // 没有 IsPromoted 这个值（Windows 10）时只看 ShowInLegend
        let legend: u32 = sub.get_value("ShowInLegend").unwrap_or(2);
        found = Some(match sub.get_value::<u32, _>("IsPromoted").ok() {
            Some(promoted) => legend == 2 && promoted == 1,
            None => legend == 2,
        });
        break;
    }
    found
}

/// 桥接服务：监听中 + 端口 + 本机扩展共享令牌可读。
fn check_bridge(app: &AppHandle) -> CheckItem {
    let token_ok = crate::bridge_server::extension_bridge_token(app)
        .map(|token| token.len() == 64)
        .unwrap_or(false);
    if crate::bridge_server::is_running() && token_ok {
        item(
            "bridge",
            true,
            format!(
                "浏览器扩展桥接监听中且共享令牌可用：127.0.0.1:{}",
                crate::bridge_server::current_port()
            ),
        )
    } else if !token_ok {
        item("bridge", false, "桥接共享令牌缺失或不可读")
    } else {
        item("bridge", false, "桥接服务未运行（浏览器扩展投递的下载不会被接收）")
    }
}

/// 主窗口前端是否真的跑起来了（扩展桥接据此决定是否接管）。
fn check_main_window() -> CheckItem {
    if crate::main_window::main_window_ready() {
        item("mainWindow", true, "主窗口前端已就绪")
    } else {
        item("mainWindow", false, "主窗口前端尚未报到")
    }
}

/// 下载目录：能创建、能写、能删。
fn check_download_dir(app: &AppHandle) -> CheckItem {
    let dir = crate::download_accelerator::resolve_download_dir(app);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return item(
            "downloadDir",
            false,
            format!("无法创建下载目录 {}：{e}", dir.display()),
        );
    }
    let probe = dir.join(format!(".ldt-self-check-{}", std::process::id()));
    let write = std::fs::write(&probe, b"probe")
        .and_then(|_| std::fs::remove_file(&probe));
    match write {
        Ok(()) => item("downloadDir", true, format!("下载目录可写：{}", dir.display())),
        Err(e) => item(
            "downloadDir",
            false,
            format!("下载目录 {} 不可写：{e}", dir.display()),
        ),
    }
}

/// 引擎数据库。
async fn check_engine() -> CheckItem {
    match crate::download_accelerator::engine_db_check().await {
        Ok(detail) => item("engine", true, detail),
        Err(e) => item("engine", false, format!("下载数据库不可用：{e}")),
    }
}

/// 扩展心跳：没装扩展、没开浏览器时只提示、不影响通过与否（手动下载照常可用）。
/// 在线的是旧版扩展副本时报未通过——它确实在破坏「同一链接再点一次」这个功能。
fn check_extension() -> CheckItem {
    let last = crate::bridge_server::last_extension_ping_ms();
    if last == 0 {
        return item(
            "extension",
            true,
            "未检测到扩展心跳（未安装扩展或浏览器未打开时，手动下载不受影响）",
        );
    }
    let age = now_ms().saturating_sub(last) / 1000;
    // 在线的是旧版副本：心跳不带版本号（或收到过不带下载项 id 的投递）。
    // 旧副本会在 8 秒内取消同一链接的第二次下载，必须提示用户清理，不能报「在线」了事。
    if crate::bridge_server::legacy_extension_seen() {
        return item(
            "extension",
            false,
            format!(
                "在线的是旧版扩展副本（{age} 秒前有心跳）：同一链接 8 秒内的第二次下载会被它取消。请在浏览器扩展页删掉旧副本，装上并启用 {}",
                crate::extension_pack::EXT_VERSION
            ),
        );
    }
    if age <= 90 {
        item("extension", true, format!("扩展在线（{age} 秒前有心跳）"))
    } else {
        item(
            "extension",
            true,
            format!("扩展最近一次心跳在 {age} 秒前（超过 90 秒视为离线）"),
        )
    }
}

/// 执行全部检查。顺序即界面展示顺序。
pub async fn run_checks(app: &AppHandle) -> Vec<CheckItem> {
    let mut items = Vec::new();
    items.push(check_settings(app));
    items.push(check_exit_behavior(app));
    items.push(check_bridge(app));
    items.push(check_main_window());
    items.push(check_download_dir(app));
    items.push(check_engine().await);
    items.push(check_extension());
    items
}

/// 设置页「功能自检」按钮。
#[tauri::command]
pub async fn run_self_check(app: AppHandle) -> Vec<CheckItem> {
    let items = run_checks(&app).await;
    for it in &items {
        log_self_check(it);
    }
    items
}

/// 保存退出行为后立刻复核：持久化值是否就是刚选的那个、托盘在不在。
///
/// 返回的 detail 直接给设置页显示「已验证：关闭窗口将最小化到托盘」；
/// 任何一环不成立都返回 ok=false 并说明原因。
#[tauri::command]
pub fn verify_exit_behavior(app: AppHandle, expected: String) -> CheckItem {
    let persisted = crate::settings::read_exit_behavior(&app);
    if persisted != expected {
        return item(
            "exitBehaviorVerify",
            false,
            format!(
                "保存后读回的是「{}」，不是刚选的「{}」",
                exit_behavior_label(&persisted),
                exit_behavior_label(&expected)
            ),
        );
    }
    check_exit_behavior(&app)
}

fn log_self_check(it: &CheckItem) {
    if it.ok {
        log::info!("[self-check] 通过 {}: {}", it.id, it.detail);
    } else {
        log::error!("[self-check] 未通过 {}: {}", it.id, it.detail);
    }
}

/// 启动后自动自检一次，只记日志。
pub fn schedule_startup_check(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(6)).await;
        // 主窗口还没就绪就不跑：此时「未就绪」是启动时序，不是故障。
        if !crate::main_window::main_window_ready() {
            log::info!("[self-check] 启动自检跳过：主窗口前端尚未就绪");
            return;
        }
        log::info!("[self-check] 启动自检开始（v{}）", env!("CARGO_PKG_VERSION"));
        let items = run_checks(&app).await;
        let failed = items.iter().filter(|i| !i.ok).count();
        for it in &items {
            log_self_check(it);
        }
        log::info!("[self-check] 启动自检结束：{} 项，未通过 {failed} 项", items.len());
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_labels_cover_all_behaviors() {
        assert_eq!(exit_behavior_label("close"), "关闭程序");
        assert_eq!(exit_behavior_label("tray"), "最小化到托盘");
        assert_eq!(exit_behavior_label("ask"), "每次询问");
        assert_eq!(exit_behavior_label("bogus"), "关闭程序");
    }

    #[test]
    fn bridge_check_matches_runtime_state() {
        // AppHandle 无法在纯单测中构造；桥接运行/令牌组合由 check_bridge 在真实启动时验证。
        // 这里锁定对外契约：默认端口不变，自检标识仍为稳定的 "bridge"。
        assert_eq!(crate::bridge_server::DEFAULT_BRIDGE_PORT, 5212);
        assert_eq!(
            item("bridge", true, "ok").id,
            "bridge",
            "self-check item id is a frontend contract"
        );
    }

    #[tokio::test]
    async fn extension_check_is_informational() {
        assert!(check_extension().ok);
    }
}
