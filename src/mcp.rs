use crate::config::CuaConfig;
use crate::{exec_apps_json, exec_health_json, exec_run_task, exec_state_json, RunOpts};
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};

fn tools_schema() -> Value {
    json!([
        {
            "name": "cua_health",
            "description": "Check native Rust Windows CUA engine (Win32 UIA/PrintWindow/SendInput) and OpenAI-compatible vision endpoint health.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
        },
        {
            "name": "cua_list_apps",
            "description": "List running visible Windows desktop applications in <5ms via native Win32 EnumWindows.",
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
                    "goal": {"type": "string", "description": "Natural-language task instruction"},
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

pub fn serve_stdio(cfg: &CuaConfig) -> i32 {
    let stdin = io::stdin();
    for line in stdin.lock().lines() {
        let Ok(raw) = line else { break };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let req_id = msg.get("id").cloned();
        let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

        match method {
            "initialize" => {
                send_json(&json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "protocolVersion": "2024-11-05",
                        "capabilities": {"tools": {}},
                        "serverInfo": {"name": "cua-rust-mcp", "version": "3.0.0"}
                    }
                }));
            }
            "notifications/initialized" => continue,
            "tools/list" => {
                send_json(&json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {"tools": tools_schema()}
                }));
            }
            "tools/call" => {
                let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                let (is_err, text) = dispatch_tool(cfg, name, &args);
                send_json(&json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "isError": is_err,
                        "content": [{"type": "text", "text": text}]
                    }
                }));
            }
            _ => {
                if let Some(id) = req_id {
                    send_json(&json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {"code": -32601, "message": format!("Method not found: {method}")}
                    }));
                }
            }
        }
    }
    0
}

fn dispatch_tool(cfg: &CuaConfig, name: &str, args: &Value) -> (bool, String) {
    match name {
        "cua_health" => {
            let (ok, val) = exec_health_json(cfg, None);
            (!ok, serde_json::to_string_pretty(&val).unwrap_or_default())
        }
        "cua_list_apps" => {
            let val = exec_apps_json();
            (false, serde_json::to_string_pretty(&val).unwrap_or_default())
        }
        "cua_get_state" => {
            let app = args.get("app").and_then(|v| v.as_str()).unwrap_or(&cfg.default_app);
            let max_chars = args.get("max_chars").and_then(|v| v.as_u64()).map(|n| n as usize);
            match exec_state_json(cfg, app, max_chars, false) {
                Ok(val) => (false, serde_json::to_string_pretty(&val).unwrap_or_default()),
                Err(e) => (true, e),
            }
        }
        "cua_run_task" => {
            let goal = args.get("goal").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let opts = RunOpts {
                goal,
                app: args.get("app").and_then(|v| v.as_str()).map(|s| s.to_string()),
                model: args.get("model").and_then(|v| v.as_str()).map(|s| s.to_string()),
                max_steps: args.get("max_steps").and_then(|v| v.as_u64()).map(|n| n as usize),
                vision: args.get("vision").and_then(|v| v.as_str()).map(|s| s.to_string()),
                dry_run: args.get("dry_run").and_then(|v| v.as_bool()).unwrap_or(false),
                ignore_safety_keywords: false,
            };
            let (code, val) = exec_run_task(cfg, opts);
            (code != 0 && code != 2, serde_json::to_string_pretty(&val).unwrap_or_default())
        }
        _ => (true, format!("Unknown tool: {name}")),
    }
}
