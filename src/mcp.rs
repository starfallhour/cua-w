use crate::config::CuaConfig;
use crate::png_enc::base64_encode;
use crate::{exec_apps_json, exec_health_json, exec_run_task, exec_state_with_png, RunOpts};
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};

const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-11-25", "2025-03-26", "2024-11-05"];

fn negotiate_protocol_version(params: &Value) -> &'static str {
    if let Some(req_ver) = params.get("protocolVersion").and_then(|v| v.as_str()) {
        for &v in SUPPORTED_PROTOCOL_VERSIONS {
            if v == req_ver {
                return v;
            }
        }
    }
    SUPPORTED_PROTOCOL_VERSIONS[0]
}

fn tools_schema() -> Value {
    json!([
        {
            "name": "cua_health",
            "description": "Check native Rust Windows CUA engine (Win32 UIA/PrintWindow/SendInput) and OpenAI-compatible vision endpoint health.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
        },
        {
            "name": "cua_list_apps",
            "description": "List running visible Windows desktop applications via native Win32 EnumWindows.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
        },
        {
            "name": "cua_get_state",
            "description": "Capture pruned Windows UI Automation tree + PrintWindow PNG screenshot for a target app (default: Microsoft Edge).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "app": {"type": "string", "description": "App name, e.g. 'Microsoft Edge'"},
                    "max_chars": {"type": "integer", "description": "Max UI tree chars"}
                },
                "additionalProperties": false
            }
        },
        {
            "name": "cua_run_task",
            "description": "Run a high-efficiency native Rust CUA task (UIA-first, batched steps[], incremental diff, 3-tier safety gate) on a Windows app.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "goal": {"type": "string", "minLength": 1, "description": "Natural-language task instruction"},
                    "app": {"type": "string", "description": "Target app name (default: Microsoft Edge)"},
                    "model": {"type": "string", "description": "Optional vision model override"},
                    "max_steps": {"type": "integer", "description": "Optional max LLM turns"},
                    "vision": {"type": "string", "enum": ["auto", "always", "never"], "description": "Vision mode"},
                    "dry_run": {"type": "boolean", "description": "Observe once and return planned steps without clicking"}
                },
                "required": ["goal"],
                "additionalProperties": false
            }
        }
    ])
}

fn send_json(val: &Value) {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{val}");
    let _ = out.flush();
}

pub fn handle_rpc_line(cfg: &CuaConfig, trimmed: &str) -> Option<Value> {
    let msg: Value = match serde_json::from_str(trimmed) {
        Ok(v) => v,
        Err(e) => {
            return Some(json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": {"code": -32700, "message": format!("Parse error: {e}")}
            }));
        }
    };

    let Some(obj) = msg.as_object() else {
        return Some(json!({
            "jsonrpc": "2.0",
            "id": Value::Null,
            "error": {"code": -32600, "message": "Invalid Request: expected JSON object"}
        }));
    };

    let has_id = obj.contains_key("id");
    let req_id = obj.get("id").cloned();

    if has_id {
        match &req_id {
            Some(Value::String(_)) | Some(Value::Number(_)) => {}
            _ => {
                return Some(json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": {"code": -32600, "message": "Invalid Request: id must be string or number"}
                }));
            }
        }
    }

    let Some(method) = obj.get("method").and_then(|v| v.as_str()) else {
        return has_id.then(|| {
            json!({
                "jsonrpc": "2.0",
                "id": req_id.unwrap_or(Value::Null),
                "error": {"code": -32600, "message": "Invalid Request: missing string method"}
            })
        });
    };

    // JSON-RPC 2.0 notifications omit `id` and MUST NOT receive a response.
    if !has_id {
        return None;
    }
    let id = req_id.unwrap();
    let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));

    match method {
        "initialize" => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": negotiate_protocol_version(&params),
                "capabilities": {"tools": {}},
                "serverInfo": {
                    "name": "cua-w",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }
        })),
        "ping" => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {}
        })),
        "tools/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {"tools": tools_schema()}
        })),
        "tools/call" => {
            let Some(name) = params.get("name").and_then(|v| v.as_str()) else {
                return Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {"code": -32602, "message": "Invalid params: missing tool name"}
                }));
            };
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if !args.is_object() {
                return Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {"code": -32602, "message": "Invalid params: arguments must be an object"}
                }));
            }
            if name == "cua_run_task" {
                let goal = args
                    .get("goal")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim())
                    .unwrap_or("");
                if goal.is_empty() {
                    return Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {"code": -32602, "message": "Invalid params: cua_run_task requires non-empty string 'goal'"}
                    }));
                }
            }
            let (is_err, content) = dispatch_tool(cfg, name, &args);
            Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "isError": is_err,
                    "content": content
                }
            }))
        }
        _ => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": -32601, "message": format!("Method not found: {method}")}
        })),
    }
}

pub fn serve_stdio(cfg: &CuaConfig) -> i32 {
    let stdin = io::stdin();
    for line in stdin.lock().lines() {
        let Ok(raw) = line else { break };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(resp) = handle_rpc_line(cfg, trimmed) {
            send_json(&resp);
        }
    }
    0
}

fn dispatch_tool(cfg: &CuaConfig, name: &str, args: &Value) -> (bool, Vec<Value>) {
    match name {
        "cua_health" => {
            let (ok, val) = exec_health_json(cfg, None);
            (
                !ok,
                vec![
                    json!({"type": "text", "text": serde_json::to_string_pretty(&val).unwrap_or_default()}),
                ],
            )
        }
        "cua_list_apps" => {
            let val = exec_apps_json();
            (
                false,
                vec![
                    json!({"type": "text", "text": serde_json::to_string_pretty(&val).unwrap_or_default()}),
                ],
            )
        }
        "cua_get_state" => {
            let app = args
                .get("app")
                .and_then(|v| v.as_str())
                .unwrap_or(&cfg.default_app);
            let max_chars = args
                .get("max_chars")
                .and_then(|v| v.as_u64())
                .map(|n| n as usize);
            match exec_state_with_png(cfg, app, max_chars, false) {
                Ok((val, png)) => {
                    let mut content = vec![
                        json!({"type": "text", "text": serde_json::to_string_pretty(&val).unwrap_or_default()}),
                    ];
                    if !png.is_empty() {
                        content.push(json!({
                            "type": "image",
                            "data": base64_encode(&png),
                            "mimeType": "image/png"
                        }));
                    }
                    (false, content)
                }
                Err(e) => (true, vec![json!({"type": "text", "text": e})]),
            }
        }
        "cua_run_task" => {
            let goal = args
                .get("goal")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let opts = RunOpts {
                goal,
                app: args
                    .get("app")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                model: args
                    .get("model")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                max_steps: args
                    .get("max_steps")
                    .and_then(|v| v.as_u64())
                    .map(|n| n as usize),
                vision: args
                    .get("vision")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                dry_run: args
                    .get("dry_run")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                ignore_safety_keywords: false,
            };
            let (code, val) = exec_run_task(cfg, opts);
            (
                code != 0 && code != 2,
                vec![
                    json!({"type": "text", "text": serde_json::to_string_pretty(&val).unwrap_or_default()}),
                ],
            )
        }
        _ => (
            true,
            vec![json!({"type": "text", "text": format!("Unknown tool: {name}")})],
        ),
    }
}
