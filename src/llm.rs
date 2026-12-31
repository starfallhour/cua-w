use crate::config::{redact_text, resolve_api_key, CuaConfig};
use crate::png_enc::base64_encode_with_prefix;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{IpAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

fn has_crlf(s: &str) -> bool {
    s.bytes().any(|b| b == b'\r' || b == b'\n')
}

pub fn is_localhost_host(host: &str) -> bool {
    let bare = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_lowercase();
    if bare == "localhost" || bare == "::1" {
        return true;
    }
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return ip.is_loopback();
    }
    false
}

pub fn parse_host_port_prefix(
    base_url: &str,
    allow_insecure_http: bool,
) -> Result<(String, u16, String), String> {
    let s = base_url.trim().trim_end_matches('/');
    if has_crlf(s) {
        return Err("Invalid control characters in api_base_url".to_string());
    }
    let rest = s.strip_prefix("http://").ok_or_else(|| {
        format!(
            "Only http:// OpenAI-compatible endpoints are supported natively (use a local proxy for HTTPS): {base_url}"
        )
    })?;
    let (host_port, prefix) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    if host_port.is_empty() {
        return Err(format!("Missing host in {base_url}"));
    }

    let (host, port) = if host_port.starts_with('[') {
        let close = host_port
            .find(']')
            .ok_or_else(|| format!("Invalid IPv6 host in {base_url}"))?;
        let h = &host_port[..=close];
        let after = &host_port[close + 1..];
        let p = if let Some(ps) = after.strip_prefix(':') {
            ps.parse::<u16>()
                .map_err(|e| format!("Invalid port in {base_url}: {e}"))?
        } else if after.is_empty() {
            80
        } else {
            return Err(format!("Invalid IPv6 host/port in {base_url}"));
        };
        (h.to_string(), p)
    } else {
        match host_port.rsplit_once(':') {
            Some((h, p)) => (
                h.to_string(),
                p.parse::<u16>()
                    .map_err(|e| format!("Invalid port in {base_url}: {e}"))?,
            ),
            None => (host_port.to_string(), 80),
        }
    };

    if !allow_insecure_http && !is_localhost_host(&host) {
        return Err(format!(
            "Refusing plaintext http:// to non-localhost host '{host}'. Use a local HTTPS proxy on 127.0.0.1 or explicitly set \"allow_insecure_http\": true in config.json."
        ));
    }

    Ok((host, port, prefix.to_string()))
}

fn http_request(
    host: &str,
    port: u16,
    method: &str,
    path: &str,
    api_key: Option<&str>,
    body: Option<&[u8]>,
    timeout_s: u64,
) -> Result<(u16, String), String> {
    if has_crlf(host) || has_crlf(path) || api_key.is_some_and(has_crlf) {
        return Err("Refusing HTTP header containing CR/LF".to_string());
    }

    let addr = format!("{host}:{port}");
    let connect_dur = Duration::from_secs(timeout_s.clamp(3, 15));
    let mut addrs = addr
        .to_socket_addrs()
        .map_err(|e| format!("DNS/address resolve for {addr} failed: {e}"))?;
    let sock_addr = addrs
        .next()
        .ok_or_else(|| format!("No socket address resolved for {addr}"))?;

    let mut stream = TcpStream::connect_timeout(&sock_addr, connect_dur)
        .map_err(|e| format!("TCP connect to {addr} failed: {e}"))?;
    let dur = Duration::from_secs(timeout_s.max(3));
    let _ = stream.set_read_timeout(Some(dur));
    let _ = stream.set_write_timeout(Some(dur));

    let payload = body.unwrap_or(&[]);
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\nAccept: application/json\r\n"
    );
    if let Some(k) = api_key {
        req.push_str(&format!("Authorization: Bearer {k}\r\n"));
    }
    if body.is_some() {
        req.push_str("Content-Type: application/json\r\n");
        req.push_str(&format!("Content-Length: {}\r\n", payload.len()));
    }
    req.push_str("\r\n");

    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("HTTP write header failed: {e}"))?;
    if !payload.is_empty() {
        stream
            .write_all(payload)
            .map_err(|e| format!("HTTP write body failed: {e}"))?;
    }
    stream
        .flush()
        .map_err(|e| format!("HTTP flush failed: {e}"))?;

    let mut raw = Vec::new();
    stream
        .read_to_end(&mut raw)
        .map_err(|e| format!("HTTP read failed: {e}"))?;

    // Skip interim 100 Continue headers if present.
    let mut slice: &[u8] = &raw;
    let (header_str, body_bytes) = loop {
        let split_pos = slice
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .ok_or_else(|| "Malformed HTTP response (no header boundary)".to_string())?;
        let hdr = String::from_utf8_lossy(&slice[..split_pos]).to_string();
        let rest = &slice[split_pos + 4..];
        let code = hdr
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(0);
        if code == 100 {
            slice = rest;
            continue;
        }
        break (hdr, rest);
    };

    let status = header_str
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);

    let is_chunked = header_str.lines().any(|l| {
        let low = l.to_lowercase();
        low.starts_with("transfer-encoding:") && low.contains("chunked")
    });
    let decoded = if is_chunked {
        decode_chunked(body_bytes)?
    } else {
        body_bytes.to_vec()
    };

    Ok((status, String::from_utf8_lossy(&decoded).to_string()))
}

pub fn decode_chunked(mut data: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let pos = data
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or_else(|| "Malformed chunked response (missing CRLF)".to_string())?;
        let size_str = std::str::from_utf8(&data[..pos])
            .map_err(|_| "Invalid UTF-8 in chunk size".to_string())?
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let size = usize::from_str_radix(size_str, 16)
            .map_err(|_| format!("Invalid hex chunk size '{size_str}'"))?;
        data = &data[pos + 2..];
        if size == 0 {
            return Ok(out);
        }
        if data.len() < size {
            return Err(format!(
                "Truncated chunked response: expected {size} bytes, got {}",
                data.len()
            ));
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size..];
        if !data.starts_with(b"\r\n") {
            return Err("Malformed chunked response (missing trailing CRLF)".to_string());
        }
        data = &data[2..];
    }
}

pub fn check_llm_models(cfg: &CuaConfig, target_model: &str) -> Result<(usize, bool), String> {
    let (host, port, prefix) = parse_host_port_prefix(&cfg.api_base_url, cfg.allow_insecure_http)?;
    let path = format!("{prefix}/models");
    let api_key = resolve_api_key(cfg);
    let key_opt = if api_key.is_empty() {
        None
    } else {
        Some(api_key.as_str())
    };
    let (status, body) = http_request(&host, port, "GET", &path, key_opt, None, 5)?;
    if status != 200 {
        return Err(format!("GET /models returned HTTP {status}"));
    }
    let val: Value =
        serde_json::from_str(&body).map_err(|e| format!("Invalid /models JSON: {e}"))?;
    let arr = val
        .get("data")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "Missing data[] in /models".to_string())?;
    let mut found = false;
    for m in arr {
        if m.get("id").and_then(|v| v.as_str()) == Some(target_model) {
            found = true;
            break;
        }
    }
    Ok((arr.len(), found))
}

/// Builds a KV-prefix-cache-friendly OpenAI-compatible chat completion payload.
///
/// The invariant `system_prompt` and optional `static_prefix` (e.g., `Goal` + `Target app`)
/// are always placed before per-turn dynamic state and screenshots so local/remote prefix caches
/// (`llama-server`, `vllm`, `sglang`, OpenAI) reuse the prefix KV blocks across turns.
pub fn build_chat_payload(
    cfg: &CuaConfig,
    model: &str,
    system_prompt: &str,
    static_prefix: Option<&str>,
    dynamic_user_text: &str,
    png_bytes: Option<&[u8]>,
) -> Value {
    let mut user_content: Vec<Value> = Vec::with_capacity(3);
    if let Some(prefix) = static_prefix {
        let trimmed = prefix.trim();
        if !trimmed.is_empty() {
            user_content.push(json!({"type": "text", "text": trimmed}));
        }
    }
    user_content.push(json!({"type": "text", "text": dynamic_user_text}));
    if let Some(png) = png_bytes {
        if cfg.include_screenshot && !png.is_empty() {
            let data_url = base64_encode_with_prefix("data:image/png;base64,", png);
            user_content.push(json!({
                "type": "image_url",
                "image_url": { "url": data_url }
            }));
        }
    }

    let mut payload = json!({
        "model": model,
        "temperature": cfg.temperature,
        "max_tokens": cfg.max_tokens,
        "messages": [
            {"role": "system", "content": system_prompt},
            {"role": "user", "content": user_content}
        ]
    });
    if cfg.efficiency.cache_prompt {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("cache_prompt".to_string(), Value::Bool(true));
        }
    }
    payload
}

pub fn call_llm_vision(
    cfg: &CuaConfig,
    model: &str,
    system_prompt: &str,
    user_text: &str,
    png_bytes: Option<&[u8]>,
) -> Result<(Value, String, u64), String> {
    call_llm_vision_cached(cfg, model, system_prompt, None, user_text, png_bytes)
}

pub fn call_llm_vision_cached(
    cfg: &CuaConfig,
    model: &str,
    system_prompt: &str,
    static_prefix: Option<&str>,
    dynamic_user_text: &str,
    png_bytes: Option<&[u8]>,
) -> Result<(Value, String, u64), String> {
    let (host, port, prefix) = parse_host_port_prefix(&cfg.api_base_url, cfg.allow_insecure_http)?;
    let api_key = resolve_api_key(cfg);
    let key_opt = if api_key.is_empty() {
        None
    } else {
        Some(api_key.as_str())
    };

    let payload = build_chat_payload(
        cfg,
        model,
        system_prompt,
        static_prefix,
        dynamic_user_text,
        png_bytes,
    );
    let payload_bytes = serde_json::to_vec(&payload).map_err(|e| e.to_string())?;

    let t0 = Instant::now();
    let path = format!("{prefix}/chat/completions");
    let (status, body) = http_request(
        &host,
        port,
        "POST",
        &path,
        key_opt,
        Some(&payload_bytes),
        cfg.http_timeout_s,
    )?;
    let latency_ms = t0.elapsed().as_millis() as u64;

    if !(200..300).contains(&status) {
        let snippet: String = redact_text(&body).chars().take(240).collect();
        return Err(format!("LLM endpoint HTTP {status}: {snippet}"));
    }

    let resp_json: Value =
        serde_json::from_str(&body).map_err(|e| format!("Invalid completion JSON: {e}"))?;
    let msg_content = &resp_json["choices"][0]["message"]["content"];
    let raw_text = if let Some(s) = msg_content.as_str() {
        s.to_string()
    } else if let Some(arr) = msg_content.as_array() {
        arr.iter()
            .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        return Err("Empty content in LLM response".to_string());
    };

    let parsed = extract_json_object(&raw_text)?;
    Ok((parsed, raw_text, latency_ms))
}

fn strip_think_blocks(text: &str) -> String {
    let mut out = text.to_string();
    loop {
        let low = out.to_lowercase();
        let Some(start) = low.find("<think>") else {
            break;
        };
        if let Some(rel_end) = low[start + 7..].find("</think>") {
            let end = start + 7 + rel_end + 8;
            out.replace_range(start..end, "");
        } else {
            out.truncate(start);
            break;
        }
    }
    out
}

fn scan_balanced_json_object(s: &str) -> Option<&str> {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            let start = i;
            let mut depth = 0usize;
            let mut in_str = false;
            let mut escaped = false;
            let mut j = i;
            while j < bytes.len() {
                let b = bytes[j];
                if in_str {
                    if escaped {
                        escaped = false;
                    } else if b == b'\\' {
                        escaped = true;
                    } else if b == b'"' {
                        in_str = false;
                    }
                } else {
                    match b {
                        b'"' => in_str = true,
                        b'{' => depth += 1,
                        b'}' => {
                            depth -= 1;
                            if depth == 0 {
                                let cand = &s[start..=j];
                                if let Ok(v) = serde_json::from_str::<Value>(cand) {
                                    if v.is_object() {
                                        return Some(cand);
                                    }
                                }
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                j += 1;
            }
        }
        i += 1;
    }
    None
}

pub fn extract_json_object(text: &str) -> Result<Value, String> {
    let cleaned = strip_think_blocks(text);
    let mut s = cleaned.trim();
    if let Some(rest) = s.strip_prefix("```json") {
        s = rest.trim();
    } else if let Some(rest) = s.strip_prefix("```") {
        s = rest.trim();
    }
    if let Some(rest) = s.strip_suffix("```") {
        s = rest.trim();
    }
    if let Ok(v) = serde_json::from_str::<Value>(s) {
        if v.is_object() {
            return Ok(v);
        }
    }
    if let Some(obj_str) = scan_balanced_json_object(s) {
        if let Ok(v) = serde_json::from_str::<Value>(obj_str) {
            if v.is_object() {
                return Ok(v);
            }
        }
    }
    let preview: String = s.chars().take(240).collect();
    Err(format!("Model did not return valid JSON object: {preview}"))
}
