use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EfficiencyConfig {
    #[serde(default = "default_vision_mode")]
    pub vision_mode: String,
    #[serde(default = "default_min_uia_chars")]
    pub min_uia_chars_for_text_only: usize,
    #[serde(default = "default_true")]
    pub prune_uia_tree: bool,
    #[serde(default = "default_ui_max_chars")]
    pub ui_tree_max_chars: usize,
    #[serde(default = "default_true")]
    pub diff_mode: bool,
    #[serde(default = "default_diff_thresh")]
    pub diff_unchanged_threshold: f64,
    #[serde(default = "default_true")]
    pub enable_action_batching: bool,
    #[serde(default = "default_max_batch")]
    pub max_batch_steps: usize,
    #[serde(default)]
    pub cache_prompt: bool,
    #[serde(default = "default_compact_history_turns")]
    pub compact_history_turns: usize,
    #[serde(default = "default_screenshot_max_width")]
    pub screenshot_max_width: u32,
    #[serde(default = "default_true")]
    pub dedup_unchanged_screenshot: bool,
}

impl Default for EfficiencyConfig {
    fn default() -> Self {
        Self {
            vision_mode: default_vision_mode(),
            min_uia_chars_for_text_only: default_min_uia_chars(),
            prune_uia_tree: true,
            ui_tree_max_chars: default_ui_max_chars(),
            diff_mode: true,
            diff_unchanged_threshold: default_diff_thresh(),
            enable_action_batching: true,
            max_batch_steps: default_max_batch(),
            cache_prompt: false,
            compact_history_turns: default_compact_history_turns(),
            screenshot_max_width: default_screenshot_max_width(),
            dedup_unchanged_screenshot: true,
        }
    }
}

fn default_vision_mode() -> String {
    "auto".to_string()
}
fn default_min_uia_chars() -> usize {
    300
}
fn default_true() -> bool {
    true
}
fn default_ui_max_chars() -> usize {
    5000
}
fn default_diff_thresh() -> f64 {
    0.55
}
fn default_max_batch() -> usize {
    6
}
fn default_compact_history_turns() -> usize {
    5
}
fn default_screenshot_max_width() -> u32 {
    1280
}
fn default_api_url() -> String {
    "http://127.0.0.1:8080/v1".to_string()
}
fn default_caller_keys() -> String {
    String::new()
}
fn default_caller_name() -> String {
    String::new()
}
fn default_model() -> String {
    "gpt-4o-mini".to_string()
}
fn default_temp() -> f64 {
    0.1
}
fn default_max_tokens() -> u32 {
    512
}
fn default_timeout() -> u64 {
    60
}
fn default_http_max_retries() -> usize {
    2
}
fn default_app() -> String {
    "Microsoft Edge".to_string()
}
fn default_max_steps() -> usize {
    15
}
fn default_step_delay() -> f64 {
    0.15
}
fn default_batch_delay() -> f64 {
    0.04
}
fn default_shots_dir() -> String {
    env::temp_dir()
        .join("cua-w-shots")
        .to_string_lossy()
        .to_string()
}
fn default_prompt_file() -> String {
    "prompts/system_prompt.md".to_string()
}

fn default_safety_stop_keywords() -> Vec<String> {
    [
        "captcha",
        "two-factor",
        "2fa",
        "verification code",
        "one-time password",
        "payment confirmation",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

fn default_blocked_hotkeys() -> Vec<String> {
    [
        "win+r",
        "alt+f4",
        "ctrl+alt+del",
        "shift+del",
        "ctrl+esc",
        "win+s",
        "win+q",
        "win+e",
        "win+i",
        "alt+space",
        "win",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

fn default_blocked_apps() -> Vec<String> {
    [
        "1password",
        "bitwarden",
        "keepass",
        "regedit",
        "taskmgr",
        "powershell",
        "cmd.exe",
        "wt.exe",
        "wsl",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CuaConfig {
    #[serde(default = "default_api_url")]
    pub api_base_url: String,
    #[serde(default)]
    pub allow_insecure_http: bool,
    #[serde(default = "default_caller_keys")]
    pub caller_keys_path: String,
    #[serde(default = "default_caller_name")]
    pub caller_key_name: String,
    #[serde(default = "default_model")]
    pub model: String,
    #[serde(default)]
    pub fallback_models: Vec<String>,
    #[serde(default = "default_temp")]
    pub temperature: f64,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
    #[serde(default = "default_timeout")]
    pub http_timeout_s: u64,
    #[serde(default = "default_http_max_retries")]
    pub http_max_retries: usize,
    #[serde(default = "default_app")]
    pub default_app: String,
    #[serde(default = "default_max_steps")]
    pub max_steps: usize,
    #[serde(default = "default_step_delay")]
    pub step_delay_s: f64,
    #[serde(default = "default_batch_delay")]
    pub batch_step_delay_s: f64,
    #[serde(default = "default_shots_dir")]
    pub shots_dir: String,
    #[serde(default = "default_true")]
    pub include_screenshot: bool,
    #[serde(default = "default_prompt_file")]
    pub system_prompt_file: String,
    #[serde(default)]
    pub efficiency: EfficiencyConfig,
    #[serde(default = "default_safety_stop_keywords")]
    pub safety_stop_keywords: Vec<String>,
    #[serde(default = "default_blocked_hotkeys")]
    pub blocked_hotkeys: Vec<String>,
    #[serde(default = "default_blocked_apps")]
    pub blocked_apps: Vec<String>,
}

impl CuaConfig {
    pub fn effective_shots_dir(&self) -> PathBuf {
        let trimmed = self.shots_dir.trim();
        if trimmed.is_empty() {
            PathBuf::from(default_shots_dir())
        } else {
            PathBuf::from(trimmed)
        }
    }
}

pub fn project_root() -> PathBuf {
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            if dir.join("config.json").exists() || dir.join("config.example.json").exists() {
                return dir.to_path_buf();
            }
            if let Some(p1) = dir.parent().and_then(|p| p.parent()) {
                if p1.join("config.json").exists() || p1.join("config.example.json").exists() {
                    return p1.to_path_buf();
                }
            }
        }
    }
    env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

pub fn load_config(path: Option<&Path>) -> Result<CuaConfig, String> {
    let p = match path {
        Some(p) => p.to_path_buf(),
        None => {
            let root = project_root();
            let primary = root.join("config.json");
            if primary.exists() {
                primary
            } else {
                root.join("config.example.json")
            }
        }
    };
    let raw = fs::read_to_string(&p).map_err(|e| format!("Failed reading {}: {e}", p.display()))?;
    serde_json::from_str(&raw).map_err(|e| format!("Invalid config JSON {}: {e}", p.display()))
}

pub fn resolve_api_key(cfg: &CuaConfig) -> String {
    if let Ok(k) = env::var("CUA_W_API_KEY")
        .or_else(|_| env::var("OPENAI_API_KEY"))
        .or_else(|_| env::var("CUA_API_KEY"))
    {
        let trimmed = k.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if !cfg.caller_keys_path.trim().is_empty() {
        if let Ok(raw) = fs::read_to_string(&cfg.caller_keys_path) {
            if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&raw) {
                for item in items {
                    if item.get("name").and_then(|v| v.as_str())
                        == Some(cfg.caller_key_name.as_str())
                    {
                        if let Some(sec) = item.get("secret").and_then(|v| v.as_str()) {
                            let t = sec.trim();
                            if !t.is_empty() {
                                return t.to_string();
                            }
                        }
                    }
                }
            }
        }
    }
    String::new()
}

pub fn redact_text(input: &str) -> String {
    const SENSITIVE_MARKERS: &[&str] = &[
        "bearer ",
        "authorization:",
        "api_key=",
        "apikey=",
        "token=",
        "token:",
        "secret=",
        "secret:",
        "cookie:",
        "password=",
        "sk-",
        "ghp_",
        "github_pat_",
    ];
    let mut out = String::with_capacity(input.len());
    for line in input.lines() {
        let low = line.to_lowercase();
        if SENSITIVE_MARKERS.iter().any(|m| low.contains(m)) {
            out.push_str("<REDACTED_LINE>");
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    if !input.ends_with('\n') && out.ends_with('\n') {
        out.pop();
    }
    out
}

fn alias_key(k: &str) -> String {
    match k {
        "control" | "lctrl" | "rctrl" => "ctrl".into(),
        "lalt" | "ralt" => "alt".into(),
        "lshift" | "rshift" => "shift".into(),
        "windows" | "meta" | "super" | "lwin" | "rwin" => "win".into(),
        "escape" => "esc".into(),
        "delete" => "del".into(),
        "return" => "enter".into(),
        other => other.into(),
    }
}

fn is_modifier(k: &str) -> bool {
    matches!(k, "alt" | "ctrl" | "shift" | "win")
}

pub fn normalize_hotkey(modifiers: &[String], key: &str) -> String {
    let mut mods: Vec<String> = Vec::new();
    let mut keys: Vec<String> = Vec::new();

    let mut push_tok = |raw: &str| {
        let t = raw.trim().to_lowercase();
        if t.is_empty() {
            return;
        }
        let canon = alias_key(&t);
        if is_modifier(&canon) {
            mods.push(canon);
        } else {
            keys.push(canon);
        }
    };

    for m in modifiers {
        for tok in m.split(|c: char| c == '+' || c == ',' || c.is_whitespace()) {
            push_tok(tok);
        }
    }
    for tok in key.split(|c: char| c == '+' || c == ',' || c.is_whitespace()) {
        push_tok(tok);
    }

    mods.sort();
    mods.dedup();
    keys.sort();
    keys.dedup();
    mods.extend(keys);
    mods.join("+")
}

pub fn check_app_safety(target: &str, cfg: &CuaConfig) -> Option<String> {
    let low = target.trim().to_lowercase();
    if low.is_empty() {
        return None;
    }
    for ba in &cfg.blocked_apps {
        let b = ba.trim().to_lowercase();
        if !b.is_empty() && low.contains(&b) {
            return Some(format!("Blocked sensitive app target '{target}'"));
        }
    }
    None
}

pub fn check_step_safety(tool: &str, args: &Value, cfg: &CuaConfig) -> Option<String> {
    let t = tool.to_lowercase();
    if t == "press_key" {
        let blocked: HashSet<String> = cfg
            .blocked_hotkeys
            .iter()
            .map(|hk| normalize_hotkey(&[], hk))
            .filter(|hk| !hk.is_empty())
            .collect();
        let mut mods = Vec::new();
        if let Some(arr) = args.get("modifiers").and_then(|v| v.as_array()) {
            for v in arr {
                if let Some(s) = v.as_str() {
                    mods.push(s.to_string());
                }
            }
        } else if let Some(s) = args.get("modifiers").and_then(|v| v.as_str()) {
            mods.push(s.to_string());
        }
        let key = args
            .get("key")
            .or_else(|| args.get("keys"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let hk = normalize_hotkey(&mods, key);
        if !hk.is_empty() && blocked.contains(&hk) {
            return Some(format!("Blocked dangerous hotkey '{hk}'"));
        }
    }
    if matches!(
        t.as_str(),
        "open_app" | "launch_app" | "click" | "type_text"
    ) {
        let target = args
            .get("app")
            .or_else(|| args.get("name"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if let Some(reason) = check_app_safety(target, cfg) {
            return Some(reason);
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafetyKeywordMatch {
    pub keyword: String,
    pub matched_line: String,
}

fn contains_keyword_boundary(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let h_bytes = haystack.as_bytes();
    let n_bytes = needle.as_bytes();
    let check_left = n_bytes.first().is_some_and(u8::is_ascii_alphanumeric);
    let check_right = n_bytes.last().is_some_and(u8::is_ascii_alphanumeric);

    let mut search_from = 0usize;
    while let Some(rel) = haystack[search_from..].find(needle) {
        let start = search_from + rel;
        let end = start + needle.len();
        let left_ok = !check_left || start == 0 || !h_bytes[start - 1].is_ascii_alphanumeric();
        let right_ok =
            !check_right || end == h_bytes.len() || !h_bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        // Advance to next valid UTF-8 char boundary
        let next_step = haystack[start..]
            .chars()
            .next()
            .map(|c| c.len_utf8())
            .unwrap_or(1);
        search_from = start + next_step;
    }
    false
}

/// Scans a UIA tree for safety stop keywords on visible on-screen elements only.
///
/// Ignores zero-area/hidden nodes (lines without `[eN]` bounding boxes) and browser
/// `TabItem` chrome entries so unrelated background tabs or invisible DOM nodes do not
/// trigger false-positive `need_human` stops. ASCII keywords require word boundaries
/// (e.g. `"2fa"` matches `"Enter 2FA code"` but not `"0x2fa9c"`).
pub fn find_safety_stop_keyword(ui_tree: &str, keywords: &[String]) -> Option<SafetyKeywordMatch> {
    let norm_kws: Vec<(&str, String)> = keywords
        .iter()
        .map(|k| (k.as_str(), k.trim().to_lowercase()))
        .filter(|(_, low)| !low.is_empty())
        .collect();
    if norm_kws.is_empty() {
        return None;
    }

    for raw_line in ui_tree.lines() {
        let trimmed = raw_line.trim();
        if !trimmed.starts_with("[e") {
            continue;
        }
        let Some(bracket_end) = trimmed.find("] ") else {
            continue;
        };
        let rest = &trimmed[bracket_end + 2..];
        let role = rest.split_whitespace().next().unwrap_or("");
        if role.eq_ignore_ascii_case("TabItem") {
            continue;
        }
        let semantic = rest.strip_prefix(role).unwrap_or(rest).trim();
        let semantic = if let Some(paren_idx) = semantic.rfind(" (") {
            if semantic.ends_with(')') {
                semantic[..paren_idx].trim()
            } else {
                semantic
            }
        } else {
            semantic
        };
        if semantic.is_empty() {
            continue;
        }
        let low_sem = semantic.to_lowercase();
        for (orig_kw, low_kw) in &norm_kws {
            if contains_keyword_boundary(&low_sem, low_kw) {
                return Some(SafetyKeywordMatch {
                    keyword: (*orig_kw).to_string(),
                    matched_line: trimmed.to_string(),
                });
            }
        }
    }
    None
}

/// Looks up the trimmed UIA tree line for an exact element ID (e.g. `"e12"` -> `[e12] Button "OK" (50.0,40.0)`).
pub fn lookup_element_label(ui_tree: &str, element_id: &str) -> Option<String> {
    let eid = element_id.trim();
    if eid.is_empty() {
        return None;
    }
    let prefix = format!("[{eid}] ");
    for line in ui_tree.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with(&prefix) {
            return Some(trimmed.to_string());
        }
    }
    None
}

/// Produces a redacted, bounded copy of step arguments safe for `trace.jsonl` auditing.
pub fn sanitize_step_args(tool: &str, args: &Value) -> Value {
    let Some(obj) = args.as_object() else {
        return args.clone();
    };
    let mut out = serde_json::Map::with_capacity(obj.len());
    let is_text_tool = matches!(tool.to_lowercase().as_str(), "type_text" | "set_value");
    for (k, v) in obj {
        if let Some(s) = v.as_str() {
            let redacted = redact_text(s);
            if is_text_tool && matches!(k.as_str(), "text" | "value") {
                out.insert(
                    "text_len".to_string(),
                    Value::Number(serde_json::Number::from(s.chars().count())),
                );
                let preview: String = redacted.chars().take(64).collect();
                out.insert(k.clone(), Value::String(preview));
            } else {
                let preview: String = redacted.chars().take(160).collect();
                out.insert(k.clone(), Value::String(preview));
            }
        } else {
            out.insert(k.clone(), v.clone());
        }
    }
    Value::Object(out)
}
