use crate::config::{redact_text, resolve_api_key, CuaConfig};
use crate::png_enc::base64_encode_with_prefix;
use serde_json::{json, Value};
use std::cell::RefCell;
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{IpAddr, TcpStream, ToSocketAddrs};
use std::thread;
use std::time::{Duration, Instant};

const KEEP_ALIVE_IDLE_MAX: Duration = Duration::from_secs(45);
const MAX_RETRY_BACKOFF_MS: u64 = 5_000;

struct PooledConn {
    host: String,
    port: u16,
    reader: BufReader<TcpStream>,
    last_used: Instant,
}

thread_local! {
    static HTTP_CONN: RefCell<Option<PooledConn>> = const { RefCell::new(None) };
}

/// Clears the current thread's cached HTTP/1.1 Keep-Alive connection.
pub fn reset_http_pool() {
    HTTP_CONN.with(|slot| {
        *slot.borrow_mut() = None;
    });
}

/// Returns true for transient HTTP status codes safe to retry with backoff.
pub fn is_retryable_status(status: u16) -> bool {
    matches!(status, 408 | 429 | 502 | 503 | 504)
}

/// Parses an integer-seconds `Retry-After` header value into clamped milliseconds.
pub fn parse_retry_after_ms(header_str: &str) -> Option<u64> {
    for line in header_str.lines() {
        if let Some((name, val)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("retry-after") {
                if let Ok(secs) = val.trim().parse::<u64>() {
                    return Some(secs.saturating_mul(1000).min(MAX_RETRY_BACKOFF_MS));
                }
            }
        }
    }
    None
}

fn is_transient_io_err(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        ErrorKind::ConnectionReset
            | ErrorKind::ConnectionAborted
            | ErrorKind::BrokenPipe
            | ErrorKind::TimedOut
            | ErrorKind::WouldBlock
            | ErrorKind::UnexpectedEof
            | ErrorKind::Interrupted
    )
}

enum HttpAttemptError {
    Transient(String),
    Fatal(String),
}

impl HttpAttemptError {
    fn into_string(self) -> String {
        match self {
            Self::Transient(s) | Self::Fatal(s) => s,
        }
    }
}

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

fn open_tcp_stream(host: &str, port: u16, timeout_s: u64) -> Result<TcpStream, HttpAttemptError> {
    let addr = format!("{host}:{port}");
    let connect_dur = Duration::from_secs(timeout_s.clamp(3, 15));
    let mut addrs = addr.to_socket_addrs().map_err(|e| {
        HttpAttemptError::Fatal(format!("DNS/address resolve for {addr} failed: {e}"))
    })?;
    let sock_addr = addrs
        .next()
        .ok_or_else(|| HttpAttemptError::Fatal(format!("No socket address resolved for {addr}")))?;

    let stream = TcpStream::connect_timeout(&sock_addr, connect_dur).map_err(|e| {
        let msg = format!("TCP connect to {addr} failed: {e}");
        if is_transient_io_err(&e) {
            HttpAttemptError::Transient(msg)
        } else {
            HttpAttemptError::Fatal(msg)
        }
    })?;
    let dur = Duration::from_secs(timeout_s.max(3));
    let _ = stream.set_read_timeout(Some(dur));
    let _ = stream.set_write_timeout(Some(dur));
    let _ = stream.set_nodelay(true);
    Ok(stream)
}

fn take_pooled_conn(host: &str, port: u16, timeout_s: u64) -> Option<BufReader<TcpStream>> {
    HTTP_CONN.with(|slot| {
        let mut guard = slot.borrow_mut();
        let conn = guard.take()?;
        if conn.host == host && conn.port == port && conn.last_used.elapsed() < KEEP_ALIVE_IDLE_MAX
        {
            let dur = Duration::from_secs(timeout_s.max(3));
            let _ = conn.reader.get_ref().set_read_timeout(Some(dur));
            let _ = conn.reader.get_ref().set_write_timeout(Some(dur));
            Some(conn.reader)
        } else {
            None
        }
    })
}

fn return_pooled_conn(host: &str, port: u16, reader: BufReader<TcpStream>) {
    HTTP_CONN.with(|slot| {
        *slot.borrow_mut() = Some(PooledConn {
            host: host.to_string(),
            port,
            reader,
            last_used: Instant::now(),
        });
    });
}

fn read_header_block(reader: &mut BufReader<TcpStream>) -> io::Result<String> {
    const MAX_HEADER_BYTES: usize = 64 * 1024;
    let mut header = String::new();
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            if header.is_empty() {
                return Err(io::Error::new(
                    ErrorKind::UnexpectedEof,
                    "EOF before HTTP response headers",
                ));
            }
            break;
        }
        header.push_str(&line);
        if header.len() > MAX_HEADER_BYTES {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "HTTP response headers exceed 64 KiB",
            ));
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
    }
    Ok(header)
}

fn read_chunked_stream(reader: &mut BufReader<TcpStream>) -> Result<Vec<u8>, HttpAttemptError> {
    let mut out = Vec::new();
    let mut size_line = String::new();
    loop {
        size_line.clear();
        let n = reader.read_line(&mut size_line).map_err(|e| {
            let msg = format!("HTTP chunk size read failed: {e}");
            if is_transient_io_err(&e) {
                HttpAttemptError::Transient(msg)
            } else {
                HttpAttemptError::Fatal(msg)
            }
        })?;
        if n == 0 {
            return Err(HttpAttemptError::Transient(
                "Unexpected EOF reading chunk size".to_string(),
            ));
        }
        let size_str = size_line
            .trim_end_matches(['\r', '\n'])
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let size = usize::from_str_radix(size_str, 16)
            .map_err(|_| HttpAttemptError::Fatal(format!("Invalid hex chunk size '{size_str}'")))?;
        if size == 0 {
            // Drain trailing headers until empty line.
            loop {
                size_line.clear();
                let tn = reader.read_line(&mut size_line).map_err(|e| {
                    let msg = format!("HTTP chunk trailer read failed: {e}");
                    if is_transient_io_err(&e) {
                        HttpAttemptError::Transient(msg)
                    } else {
                        HttpAttemptError::Fatal(msg)
                    }
                })?;
                if tn == 0 || size_line == "\r\n" || size_line == "\n" {
                    break;
                }
            }
            return Ok(out);
        }
        let start = out.len();
        out.resize(start + size, 0);
        reader.read_exact(&mut out[start..]).map_err(|e| {
            let msg = format!("HTTP chunk body read failed: {e}");
            if is_transient_io_err(&e) {
                HttpAttemptError::Transient(msg)
            } else {
                HttpAttemptError::Fatal(msg)
            }
        })?;
        let mut crlf = [0u8; 2];
        reader.read_exact(&mut crlf).map_err(|e| {
            let msg = format!("HTTP chunk CRLF read failed: {e}");
            if is_transient_io_err(&e) {
                HttpAttemptError::Transient(msg)
            } else {
                HttpAttemptError::Fatal(msg)
            }
        })?;
        if &crlf != b"\r\n" {
            return Err(HttpAttemptError::Fatal(
                "Malformed chunked response (missing trailing CRLF)".to_string(),
            ));
        }
    }
}

fn send_and_read_on_conn(
    reader: &mut BufReader<TcpStream>,
    req_headers: &[u8],
    payload: &[u8],
) -> Result<(u16, String, String, bool), HttpAttemptError> {
    {
        let stream = reader.get_mut();
        stream.write_all(req_headers).map_err(|e| {
            let msg = format!("HTTP write header failed: {e}");
            if is_transient_io_err(&e) {
                HttpAttemptError::Transient(msg)
            } else {
                HttpAttemptError::Fatal(msg)
            }
        })?;
        if !payload.is_empty() {
            stream.write_all(payload).map_err(|e| {
                let msg = format!("HTTP write body failed: {e}");
                if is_transient_io_err(&e) {
                    HttpAttemptError::Transient(msg)
                } else {
                    HttpAttemptError::Fatal(msg)
                }
            })?;
        }
        stream.flush().map_err(|e| {
            let msg = format!("HTTP flush failed: {e}");
            if is_transient_io_err(&e) {
                HttpAttemptError::Transient(msg)
            } else {
                HttpAttemptError::Fatal(msg)
            }
        })?;
    }

    // Skip interim 1xx (e.g. 100 Continue) headers if present.
    let (header_str, status) = loop {
        let hdr = read_header_block(reader).map_err(|e| {
            let msg = format!("HTTP read header failed: {e}");
            if is_transient_io_err(&e) {
                HttpAttemptError::Transient(msg)
            } else {
                HttpAttemptError::Fatal(msg)
            }
        })?;
        let code = hdr
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(0);
        if (100..200).contains(&code) {
            continue;
        }
        break (hdr, code);
    };

    let status_line = header_str.lines().next().unwrap_or("");
    let is_http10 = status_line.starts_with("HTTP/1.0");
    let mut is_chunked = false;
    let mut content_length: Option<usize> = None;
    let mut conn_close = false;
    let mut conn_keep_alive = false;

    for line in header_str.lines().skip(1) {
        if let Some((name, val)) = line.split_once(':') {
            let n = name.trim();
            let v = val.trim();
            if n.eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            } else if n.eq_ignore_ascii_case("content-length") {
                if let Ok(len) = v.parse::<usize>() {
                    content_length = Some(len);
                }
            } else if n.eq_ignore_ascii_case("connection") {
                let low = v.to_ascii_lowercase();
                if low.contains("close") {
                    conn_close = true;
                }
                if low.contains("keep-alive") {
                    conn_keep_alive = true;
                }
            }
        }
    }

    let server_keeps_alive = if conn_close {
        false
    } else if is_http10 {
        conn_keep_alive
    } else {
        true
    };

    let (body_bytes, can_reuse) = if is_chunked {
        let bytes = read_chunked_stream(reader)?;
        (bytes, server_keeps_alive)
    } else if let Some(len) = content_length {
        let mut bytes = vec![0u8; len];
        if len > 0 {
            reader.read_exact(&mut bytes).map_err(|e| {
                let msg = format!("HTTP read body failed: {e}");
                if is_transient_io_err(&e) {
                    HttpAttemptError::Transient(msg)
                } else {
                    HttpAttemptError::Fatal(msg)
                }
            })?;
        }
        (bytes, server_keeps_alive)
    } else if matches!(status, 204 | 304) {
        (Vec::new(), server_keeps_alive)
    } else {
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).map_err(|e| {
            let msg = format!("HTTP read failed: {e}");
            if is_transient_io_err(&e) {
                HttpAttemptError::Transient(msg)
            } else {
                HttpAttemptError::Fatal(msg)
            }
        })?;
        (bytes, false)
    };

    Ok((
        status,
        String::from_utf8_lossy(&body_bytes).to_string(),
        header_str,
        can_reuse,
    ))
}

fn http_request_once(
    host: &str,
    port: u16,
    req_headers: &[u8],
    payload: &[u8],
    timeout_s: u64,
) -> Result<(u16, String, String), HttpAttemptError> {
    if let Some(mut pooled) = take_pooled_conn(host, port, timeout_s) {
        match send_and_read_on_conn(&mut pooled, req_headers, payload) {
            Ok((status, body, header_str, can_reuse)) => {
                if can_reuse {
                    return_pooled_conn(host, port, pooled);
                }
                return Ok((status, body, header_str));
            }
            Err(HttpAttemptError::Transient(_)) => {
                // Stale Keep-Alive socket closed by peer; transparently open a fresh connection.
            }
            Err(e) => return Err(e),
        }
    }

    let stream = open_tcp_stream(host, port, timeout_s)?;
    let mut reader = BufReader::new(stream);
    let (status, body, header_str, can_reuse) =
        send_and_read_on_conn(&mut reader, req_headers, payload)?;
    if can_reuse {
        return_pooled_conn(host, port, reader);
    }
    Ok((status, body, header_str))
}

struct HttpReq<'a> {
    host: &'a str,
    port: u16,
    method: &'a str,
    path: &'a str,
    api_key: Option<&'a str>,
    body: Option<&'a [u8]>,
    timeout_s: u64,
    max_retries: usize,
}

fn http_request(spec: &HttpReq<'_>) -> Result<(u16, String), String> {
    let HttpReq {
        host,
        port,
        method,
        path,
        api_key,
        body,
        timeout_s,
        max_retries,
    } = *spec;
    if has_crlf(host) || has_crlf(path) || api_key.is_some_and(has_crlf) {
        return Err("Refusing HTTP header containing CR/LF".to_string());
    }

    let payload = body.unwrap_or(&[]);
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: keep-alive\r\nAccept: application/json\r\n"
    );
    if let Some(k) = api_key {
        req.push_str(&format!("Authorization: Bearer {k}\r\n"));
    }
    if body.is_some() {
        req.push_str("Content-Type: application/json\r\n");
        req.push_str(&format!("Content-Length: {}\r\n", payload.len()));
    }
    req.push_str("\r\n");
    let req_bytes = req.into_bytes();

    for attempt in 0..=max_retries {
        match http_request_once(host, port, &req_bytes, payload, timeout_s) {
            Ok((status, resp_body, header_str)) => {
                if is_retryable_status(status) && attempt < max_retries {
                    let delay_ms = parse_retry_after_ms(&header_str).unwrap_or_else(|| {
                        (200u64.saturating_mul(1u64 << attempt.min(4))).min(2_000)
                    });
                    if delay_ms > 0 {
                        thread::sleep(Duration::from_millis(delay_ms));
                    }
                    continue;
                }
                return Ok((status, resp_body));
            }
            Err(HttpAttemptError::Transient(msg)) => {
                if attempt < max_retries {
                    let delay_ms = (200u64.saturating_mul(1u64 << attempt.min(4))).min(2_000);
                    thread::sleep(Duration::from_millis(delay_ms));
                    continue;
                }
                return Err(msg);
            }
            Err(e) => return Err(e.into_string()),
        }
    }

    Err("HTTP request exhausted retries".to_string())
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
    let (status, body) = http_request(&HttpReq {
        host: &host,
        port,
        method: "GET",
        path: &path,
        api_key: key_opt,
        body: None,
        timeout_s: 5,
        max_retries: cfg.http_max_retries,
    })?;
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

    let mut payload = build_chat_payload(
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
    let (mut status, mut body) = http_request(&HttpReq {
        host: &host,
        port,
        method: "POST",
        path: &path,
        api_key: key_opt,
        body: Some(&payload_bytes),
        timeout_s: cfg.http_timeout_s,
        max_retries: cfg.http_max_retries,
    })?;

    // Auto-fallback: if a strict OpenAI-compatible backend (e.g. Gemini) rejects
    // the non-standard llama.cpp `cache_prompt` extension with HTTP 400, strip it
    // and retry once transparently.
    if status == 400
        && cfg.efficiency.cache_prompt
        && body.to_ascii_lowercase().contains("cache_prompt")
    {
        if let Some(obj) = payload.as_object_mut() {
            obj.remove("cache_prompt");
        }
        let fallback_bytes = serde_json::to_vec(&payload).map_err(|e| e.to_string())?;
        let retry_res = http_request(&HttpReq {
            host: &host,
            port,
            method: "POST",
            path: &path,
            api_key: key_opt,
            body: Some(&fallback_bytes),
            timeout_s: cfg.http_timeout_s,
            max_retries: cfg.http_max_retries,
        })?;
        status = retry_res.0;
        body = retry_res.1;
    }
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
