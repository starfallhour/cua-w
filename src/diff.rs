use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize)]
pub struct PruneStats {
    pub raw_chars: usize,
    pub pruned_chars: usize,
    pub saved_pct: i32,
    pub raw_tokens_est: usize,
    pub pruned_tokens_est: usize,
}

/// Zero-dependency approximate token counter (~4 ASCII bytes/tok, ~1.5 non-ASCII chars/tok).
pub fn estimate_tokens(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let mut ascii_bytes = 0usize;
    let mut non_ascii_chars = 0usize;
    for ch in text.chars() {
        if ch.is_ascii() {
            ascii_bytes += 1;
        } else {
            non_ascii_chars += 1;
        }
    }
    let ascii_toks = ascii_bytes.div_ceil(4);
    let non_ascii_toks = (non_ascii_chars * 2).div_ceil(3);
    (ascii_toks + non_ascii_toks).max(1)
}

/// Strips zero-width format characters and collapses internal whitespace runs to single spaces.
fn normalize_line_tokens(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = false;
    for ch in s.chars() {
        if matches!(ch, '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}') {
            continue;
        }
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out.trim().to_string()
}

const KEEP_ROLES: &[&str] = &[
    "button",
    "link",
    "hyperlink",
    "edit",
    "textbox",
    "combobox",
    "checkbox",
    "radiobutton",
    "menuitem",
    "tabitem",
    "listitem",
    "treeitem",
    "document",
    "window",
    "dialog",
    "toolbar",
    "menubar",
    "slider",
    "spinner",
    "heading",
    "text",
    "static",
    "image",
    "table",
    "cell",
    "row",
];

fn contains_keep_role(low: &str) -> bool {
    low.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| !tok.is_empty() && KEEP_ROLES.contains(&tok))
}

pub fn prune_uia_tree(raw: &str, max_chars: usize) -> (String, PruneStats) {
    let raw_chars = raw.len();
    let raw_tokens_est = estimate_tokens(raw);
    if raw.is_empty() {
        return (
            String::new(),
            PruneStats {
                raw_chars: 0,
                pruned_chars: 0,
                saved_pct: 0,
                raw_tokens_est: 0,
                pruned_tokens_est: 0,
            },
        );
    }

    let mut kept: Vec<String> = Vec::new();
    let mut prev_line = String::new();

    for line in raw.lines() {
        let trimmed = normalize_line_tokens(line);
        if trimmed.is_empty() {
            continue;
        }
        let low = trimmed.to_lowercase();
        if matches!(
            low.as_str(),
            "group"
                | "pane"
                | "custom"
                | "generic"
                | "region"
                | "separator"
                | "scrollbar"
                | "thumb"
        ) {
            continue;
        }
        let has_signal = low.contains("id=")
            || low.contains("[e")
            || trimmed.contains('"')
            || trimmed.contains('\'')
            || low.contains("http")
            || contains_keep_role(&low);
        if !has_signal && trimmed.len() < 12 {
            continue;
        }
        let indent = line.len() - line.trim_start_matches(' ').len();
        let compact_indent = " ".repeat((indent / 2).min(4));
        let compact = format!("{compact_indent}{trimmed}");
        if compact == prev_line {
            continue;
        }
        prev_line = compact.clone();
        kept.push(compact);
    }

    let mut out = kept.join("\n");
    if out.len() > max_chars {
        let mut end = max_chars;
        while end > 0 && !out.is_char_boundary(end) {
            end -= 1;
        }
        let dropped = out.len() - end;
        out.truncate(end);
        out.push_str(&format!("\n... [pruned-truncated {dropped} chars]"));
    }

    let saved_pct = if raw_chars > 0 {
        (((1.0 - (out.len() as f64 / raw_chars as f64)) * 100.0).round()) as i32
    } else {
        0
    };
    let pruned_tokens_est = estimate_tokens(&out);
    let stats = PruneStats {
        raw_chars,
        pruned_chars: out.len(),
        saved_pct,
        raw_tokens_est,
        pruned_tokens_est,
    };
    (out, stats)
}

/// Compresses recent turn history JSON records into a compact single-line telegraph summary
/// (cuts ~65-75% tokens compared to dumping raw JSON history every turn).
pub fn format_compact_history(history: &[Value], max_turns: usize) -> String {
    if history.is_empty() || max_turns == 0 {
        return "none".to_string();
    }
    let start = history.len().saturating_sub(max_turns);
    let mut parts: Vec<String> = Vec::with_capacity(history.len() - start);
    for rec in &history[start..] {
        let turn = rec.get("turn").and_then(|v| v.as_u64()).unwrap_or(0);
        let mut step_strs: Vec<String> = Vec::new();
        if let Some(results) = rec.get("results").and_then(|v| v.as_array()) {
            for r in results {
                let tool = r.get("tool").and_then(|v| v.as_str()).unwrap_or("step");
                let ok = r.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
                if ok {
                    step_strs.push(format!("{tool}:ok"));
                } else {
                    let err = r
                        .get("error")
                        .and_then(|v| v.as_str())
                        .unwrap_or("err")
                        .chars()
                        .take(32)
                        .collect::<String>();
                    step_strs.push(format!("{tool}:err({err})"));
                }
            }
        }
        if step_strs.is_empty() {
            if let Some(thought) = rec.get("thought").and_then(|v| v.as_str()) {
                let short: String = thought.chars().take(40).collect();
                parts.push(format!("T{turn}:{short}"));
            } else {
                parts.push(format!("T{turn}:noop"));
            }
        } else {
            parts.push(format!("T{turn}:{}", step_strs.join(",")));
        }
    }
    parts.join(" | ")
}

/// Fast line-multiset incremental UIA diff: returns (payload, changed_ratio, used_diff).
pub fn compute_uia_diff(prev: &str, curr: &str, unchanged_threshold: f64) -> (String, f64, bool) {
    if prev.is_empty() {
        return (curr.to_string(), 1.0, false);
    }
    let prev_lines: Vec<&str> = prev
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect();
    let curr_lines: Vec<&str> = curr
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect();
    if curr_lines.is_empty() {
        return (String::new(), 1.0, false);
    }

    let mut prev_freq: HashMap<&str, usize> = HashMap::with_capacity(prev_lines.len());
    for &l in &prev_lines {
        *prev_freq.entry(l).or_insert(0) += 1;
    }
    let mut curr_freq: HashMap<&str, usize> = HashMap::with_capacity(curr_lines.len());
    for &l in &curr_lines {
        *curr_freq.entry(l).or_insert(0) += 1;
    }

    let mut common = 0usize;
    for (&l, &cnt) in &curr_freq {
        if let Some(&pcnt) = prev_freq.get(l) {
            common += cnt.min(pcnt);
        }
    }
    let denom = prev_lines.len().max(curr_lines.len()).max(1);
    let similarity = common as f64 / denom as f64;
    let changed_ratio = ((1.0 - similarity) * 1000.0).round() / 1000.0;

    if similarity < unchanged_threshold {
        return (curr.to_string(), changed_ratio, false);
    }

    let mut diff_lines = vec![format!(
        "[UIA DIFF vs prev turn | similarity={similarity:.2}]"
    )];

    let mut curr_rem = curr_freq.clone();
    let mut rem_shown = 0usize;
    let mut rem_omitted = 0usize;
    for &l in &prev_lines {
        if let Some(c) = curr_rem.get_mut(l) {
            if *c > 0 {
                *c -= 1;
                continue;
            }
        }
        if rem_shown < 40 {
            diff_lines.push(format!("- {l}"));
            rem_shown += 1;
        } else {
            rem_omitted += 1;
        }
    }
    if rem_omitted > 0 {
        diff_lines.push(format!("... (-{rem_omitted} removed lines omitted)"));
    }

    let mut prev_rem = prev_freq;
    let mut add_shown = 0usize;
    let mut add_omitted = 0usize;
    for &l in &curr_lines {
        if let Some(c) = prev_rem.get_mut(l) {
            if *c > 0 {
                *c -= 1;
                continue;
            }
        }
        if add_shown < 80 {
            diff_lines.push(format!("+ {l}"));
            add_shown += 1;
        } else {
            add_omitted += 1;
        }
    }
    if add_omitted > 0 {
        diff_lines.push(format!("... (+{add_omitted} added lines omitted)"));
    }

    if diff_lines.len() == 1 {
        diff_lines.push("(no UI tree changes)".to_string());
    }
    let diff_text = diff_lines.join("\n");
    if (diff_text.len() as f64) < (curr.len() as f64) * 0.85 {
        (diff_text, changed_ratio, true)
    } else {
        (curr.to_string(), changed_ratio, false)
    }
}
