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
        }
    }
}

fn default_vision_mode() -> String { "auto".to_string() }
fn default_min_uia_chars() -> usize { 300 }
fn default_true() -> bool { true }
fn default_ui_max_chars() -> usize { 5000 }
fn default_diff_thresh() -> f64 { 0.55 }
fn default_max_batch() -> usize { 6 }
fn default_api_url() -> String { "http://127.0.0.1:8080/v1".to_string() }
fn default_caller_keys() -> String { String::new() }
fn default_caller_name() -> String { String::new() }
fn default_model() -> String { "gpt-4o-mini".to_string() }
fn default_temp() -> f64 { 0.1 }
fn default_max_tokens() -> u32 { 512 }
fn default_timeout() -> u64 { 60 }
fn default_app() -> String { "Microsoft Edge".to_string() }
fn default_max_steps() -> usize { 15 }
fn default_step_delay() -> f64 { 0.5 }
fn default_batch_delay() -> f64 { 0.12 }
fn default_shots_dir() -> String {
    env::temp_dir()
        .join("cua-w-shots")
        .to_string_lossy()
        .to_string()
}
fn default_prompt_file() -> String { "prompts/system_prompt.md".to_string() }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CuaConfig {
    #[serde(default = "default_api_url")]
    pub api_base_url: String,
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
    #[serde(default)]
    pub safety_stop_keywords: Vec<String>,
    #[serde(default)]
    pub blocked_hotkeys: Vec<String>,
    #[serde(default)]
    pub blocked_apps: Vec<String>,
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
                    if item.get("name").and_then(|v| v.as_str()) == Some(cfg.caller_key_name.as_str()) {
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
    let mut out = String::with_capacity(input.len());
    for line in input.lines() {
        let low = line.to_lowercase();
        if low.contains("bearer ") || low.contains("api_key=") || low.contains("cookie:") || low.contains("password=") {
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

pub fn normalize_hotkey(modifiers: &[String], key: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    for m in modifiers {
        for tok in m.split(|c: char| c == '+' || c == ',' || c.is_whitespace()) {
            let t = tok.trim().to_lowercase();
            if !t.is_empty() {
                parts.push(alias_key(&t));
            }
        }
    }
    for tok in key.split('+') {
        let t = tok.trim().to_lowercase();
        if !t.is_empty() {
            parts.push(alias_key(&t));
        }
    }
    if parts.len() > 1 {
        let last = parts.pop().unwrap();
        parts.sort();
        parts.push(last);
    }
    parts.join("+")
}

fn alias_key(k: &str) -> String {
    match k {
        "control" => "ctrl".into(),
        "windows" | "meta" | "super" => "win".into(),
        "escape" => "esc".into(),
        "delete" => "del".into(),
        other => other.into(),
    }
}

pub fn check_step_safety(tool: &str, args: &Value, cfg: &CuaConfig) -> Option<String> {
    let t = tool.to_lowercase();
    if t == "press_key" {
        let blocked: HashSet<String> = cfg
            .blocked_hotkeys
            .iter()
            .map(|hk| normalize_hotkey(&[], hk))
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
    if matches!(t.as_str(), "open_app" | "launch_app" | "click" | "type_text") {
        let target = args
            .get("app")
            .or_else(|| args.get("name"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_lowercase();
        for ba in &cfg.blocked_apps {
            let b = ba.to_lowercase();
            if !b.is_empty() && target.contains(&b) {
                return Some(format!("Blocked sensitive app target '{target}'"));
            }
        }
    }
    None
}
