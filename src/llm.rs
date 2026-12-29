use crate::config::{resolve_api_key, CuaConfig};
use crate::png_enc::base64_encode;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

fn parse_host_port_prefix(base_url: &str) -> Result<(String, u16, String), String> {
    let s = base_url.trim().trim_end_matches('/');
    let rest = s
        .strip_prefix("http://")
        .ok_or_else(|| format!("Only http:// OpenAI-compatible endpoints are supported natively (use a local proxy for HTTPS): {base_url}"))?;
    let (host_port, prefix) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) => (
            h.to_string(),
            p.parse::<u16>()
                .map_err(|e| format!("Invalid port in {base_url}: {e}"))?,
        ),
        None => (host_port.to_string(), 80),
    };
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
    let addr = format!("{host}:{port}");
    let mut stream = TcpStream::connect(&addr)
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

    let split_pos = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "Malformed HTTP response (no header boundary)".to_string())?;
    let header_str = String::from_utf8_lossy(&raw[..split_pos]).to_string();
    let body_bytes = &raw[split_pos + 4..];

    let status = header_str
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);

    let is_chunked = header_str
        .to_lowercase()
        .contains("transfer-encoding: chunked");
    let decoded = if is_chunked {
        decode_chunked(body_bytes)?
    } else {
        body_bytes.to_vec()
    };

    Ok((status, String::from_utf8_lossy(&decoded).to_string()))
}

fn decode_chunked(mut data: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let Some(pos) = data.windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let size_str = std::str::from_utf8(&data[..pos])
            .unwrap_or("0")
            .split(';')
            .next()
            .unwrap_or("0")
            .trim();
        let size = usize::from_str_radix(size_str, 16).unwrap_or(0);
        data = &data[pos + 2..];
        if size == 0 {
            break;
        }
        if data.len() < size {
            out.extend_from_slice(data);
            break;
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size..];
        if data.starts_with(b"\r\n") {
            data = &data[2..];
        }
    }
    Ok(out)
}

pub fn check_llm_models(cfg: &CuaConfig, target_model: &str) -> Result<(usize, bool), String> {
    let (host, port, prefix) = parse_host_port_prefix(&cfg.api_base_url)?;
    let path = format!("{prefix}/models");
    let api_key = resolve_api_key(cfg);
    let key_opt = if api_key.is_empty() { None } else { Some(api_key.as_str()) };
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

pub fn call_llm_vision(
    cfg: &CuaConfig,
    model: &str,
    system_prompt: &str,
    user_text: &str,
    png_bytes: Option<&[u8]>,
) -> Result<(Value, String, u64), String> {
    let (host, port, prefix) = parse_host_port_prefix(&cfg.api_base_url)?;
    let api_key = resolve_api_key(cfg);
    let key_opt = if api_key.is_empty() { None } else { Some(api_key.as_str()) };

    let mut user_content = vec![json!({"type": "text", "text": user_text})];
    if let Some(png) = png_bytes {
        if cfg.include_screenshot && !png.is_empty() {
            let b64 = base64_encode(png);
            user_content.push(json!({
                "type": "image_url",
                "image_url": { "url": format!("data:image/png;base64,{b64}") }
            }));
        }
    }

    let payload = json!({
        "model": model,
        "temperature": cfg.temperature,
        "max_tokens": cfg.max_tokens,
        "messages": [
            {"role": "system", "content": system_prompt},
            {"role": "user", "content": user_content}
        ]
    });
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

    if status < 200 || status >= 300 {
        let snippet: String = body.chars().take(240).collect();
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

pub fn extract_json_object(text: &str) -> Result<Value, String> {
    let mut s = text.trim();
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
    if let (Some(start), Some(end)) = (s.find('{'), s.rfind('}')) {
        if end > start {
            if let Ok(v) = serde_json::from_str::<Value>(&s[start..=end]) {
                if v.is_object() {
                    return Ok(v);
                }
            }
        }
    }
    let preview: String = s.chars().take(240).collect();
    Err(format!("Model did not return valid JSON object: {preview}"))
}
