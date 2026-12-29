use serde::Serialize;
use std::collections::HashSet;

#[derive(Debug, Clone, Serialize)]
pub struct PruneStats {
    pub raw_chars: usize,
    pub pruned_chars: usize,
    pub saved_pct: i32,
}

const KEEP_ROLES: &[&str] = &[
    "button", "link", "hyperlink", "edit", "textbox", "combobox", "checkbox",
    "radiobutton", "menuitem", "tabitem", "listitem", "treeitem", "document",
    "window", "dialog", "toolbar", "menubar", "slider", "spinner", "heading",
    "text", "static", "image", "table", "cell", "row",
];

pub fn prune_uia_tree(raw: &str, max_chars: usize) -> (String, PruneStats) {
    let raw_chars = raw.len();
    if raw.is_empty() {
        return (
            String::new(),
            PruneStats {
                raw_chars: 0,
                pruned_chars: 0,
                saved_pct: 0,
            },
        );
    }

    let mut kept: Vec<String> = Vec::new();
    let mut prev_line = String::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let low = trimmed.to_lowercase();
        if matches!(
            low.as_str(),
            "group" | "pane" | "custom" | "generic" | "region" | "separator" | "scrollbar" | "thumb"
        ) {
            continue;
        }
        let has_signal = low.contains("id=")
            || low.contains("[e")
            || trimmed.contains('"')
            || trimmed.contains('\'')
            || low.contains("http")
            || KEEP_ROLES.iter().any(|r| low.contains(r));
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
    let stats = PruneStats {
        raw_chars,
        pruned_chars: out.len(),
        saved_pct,
    };
    (out, stats)
}

/// Fast line-set incremental UIA diff: returns (payload, changed_ratio, used_diff).
pub fn compute_uia_diff(prev: &str, curr: &str, unchanged_threshold: f64) -> (String, f64, bool) {
    if prev.is_empty() {
        return (curr.to_string(), 1.0, false);
    }
    let prev_lines: Vec<&str> = prev.lines().map(|l| l.trim()).filter(|l| !l.is_empty()).collect();
    let curr_lines: Vec<&str> = curr.lines().map(|l| l.trim()).filter(|l| !l.is_empty()).collect();
    if curr_lines.is_empty() {
        return (String::new(), 1.0, false);
    }

    let prev_set: HashSet<&str> = prev_lines.iter().copied().collect();
    let curr_set: HashSet<&str> = curr_lines.iter().copied().collect();

    let common = curr_set.intersection(&prev_set).count();
    let denom = prev_set.len().max(curr_set.len()).max(1);
    let similarity = common as f64 / denom as f64;
    let changed_ratio = ((1.0 - similarity) * 1000.0).round() / 1000.0;

    if similarity < unchanged_threshold {
        return (curr.to_string(), changed_ratio, false);
    }

    let mut diff_lines = vec![format!("[UIA DIFF vs prev turn | similarity={similarity:.2}]")];
    let mut rem_count = 0usize;
    for l in &prev_lines {
        if !curr_set.contains(l) && rem_count < 40 {
            diff_lines.push(format!("- {l}"));
            rem_count += 1;
        }
    }
    let mut add_count = 0usize;
    for l in &curr_lines {
        if !prev_set.contains(l) && add_count < 80 {
            diff_lines.push(format!("+ {l}"));
            add_count += 1;
        }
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
