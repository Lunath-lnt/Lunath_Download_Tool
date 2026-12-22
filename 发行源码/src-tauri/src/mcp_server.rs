//! MCP Streamable HTTP 端点（JSON-RPC 2.0）。
//!
//! 仅在全量模式开启且携带本机 MCP Bearer 令牌时可访问。工具调用直接复用
//! 桌面端现有下载、队列与 BT 管理入口，不绕过参数校验。

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Map, Value};
use std::net::IpAddr;

use crate::bridge_server::BridgeState;

fn rpc_ok(id: Value, result: Value) -> Response {
    Json(json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    }))
    .into_response()
}

fn rpc_error(id: Value, code: i64, message: &str) -> Response {
    Json(json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message }
    }))
    .into_response()
}

fn tool_result(value: Result<Value, String>, id: Value) -> Response {
    match value {
        Ok(value) => rpc_ok(
            id,
            json!({
                "content": [{
                    "type": "text",
                    "text": serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".into())
                }],
                "isError": false
            }),
        ),
        Err(e) => rpc_ok(
            id,
            json!({
                "content": [{ "type": "text", "text": e }],
                "isError": true
            }),
        ),
    }
}

fn arg_str<'a>(args: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str).map(str::trim)
}

fn required_arg_str<'a>(args: &'a Map<String, Value>, key: &str) -> Result<&'a str, String> {
    arg_str(args, key)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| format!("缺少必填参数 {key}"))
}

/// MCP 默认按“公网下载器”处理，拒绝本机、私网、链路本地与云元数据地址。
async fn validate_public_download_url(raw: &str) -> Result<String, String> {
    let parsed = url::Url::parse(raw).map_err(|_| "URL 格式无效".to_string())?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err("仅支持 http(s) URL".into());
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "URL 缺少主机名".to_string())?
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
    {
        return Err("MCP 不允许访问本机或内网主机".into());
    }
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
        if !nx_dl_engine::downloader::is_public_ip(ip) {
            return Err("MCP 不允许访问本机、私网或链路本地地址".into());
        }
    }
    let port = parsed.port_or_known_default().unwrap_or(80);
    let addrs: Vec<_> = tokio::net::lookup_host((host.as_str(), port))
        .await
        .map_err(|e| format!("解析目标主机失败：{e}"))?
        .collect();
    if addrs.is_empty()
        || addrs
            .iter()
            .any(|addr| !nx_dl_engine::downloader::is_public_ip(addr.ip()))
    {
        return Err("MCP 不允许访问本机、私网或链路本地地址".into());
    }
    Ok(parsed.to_string())
}

fn redact_url(raw: &str) -> String {
    let Ok(mut url) = url::Url::parse(raw) else {
        return "[invalid-url]".into();
    };
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);
    url.to_string()
}

fn sanitize_records(mut value: Value) -> Value {
    let items: Vec<&mut Value> = match &mut value {
        Value::Array(rows) => rows.iter_mut().collect(),
        other => vec![other],
    };
    for item in items {
        let Some(obj) = item.as_object_mut() else {
            continue;
        };
        if let Some(Value::String(url)) = obj.get_mut("url") {
            *url = redact_url(url);
        }
        obj.remove("saveDir");
        obj.remove("outputFolder");
    }
    value
}

fn arg_i32(args: &Map<String, Value>, key: &str) -> Option<i32> {
    args.get(key)
        .and_then(Value::as_i64)
        .and_then(|v| i32::try_from(v).ok())
}

fn arg_usize(args: &Map<String, Value>, key: &str) -> Option<usize> {
    args.get(key)
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "download_add",
            "description": "添加一个 HTTP(S) 下载任务到 Lunath Download Tool。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "HTTP(S) URL" },
                    "file_name": { "type": "string", "description": "可选文件名" },
                    "max_segments": { "type": "integer", "minimum": 1, "maximum": 64 }
                },
                "required": ["url"]
            }
        },
        {
            "name": "download_list",
            "description": "列出当前活动的 HTTP(S) 下载任务。",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "download_pause",
            "description": "暂停指定下载任务。",
            "inputSchema": {
                "type": "object",
                "properties": { "id": { "type": "string" } },
                "required": ["id"]
            }
        },
        {
            "name": "download_resume",
            "description": "继续指定下载任务。",
            "inputSchema": {
                "type": "object",
                "properties": { "id": { "type": "string" } },
                "required": ["id"]
            }
        },
        {
            "name": "download_cancel",
            "description": "取消并移除指定下载任务。",
            "inputSchema": {
                "type": "object",
                "properties": { "id": { "type": "string" } },
                "required": ["id"]
            }
        },
        {
            "name": "download_history",
            "description": "读取最近的下载历史。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200, "default": 20 }
                }
            }
        },
        {
            "name": "queue_status",
            "description": "读取下载并发上限、运行中与等待队列。",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "torrent_add",
            "description": "添加包含 BTv1 info hash 的 magnet 链接。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "magnet": { "type": "string" },
                    "confirm": { "type": "boolean", "description": "必须显式设为 true 才添加磁链任务" }
                },
                "required": ["magnet"]
            }
        },
        {
            "name": "torrent_list",
            "description": "列出 BitTorrent 任务状态。",
            "inputSchema": { "type": "object", "properties": {} }
        }
    ])
}

async fn call_tool(state: &BridgeState, name: &str, args: &Map<String, Value>) -> Result<Value, String> {
    match name {
        "download_add" => {
            let url = required_arg_str(args, "url")?;
            let url = validate_public_download_url(url).await?;
            let snap = crate::download_accelerator::accel_start_impl(
                state.app.clone(),
                url,
                arg_str(args, "file_name").map(str::to_string),
                None,
                arg_i32(args, "max_segments"),
                "mcp",
                None,
            )
            .await?;
            serde_json::to_value(snap)
                .map(sanitize_records)
                .map_err(|e| e.to_string())
        }
        "download_list" => {
            let rows = crate::download_accelerator::accel_list().await;
            serde_json::to_value(rows)
                .map(sanitize_records)
                .map_err(|e| e.to_string())
        }
        "download_pause" => {
            let id = required_arg_str(args, "id")?.to_string();
            crate::download_accelerator::accel_pause(state.app.clone(), id).await?;
            Ok(json!({ "ok": true }))
        }
        "download_resume" => {
            let id = required_arg_str(args, "id")?.to_string();
            crate::download_accelerator::accel_resume(state.app.clone(), id).await?;
            Ok(json!({ "ok": true }))
        }
        "download_cancel" => {
            let id = required_arg_str(args, "id")?.to_string();
            crate::download_accelerator::accel_cancel(state.app.clone(), id, None).await?;
            Ok(json!({ "ok": true }))
        }
        "download_history" => {
            let limit = arg_usize(args, "limit").unwrap_or(20).clamp(1, 200);
            let rows = crate::download_accelerator::accel_history(Some(limit)).await;
            serde_json::to_value(rows)
                .map(sanitize_records)
                .map_err(|e| e.to_string())
        }
        "queue_status" => {
            let status = crate::download_accelerator::accel_queue_status(&state.app);
            serde_json::to_value(status).map_err(|e| e.to_string())
        }
        "torrent_add" => {
            let magnet = required_arg_str(args, "magnet")?.to_string();
            if args.get("confirm").and_then(Value::as_bool) != Some(true) {
                return Err("torrent_add 需要 confirm=true 明确确认".into());
            }
            let task = crate::torrent_manager::bt_add(state.app.clone(), magnet, None).await?;
            serde_json::to_value(task)
                .map(sanitize_records)
                .map_err(|e| e.to_string())
        }
        "torrent_list" => {
            let rows = crate::torrent_manager::bt_list(state.app.clone()).await?;
            serde_json::to_value(rows)
                .map(sanitize_records)
                .map_err(|e| e.to_string())
        }
        _ => Err(format!("未知 MCP 工具：{name}")),
    }
}

pub async fn handle_mcp(
    State(state): State<BridgeState>,
    Json(request): Json<Value>,
) -> Response {
    let Some(object) = request.as_object() else {
        return rpc_error(Value::Null, -32600, "Invalid Request");
    };
    let id = object.get("id").cloned().unwrap_or(Value::Null);
    let is_notification = !object.contains_key("id");
    let Some(method) = object.get("method").and_then(Value::as_str) else {
        return rpc_error(id, -32600, "Invalid Request");
    };

    if is_notification {
        return StatusCode::ACCEPTED.into_response();
    }

    match method {
        "initialize" => {
            let protocol = object
                .get("params")
                .and_then(|v| v.get("protocolVersion"))
                .and_then(Value::as_str)
                .unwrap_or("2025-03-26");
            rpc_ok(
                id,
                json!({
                    "protocolVersion": protocol,
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "lunath-download-tool",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }),
            )
        }
        "ping" => rpc_ok(id, json!({})),
        "tools/list" => rpc_ok(id, json!({ "tools": tool_definitions() })),
        "tools/call" => {
            let params = object.get("params").and_then(Value::as_object);
            let Some(params) = params else {
                return rpc_error(id, -32602, "Invalid params");
            };
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return rpc_error(id, -32602, "Missing tool name");
            };
            let empty = Map::new();
            let args = params
                .get("arguments")
                .and_then(Value::as_object)
                .unwrap_or(&empty);
            let result = call_tool(&state, name, args).await;
            tool_result(result, id)
        }
        _ => rpc_error(id, -32601, "Method not found"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tool_has_object_schema_and_name() {
        let tools = tool_definitions();
        let rows = tools.as_array().expect("tools must be array");
        assert!(rows.len() >= 8);
        for tool in rows {
            assert!(tool["name"].as_str().is_some_and(|v| !v.is_empty()));
            assert_eq!(tool["inputSchema"]["type"], "object");
        }
    }

    #[tokio::test]
    async fn public_url_validation_blocks_local_private_and_metadata_targets() {
        for bad in [
            "file:///C:/Windows/win.ini",
            "ftp://example.com/a.bin",
            "http://localhost:5212/status",
            "http://foo.localhost/a",
            "http://router.local/a",
            "http://metadata.google.internal/a",
            "http://127.0.0.1/a",
            "http://10.0.0.5/a",
            "http://172.16.3.4/a",
            "http://192.168.1.1/a",
            "http://169.254.169.254/latest/meta-data",
            "http://100.64.0.1/a",
            "http://[::1]/a",
            "http://[fe80::1]/a",
            "http://[::ffff:127.0.0.1]/a",
        ] {
            assert!(
                validate_public_download_url(bad).await.is_err(),
                "MCP must reject {bad}"
            );
        }
    }

    #[tokio::test]
    async fn public_url_validation_accepts_public_ip_literals() {
        assert_eq!(
            validate_public_download_url("https://1.1.1.1/file.bin")
                .await
                .unwrap(),
            "https://1.1.1.1/file.bin"
        );
    }
}
