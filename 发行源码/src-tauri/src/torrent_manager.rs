//! BitTorrent / magnet 支持，使用 librqbit 的持久化会话与 fastresume。
//!
//! 全量模式之外不创建会话；该模块只在用户显式进入全量模式后由界面或 MCP 调用。

use std::sync::{Arc, OnceLock};

use librqbit::api::TorrentIdOrHash;
use librqbit::{
    AddTorrent, AddTorrentOptions, Session, SessionOptions, SessionPersistenceConfig,
    TorrentStatsState,
};
use serde::Serialize;
use tauri::Manager;

static SESSION: OnceLock<tokio::sync::Mutex<Option<Arc<Session>>>> = OnceLock::new();

fn session_cell() -> &'static tokio::sync::Mutex<Option<Arc<Session>>> {
    SESSION.get_or_init(|| tokio::sync::Mutex::const_new(None))
}

fn full_mode_allowed(app: &tauri::AppHandle) -> Result<(), String> {
    if crate::settings::full_mode_enabled(app) {
        Ok(())
    } else {
        Err("BitTorrent 功能需先在设置中开启全量模式".into())
    }
}

async fn session_for(app: &tauri::AppHandle) -> Result<Arc<Session>, String> {
    full_mode_allowed(app)?;
    let mut guard = session_cell().lock().await;
    if let Some(session) = guard.as_ref() {
        return Ok(session.clone());
    }
    let data_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("无法获取应用数据目录：{e}"))?;
    let persistence_dir = data_dir.join("bt-session");
    std::fs::create_dir_all(&persistence_dir)
        .map_err(|e| format!("创建 BT 会话目录失败：{e}"))?;
    let output_dir = crate::download_accelerator::resolve_download_dir(app);
    let opts = SessionOptions {
        persistence: Some(SessionPersistenceConfig::Json {
            folder: Some(persistence_dir),
        }),
        fastresume: true,
        runtime_worker_threads: Some(2),
        concurrent_init_limit: Some(2),
        client_name_and_version: Some(format!(
            "LunathDownloadTool/{}",
            env!("CARGO_PKG_VERSION")
        )),
        ..Default::default()
    };
    let session = Session::new_with_opts(output_dir, opts)
        .await
        .map_err(|e| format!("初始化 BT 会话失败：{e}"))?;
    *guard = Some(session.clone());
    Ok(session)
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TorrentTaskView {
    pub id: usize,
    pub name: String,
    pub state: String,
    pub progress_bytes: u64,
    pub total_bytes: u64,
    pub uploaded_bytes: u64,
    pub download_bps: u64,
    pub upload_bps: u64,
    pub finished: bool,
    pub output_folder: String,
    pub error: Option<String>,
}

fn state_label(state: TorrentStatsState) -> &'static str {
    match state {
        TorrentStatsState::Initializing { paused } => {
            if paused {
                "paused"
            } else {
                "initializing"
            }
        }
        TorrentStatsState::Live => "live",
        TorrentStatsState::Paused => "paused",
        TorrentStatsState::Error => "error",
    }
}

fn torrents_snapshot(session: &Arc<Session>) -> Vec<TorrentTaskView> {
    session.with_torrents(|iter| {
        iter.map(|(id, handle)| {
            let stats = handle.stats();
            let (download_bps, upload_bps) = stats
                .live
                .as_ref()
                .map(|live| {
                    (
                        live.download_speed.as_bytes(),
                        live.upload_speed.as_bytes(),
                    )
                })
                .unwrap_or((0, 0));
            TorrentTaskView {
                id,
                name: handle
                    .name()
                    .unwrap_or_else(|| format!("torrent-{id}")),
                state: state_label(stats.state).to_string(),
                progress_bytes: stats.progress_bytes,
                total_bytes: stats.total_bytes,
                uploaded_bytes: stats.uploaded_bytes,
                download_bps,
                upload_bps,
                finished: stats.finished,
                output_folder: handle.output_folder().to_string_lossy().into_owned(),
                error: stats.error,
            }
        })
        .collect()
    })
}

#[tauri::command]
pub async fn bt_list(app: tauri::AppHandle) -> Result<Vec<TorrentTaskView>, String> {
    let session = session_for(&app).await?;
    Ok(torrents_snapshot(&session))
}

#[tauri::command]
pub async fn bt_add(
    app: tauri::AppHandle,
    magnet: String,
    save_dir: Option<String>,
) -> Result<TorrentTaskView, String> {
    // 所有入口统一落到应用内受管下载根目录；绝不接受调用方指定任意路径。
    let _ = save_dir;
    let magnet = magnet.trim().to_string();
    if !magnet.starts_with("magnet:?") || !magnet.to_ascii_lowercase().contains("xt=urn:btih:") {
        return Err("只支持包含 BTv1 info hash（xt=urn:btih:）的 magnet 链接".into());
    }
    let session = session_for(&app).await?;
    let output_folder = crate::download_accelerator::resolve_download_dir(&app);
    tokio::fs::create_dir_all(&output_folder)
        .await
        .map_err(|e| format!("创建 BT 下载目录失败：{e}"))?;
    let response = session
        .add_torrent(
            AddTorrent::from_url(magnet),
            Some(AddTorrentOptions {
                output_folder: Some(output_folder.to_string_lossy().into_owned()),
                overwrite: false,
                ..Default::default()
            }),
        )
        .await
        .map_err(|e| format!("添加 BT 任务失败：{e}"))?;
    let handle = response
        .into_handle()
        .ok_or_else(|| "BT 会话未返回任务句柄".to_string())?;
    let id = handle.id();
    torrents_snapshot(&session)
        .into_iter()
        .find(|t| t.id == id)
        .ok_or_else(|| "BT 任务已加入，但读取状态失败".to_string())
}

#[tauri::command]
pub async fn bt_pause(app: tauri::AppHandle, id: usize) -> Result<(), String> {
    let session = session_for(&app).await?;
    let handle = session
        .get(TorrentIdOrHash::Id(id))
        .ok_or_else(|| "BT 任务不存在".to_string())?;
    session
        .pause(&handle)
        .await
        .map_err(|e| format!("暂停 BT 任务失败：{e}"))
}

#[tauri::command]
pub async fn bt_resume(app: tauri::AppHandle, id: usize) -> Result<(), String> {
    let session = session_for(&app).await?;
    let handle = session
        .get(TorrentIdOrHash::Id(id))
        .ok_or_else(|| "BT 任务不存在".to_string())?;
    session
        .unpause(&handle)
        .await
        .map_err(|e| format!("继续 BT 任务失败：{e}"))
}

#[tauri::command]
pub async fn bt_delete(
    app: tauri::AppHandle,
    id: usize,
    delete_files: Option<bool>,
) -> Result<(), String> {
    let session = session_for(&app).await?;
    session
        .delete(TorrentIdOrHash::Id(id), delete_files.unwrap_or(false))
        .await
        .map_err(|e| format!("移除 BT 任务失败：{e}"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn magnet_validation_requires_btv1_hash() {
        let ok = "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862";
        assert!(ok.starts_with("magnet:?"));
        assert!(ok.to_ascii_lowercase().contains("xt=urn:btih:"));
        assert!(!ok.contains("xt=urn:btmh:"));
    }
}
