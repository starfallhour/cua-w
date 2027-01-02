#[cfg(not(windows))]
fn main() {
    eprintln!("cua-w CLI requires Windows.");
    std::process::exit(1);
}

#[cfg(windows)]
mod mcp;

#[cfg(windows)]
use cua_w::{config, png_enc};

#[cfg(windows)]
pub use win_main::{exec_apps_json, exec_health_json, exec_run_task, exec_state_with_png, RunOpts};

#[cfg(windows)]
fn main() {
    win_main::run_cli();
}

#[cfg(windows)]
mod win_main {
    use crate::mcp;
    use cua_w::backend::Win32Backend;
    use cua_w::bench::{run_bench_with_backend, BenchOpts};
    use cua_w::config::{
        check_app_safety, check_step_safety, find_safety_stop_keyword, load_config,
        lookup_element_label, normalize_hotkey, project_root, redact_text, sanitize_step_args,
        CuaConfig,
    };
    use cua_w::diff::{
        self, compute_uia_diff, estimate_tokens, format_compact_history, prune_uia_tree,
    };
    use cua_w::llm::{call_llm_vision_cached, check_llm_models};
    use cua_w::png_enc::frame_hash_64;
    use cua_w::win32;
    use cua_w::{truncate_utf8, validate_norm_coords};
    use serde_json::{json, Value};
    use std::env;
    use std::fs::{self, OpenOptions};
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    pub struct RunOpts {
        pub goal: String,
        pub app: Option<String>,
        pub model: Option<String>,
        pub max_steps: Option<usize>,
        pub vision: Option<String>,
        pub dry_run: bool,
        pub ignore_safety_keywords: bool,
    }

    struct AsyncFileWriter {
        tx: Option<mpsc::Sender<(PathBuf, Vec<u8>)>>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl AsyncFileWriter {
        fn new() -> Self {
            let (tx, rx) = mpsc::channel::<(PathBuf, Vec<u8>)>();
            let handle = thread::spawn(move || {
                while let Ok((path, bytes)) = rx.recv() {
                    if let Some(parent) = path.parent() {
                        let _ = fs::create_dir_all(parent);
                    }
                    let _ = fs::write(&path, &bytes);
                }
            });
            Self {
                tx: Some(tx),
                handle: Some(handle),
            }
        }

        fn write(&self, path: PathBuf, bytes: Vec<u8>) {
            if let Some(tx) = &self.tx {
                let _ = tx.send((path, bytes));
            }
        }
    }

    impl Drop for AsyncFileWriter {
        fn drop(&mut self) {
            drop(self.tx.take());
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }

    fn unix_ms() -> u128 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    }

    // truncate_utf8 and validate_norm_coords are provided by cua_w.

    pub fn exec_health_json(cfg: &CuaConfig, model_override: Option<&str>) -> (bool, Value) {
        let t0 = Instant::now();
        let wins = win32::list_windows();
        let win32_ms = t0.elapsed().as_millis() as u64;
        let target_model = model_override.unwrap_or(&cfg.model);
        let (llm_ok, model_count, model_avail, llm_err) = match check_llm_models(cfg, target_model)
        {
            Ok((cnt, avail)) => (true, cnt, avail, String::new()),
            Err(e) => (false, 0, false, e),
        };
        let val = json!({
            "engine": "rust-native-win32",
            "version": env!("CARGO_PKG_VERSION"),
            "win32_ok": true,
            "visible_windows": wins.len(),
            "win32_enum_ms": win32_ms,
            "llm_ok": llm_ok,
            "llm_model_count": model_count,
            "model": target_model,
            "target_model_available": model_avail,
            "llm_error": llm_err,
            "efficiency": cfg.efficiency,
        });
        (llm_ok, val)
    }

    pub fn exec_apps_json() -> Value {
        let t0 = Instant::now();
        let wins = win32::list_windows();
        json!({
            "ok": true,
            "elapsed_ms": t0.elapsed().as_millis() as u64,
            "count": wins.len(),
            "windows": wins
        })
    }

    pub fn exec_state_with_png(
        cfg: &CuaConfig,
        app: &str,
        max_chars_override: Option<usize>,
        raw_tree: bool,
    ) -> Result<(Value, Vec<u8>), String> {
        let t0 = Instant::now();
        let win = win32::resolve_target_window(app, None)?;
        let ((cap_res, cap_ms), (uia, uia_ms)) = thread::scope(|s| {
            let max_w = cfg.efficiency.screenshot_max_width;
            let cap_handle = s.spawn(move || {
                let t_cap = Instant::now();
                let res = win32::capture_window_png_scaled(win.hwnd, max_w);
                (res, t_cap.elapsed().as_millis() as u64)
            });
            let t_uia = Instant::now();
            let uia = win32::walk_uia_tree(win.hwnd, win.rect, 1500).unwrap_or_default();
            let uia_ms = t_uia.elapsed().as_millis() as u64;
            let cap = cap_handle
                .join()
                .unwrap_or_else(|_| (Err("capture thread panicked".to_string()), 0));
            (cap, (uia, uia_ms))
        });
        let (png, w, h) = cap_res?;

        let shots_dir = cfg.effective_shots_dir();
        let img_path = shots_dir.join(format!("state_{}_{}.png", unix_ms(), std::process::id()));
        let max_chars = max_chars_override.unwrap_or(cfg.efficiency.ui_tree_max_chars);

        let (tree_out, stats) = thread::scope(|s| {
            let write_handle = s.spawn(|| {
                let _ = fs::create_dir_all(&shots_dir);
                let _ = fs::write(&img_path, &png);
            });
            let clean_raw = redact_text(&uia.tree_text);
            let out = if !raw_tree && cfg.efficiency.prune_uia_tree {
                prune_uia_tree(&clean_raw, max_chars)
            } else {
                let mut st_str = clean_raw.clone();
                truncate_utf8(&mut st_str, max_chars);
                let raw_toks = estimate_tokens(&clean_raw);
                let pruned_toks = estimate_tokens(&st_str);
                let st = diff::PruneStats {
                    raw_chars: clean_raw.len(),
                    pruned_chars: st_str.len(),
                    saved_pct: 0,
                    raw_tokens_est: raw_toks,
                    pruned_tokens_est: pruned_toks,
                };
                (st_str, st)
            };
            let _ = write_handle.join();
            out
        });

        let val = json!({
            "ok": true,
            "app": app,
            "window": win,
            "image_path": img_path.to_string_lossy(),
            "image_size": [w, h],
            "png_bytes": png.len(),
            "uia_nodes": uia.node_count,
            "uia_stats": stats,
            "timing_ms": {
                "capture": cap_ms,
                "uia_walk": uia_ms,
                "total": t0.elapsed().as_millis() as u64
            },
            "ui_tree": tree_out
        });
        Ok((val, png))
    }

    pub fn exec_state_json(
        cfg: &CuaConfig,
        app: &str,
        max_chars_override: Option<usize>,
        raw_tree: bool,
    ) -> Result<Value, String> {
        exec_state_with_png(cfg, app, max_chars_override, raw_tree).map(|(val, _)| val)
    }

    fn normalize_steps(decision: &Value, max_batch: usize) -> Vec<(String, Value)> {
        let mut out = Vec::new();
        if let Some(arr) = decision.get("steps").and_then(|v| v.as_array()) {
            for item in arr.iter().take(max_batch) {
                if let Some(tool) = item.get("tool").and_then(|v| v.as_str()) {
                    if !tool.eq_ignore_ascii_case("none") {
                        let args = item.get("arguments").cloned().unwrap_or_else(|| json!({}));
                        out.push((tool.to_string(), args));
                    }
                }
            }
            return out;
        }
        if let Some(tool) = decision.get("tool").and_then(|v| v.as_str()) {
            if !tool.eq_ignore_ascii_case("none") {
                let args = decision
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                out.push((tool.to_string(), args));
            }
        }
        out
    }

    pub fn exec_run_task(cfg: &CuaConfig, opts: RunOpts) -> (i32, Value) {
        let app = opts.app.unwrap_or_else(|| cfg.default_app.clone());
        let model = opts.model.unwrap_or_else(|| cfg.model.clone());
        let max_steps = opts.max_steps.unwrap_or(cfg.max_steps);
        let vision_mode = opts
            .vision
            .unwrap_or_else(|| cfg.efficiency.vision_mode.clone())
            .to_lowercase();
        let max_batch = if cfg.efficiency.enable_action_batching {
            cfg.efficiency.max_batch_steps
        } else {
            1
        };

        let run_id = format!("run_{}_{}", unix_ms(), std::process::id());
        if let Some(reason) = check_app_safety(&app, cfg) {
            return (
                2,
                json!({"run_id": run_id, "status": "need_human", "app": app, "summary": reason}),
            );
        }

        let prompt_path = project_root().join(&cfg.system_prompt_file);
        let system_prompt = fs::read_to_string(&prompt_path).unwrap_or_else(|_| {
            "You are a Windows native CUA. Return compact JSON with status, thought, steps."
                .to_string()
        });

        let run_dir = cfg.effective_shots_dir().join(&run_id);
        let _ = fs::create_dir_all(&run_dir);
        let trace_path = run_dir.join("trace.jsonl");
        let shot_writer = AsyncFileWriter::new();

        let mut models_to_try = vec![model.clone()];
        for m in &cfg.fallback_models {
            if m != &model {
                models_to_try.push(m.clone());
            }
        }

        let win = match win32::resolve_target_window(&app, None) {
            Ok(w) => w,
            Err(e) => {
                return (
                    1,
                    json!({"run_id": run_id, "status": "error", "summary": e}),
                );
            }
        };

        let static_prefix = format!("Goal: {}\nTarget app: {}", opts.goal, app);
        let kv_prefix_tokens_est =
            estimate_tokens(&system_prompt) + estimate_tokens(&static_prefix);

        let mut history: Vec<Value> = Vec::new();
        let mut prev_pruned_ui = String::new();
        let mut last_sent_img_hash: Option<u64> = None;
        let mut last_action_ts = Instant::now();
        let mut force_vision_next = true;
        let mut total_actions = 0usize;
        let mut images_sent = 0usize;
        let mut images_skipped = 0usize;
        let mut images_deduped = 0usize;
        let mut prompt_tokens_est_total = 0usize;
        let mut final_status = "max_steps_reached".to_string();
        let mut final_summary = format!("Reached max_steps={max_steps} without completion.");

        for turn in 1..=max_steps {
            let active_win = win32::resolve_active_target(&win);
            if let Some(reason) = check_app_safety(&active_win.title, cfg)
                .or_else(|| check_app_safety(&active_win.process, cfg))
            {
                final_status = "need_human".to_string();
                final_summary = format!("Safety gate at turn {turn}: {reason}");
                append_trace(&trace_path, &json!({"turn": turn, "blocked": reason}));
                break;
            }

            let predict_img = cfg.include_screenshot
                && (vision_mode == "always" || (vision_mode != "never" && force_vision_next));
            let max_w = cfg.efficiency.screenshot_max_width;
            let (uia, pre_cap) = if predict_img {
                thread::scope(|s| {
                    let cap_handle =
                        s.spawn(move || win32::capture_window_png_scaled(active_win.hwnd, max_w));
                    let uia = win32::walk_uia_tree(active_win.hwnd, active_win.rect, 1500)
                        .unwrap_or_default();
                    let cap = cap_handle
                        .join()
                        .unwrap_or_else(|_| Err("capture thread panicked".to_string()));
                    (uia, Some(cap))
                })
            } else {
                (
                    win32::walk_uia_tree(active_win.hwnd, active_win.rect, 1500)
                        .unwrap_or_default(),
                    None,
                )
            };
            let raw_ui = redact_text(&uia.tree_text);

            if !opts.ignore_safety_keywords {
                if let Some(hit) = find_safety_stop_keyword(&raw_ui, &cfg.safety_stop_keywords) {
                    final_status = "need_human".to_string();
                    final_summary = format!(
                        "Safety stop triggered at turn {turn}: detected '{}' on visible UI element: {}",
                        hit.keyword, hit.matched_line
                    );
                    append_trace(
                        &trace_path,
                        &json!({
                            "turn": turn,
                            "safety_stop": hit.keyword,
                            "matched_line": hit.matched_line,
                            "window": {
                                "title": redact_text(&active_win.title),
                                "process": active_win.process
                            }
                        }),
                    );
                    break;
                }
            }

            let (pruned_ui, uia_stats) = if cfg.efficiency.prune_uia_tree {
                prune_uia_tree(&raw_ui, cfg.efficiency.ui_tree_max_chars)
            } else {
                let mut s = raw_ui.clone();
                truncate_utf8(&mut s, cfg.efficiency.ui_tree_max_chars);
                let pruned_len = s.len();
                let raw_toks = estimate_tokens(&raw_ui);
                let pruned_toks = estimate_tokens(&s);
                (
                    s,
                    diff::PruneStats {
                        raw_chars: raw_ui.len(),
                        pruned_chars: pruned_len,
                        saved_pct: 0,
                        raw_tokens_est: raw_toks,
                        pruned_tokens_est: pruned_toks,
                    },
                )
            };

            let (ui_payload, changed_ratio, used_diff) =
                if cfg.efficiency.diff_mode && !prev_pruned_ui.is_empty() {
                    compute_uia_diff(
                        &prev_pruned_ui,
                        &pruned_ui,
                        cfg.efficiency.diff_unchanged_threshold,
                    )
                } else {
                    (pruned_ui.clone(), 1.0, false)
                };
            prev_pruned_ui = pruned_ui.clone();

            let send_img = cfg.include_screenshot
                && match vision_mode.as_str() {
                    "always" => true,
                    "never" => false,
                    _ => {
                        force_vision_next
                            || pruned_ui.len() < cfg.efficiency.min_uia_chars_for_text_only
                    }
                };
            force_vision_next = false;

            let mut image_deduped = false;
            let png_opt = if send_img {
                let cap_result = pre_cap
                    .unwrap_or_else(|| win32::capture_window_png_scaled(active_win.hwnd, max_w));
                match cap_result {
                    Ok((png, _, _)) => {
                        let hash = frame_hash_64(&png);
                        let is_dup = cfg.efficiency.dedup_unchanged_screenshot
                            && vision_mode != "always"
                            && last_sent_img_hash == Some(hash);
                        if is_dup {
                            image_deduped = true;
                            images_skipped += 1;
                            images_deduped += 1;
                            None
                        } else {
                            last_sent_img_hash = Some(hash);
                            let img_file = run_dir.join(format!("turn_{turn:02}.png"));
                            shot_writer.write(img_file, png.clone());
                            images_sent += 1;
                            Some(png)
                        }
                    }
                    Err(_) => {
                        images_skipped += 1;
                        None
                    }
                }
            } else {
                images_skipped += 1;
                None
            };

            let elapsed_ms = if turn > 1 {
                last_action_ts.elapsed().as_millis() as u64
            } else {
                0
            };
            let compact_hist =
                format_compact_history(&history, cfg.efficiency.compact_history_turns);
            let img_flag = if png_opt.is_some() {
                "1"
            } else if image_deduped {
                "0(same)"
            } else {
                "0"
            };
            let dynamic_msg = format!(
                "Win: \"{}\" | T{turn}/{max_steps} dt={elapsed_ms}ms chg={changed_ratio} img={img_flag}\nHist: {compact_hist}\nUI({}):\n{ui_payload}",
                active_win.title,
                if used_diff { "diff" } else { "pruned" },
            );
            prompt_tokens_est_total += kv_prefix_tokens_est + estimate_tokens(&dynamic_msg);

            let mut decision_opt: Option<(Value, String, u64)> = None;
            let mut last_err = String::new();
            for cand in &models_to_try {
                match call_llm_vision_cached(
                    cfg,
                    cand,
                    &system_prompt,
                    Some(&static_prefix),
                    &dynamic_msg,
                    png_opt.as_deref(),
                ) {
                    Ok((dec, _, ms)) => {
                        decision_opt = Some((dec, cand.clone(), ms));
                        break;
                    }
                    Err(e) => last_err = format!("{cand}: {e}"),
                }
            }
            let Some((decision, used_model, llm_ms)) = decision_opt else {
                final_status = "error".to_string();
                final_summary = format!("All vision models failed: {last_err}");
                break;
            };

            let status = decision
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("error")
                .to_lowercase();
            let thought = redact_text(
                decision
                    .get("thought")
                    .and_then(|v| v.as_str())
                    .unwrap_or(""),
            );
            let need_vision = decision
                .get("need_vision")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let steps = normalize_steps(&decision, max_batch);

            if opts.dry_run {
                final_status = "dry_run".to_string();
                final_summary = format!("Planned turn 1 ({} steps): {thought}", steps.len());
                append_trace(
                    &trace_path,
                    &json!({"turn": turn, "model": used_model, "llm_ms": llm_ms, "dry_run": true, "steps": steps, "uia_stats": uia_stats}),
                );
                break;
            }

            if matches!(status.as_str(), "done" | "need_human" | "error") {
                final_status = status;
                final_summary = redact_text(
                    decision
                        .get("summary")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&thought),
                );
                append_trace(
                    &trace_path,
                    &json!({"turn": turn, "model": used_model, "llm_ms": llm_ms, "status": final_status, "summary": final_summary}),
                );
                break;
            }

            if need_vision && steps.is_empty() {
                force_vision_next = true;
                last_sent_img_hash = None;
                append_trace(
                    &trace_path,
                    &json!({"turn": turn, "model": used_model, "llm_ms": llm_ms, "need_vision_retry": true}),
                );
                thread::sleep(Duration::from_millis(100));
                continue;
            }

            let mut exec_results: Vec<Value> = Vec::new();
            let mut blocked: Option<String> = None;
            for (idx, (st_tool, st_args)) in steps.iter().enumerate() {
                if let Some(reason) = check_step_safety(st_tool, st_args, cfg) {
                    blocked = Some(reason);
                    break;
                }
                let step_res = execute_native_step(
                    active_win.hwnd,
                    st_tool,
                    st_args,
                    &raw_ui,
                    &uia.element_centers,
                    &uia.element_screen_pts,
                    cfg.step_delay_s,
                );
                total_actions += 1;
                let safe_args = sanitize_step_args(st_tool, st_args);
                match step_res {
                    Ok(resolved) => {
                        exec_results.push(json!({
                            "tool": st_tool,
                            "ok": true,
                            "args": safe_args,
                            "resolved": resolved
                        }));
                        if matches!(
                            st_tool.to_lowercase().as_str(),
                            "open_url" | "click" | "double_click" | "perform_action"
                        ) {
                            force_vision_next = true;
                        }
                    }
                    Err(err_msg) => {
                        exec_results.push(json!({
                            "tool": st_tool,
                            "ok": false,
                            "args": safe_args,
                            "error": err_msg
                        }));
                        force_vision_next = true;
                        break;
                    }
                }
                if idx + 1 < steps.len() {
                    let batch_ms = (cfg.batch_step_delay_s.max(0.02) * 1000.0).round() as u64;
                    win32::wait_window_idle(active_win.hwnd, batch_ms);
                }
            }

            if let Some(reason) = blocked {
                final_status = "need_human".to_string();
                final_summary = format!("Safety gate blocked step at turn {turn}: {reason}");
                append_trace(&trace_path, &json!({"turn": turn, "blocked": reason}));
                break;
            }

            last_action_ts = Instant::now();
            let settle_ms = (cfg.step_delay_s.max(0.04) * 1000.0).round() as u64;
            win32::wait_window_idle(active_win.hwnd, settle_ms);
            history.push(json!({"turn": turn, "thought": thought, "results": exec_results}));
            append_trace(
                &trace_path,
                &json!({
                    "turn": turn,
                    "model": used_model,
                    "llm_ms": llm_ms,
                    "thought": thought,
                    "changed_ratio": changed_ratio,
                    "window": {
                        "title": redact_text(&active_win.title),
                        "process": active_win.process
                    },
                    "image_sent": png_opt.is_some(),
                    "image_deduped": image_deduped,
                    "used_diff": used_diff,
                    "uia_stats": uia_stats,
                    "results": exec_results
                }),
            );
        }

        let code = match final_status.as_str() {
            "done" | "dry_run" => 0,
            "need_human" => 2,
            _ => 1,
        };
        let out = json!({
            "engine": "rust-native-win32",
            "run_id": run_id,
            "status": final_status,
            "app": app,
            "llm_turns": history.len(),
            "actions_executed": total_actions,
            "images_sent": images_sent,
            "images_skipped": images_skipped,
            "images_deduped": images_deduped,
            "kv_prefix_tokens_est": kv_prefix_tokens_est,
            "prompt_tokens_est_total": prompt_tokens_est_total,
            "summary": final_summary,
            "trace_path": trace_path.to_string_lossy()
        });
        (code, out)
    }

    fn execute_native_step(
        hwnd: isize,
        tool: &str,
        args: &Value,
        raw_ui: &str,
        element_centers: &std::collections::HashMap<String, (f64, f64)>,
        element_screen_pts: &std::collections::HashMap<String, (i32, i32)>,
        default_wait_s: f64,
    ) -> Result<Value, String> {
        match tool.to_lowercase().as_str() {
            "click" | "perform_action" | "double_click" => {
                let right = args.get("button").and_then(|v| v.as_str()) == Some("right");
                let button = if right { "right" } else { "left" };
                let is_double = tool.eq_ignore_ascii_case("double_click")
                    || args
                        .get("double")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                if let Some(eid) = args.get("element_id").and_then(|v| v.as_str()) {
                    let target = lookup_element_label(raw_ui, eid);
                    if let Some(&(px, py)) = element_screen_pts.get(eid) {
                        win32::click_screen_pt(hwnd, px, py, right)?;
                        if is_double {
                            thread::sleep(Duration::from_millis(45));
                            win32::click_screen_pt(hwnd, px, py, right)?;
                        }
                        let norm = element_centers.get(eid).map(|&(nx, ny)| {
                            json!([(nx * 10.0).round() / 10.0, (ny * 10.0).round() / 10.0])
                        });
                        return Ok(json!({
                            "via": "element_screen_pt",
                            "element_id": eid,
                            "target": target,
                            "norm_xy": norm,
                            "screen_xy": [px, py],
                            "button": button,
                            "double": is_double
                        }));
                    }
                    let parts: Vec<&str> = eid.split(',').collect();
                    if parts.len() == 2 {
                        if let (Ok(x), Ok(y)) = (
                            parts[0].trim().parse::<f64>(),
                            parts[1].trim().parse::<f64>(),
                        ) {
                            let (vx, vy) = validate_norm_coords(x, y)?;
                            win32::click_normalized(hwnd, vx, vy, right)?;
                            if is_double {
                                thread::sleep(Duration::from_millis(45));
                                win32::click_normalized(hwnd, vx, vy, right)?;
                            }
                            return Ok(json!({
                                "via": "element_id_coords",
                                "element_id": eid,
                                "norm_xy": [vx, vy],
                                "button": button,
                                "double": is_double
                            }));
                        }
                    }
                    if let Some(&(x, y)) = element_centers.get(eid) {
                        let (vx, vy) = validate_norm_coords(x, y)?;
                        win32::click_normalized(hwnd, vx, vy, right)?;
                        if is_double {
                            thread::sleep(Duration::from_millis(45));
                            win32::click_normalized(hwnd, vx, vy, right)?;
                        }
                        return Ok(json!({
                            "via": "element_center",
                            "element_id": eid,
                            "target": target,
                            "norm_xy": [(vx * 10.0).round() / 10.0, (vy * 10.0).round() / 10.0],
                            "button": button,
                            "double": is_double
                        }));
                    }
                    if let (Some(x), Some(y)) = (
                        args.get("x").and_then(|v| v.as_f64()),
                        args.get("y").and_then(|v| v.as_f64()),
                    ) {
                        let (vx, vy) = validate_norm_coords(x, y)?;
                        win32::click_normalized(hwnd, vx, vy, right)?;
                        if is_double {
                            thread::sleep(Duration::from_millis(45));
                            win32::click_normalized(hwnd, vx, vy, right)?;
                        }
                        return Ok(json!({
                            "via": "fallback_norm_xy",
                            "element_id": eid,
                            "norm_xy": [vx, vy],
                            "button": button,
                            "double": is_double
                        }));
                    }
                    return Err(format!(
                        "element_id '{eid}' not in current UIA tree; pass normalized (x,y) coordinates"
                    ));
                }
                if let (Some(x), Some(y)) = (
                    args.get("x").and_then(|v| v.as_f64()),
                    args.get("y").and_then(|v| v.as_f64()),
                ) {
                    let (vx, vy) = validate_norm_coords(x, y)?;
                    win32::click_normalized(hwnd, vx, vy, right)?;
                    if is_double {
                        thread::sleep(Duration::from_millis(45));
                        win32::click_normalized(hwnd, vx, vy, right)?;
                    }
                    return Ok(json!({
                        "via": "norm_xy",
                        "norm_xy": [vx, vy],
                        "button": button,
                        "double": is_double
                    }));
                }
                Err("click requires element_id or (x,y)".to_string())
            }
            "type_text" | "set_value" => {
                if let Some(txt) = args
                    .get("text")
                    .or_else(|| args.get("value"))
                    .and_then(|v| v.as_str())
                {
                    let clear = args.get("clear").and_then(|v| v.as_bool()).unwrap_or(false);
                    let text_len = txt.chars().count();
                    if (clear || tool.eq_ignore_ascii_case("set_value"))
                        && win32::uia_set_value_focused(txt).is_ok()
                    {
                        return Ok(json!({
                            "via": "uia_set_value",
                            "clear": clear,
                            "text_len": text_len
                        }));
                    }
                    if clear {
                        let _ = win32::press_key_combo(hwnd, &["ctrl".to_string()], "a");
                        thread::sleep(Duration::from_millis(40));
                        let _ = win32::press_key_combo(hwnd, &[], "backspace");
                        thread::sleep(Duration::from_millis(40));
                    }
                    win32::type_unicode_text(hwnd, txt)?;
                    Ok(json!({
                        "via": "send_input",
                        "clear": clear,
                        "text_len": text_len
                    }))
                } else {
                    Err("type_text requires 'text' or 'value'".to_string())
                }
            }
            "press_key" => {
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
                let hotkey = normalize_hotkey(&mods, key);
                win32::press_key_combo(hwnd, &mods, key)?;
                Ok(json!({"hotkey": hotkey}))
            }
            "scroll" => {
                let delta = args
                    .get("delta")
                    .or_else(|| args.get("amount"))
                    .and_then(|v| v.as_i64())
                    .unwrap_or(-3)
                    .clamp(-100, 100) as i32;
                let x = args.get("x").and_then(|v| v.as_f64());
                let y = args.get("y").and_then(|v| v.as_f64());
                if let (Some(xv), Some(yv)) = (x, y) {
                    validate_norm_coords(xv, yv)?;
                }
                win32::scroll_wheel(hwnd, delta, x, y)?;
                Ok(json!({
                    "delta": delta,
                    "norm_xy": x.zip(y).map(|(xv, yv)| [xv, yv])
                }))
            }
            "restore_window" => {
                win32::restore_and_focus(hwnd);
                Ok(json!({}))
            }
            "open_url" => {
                if let Some(url) = args.get("url").and_then(|v| v.as_str()) {
                    win32::open_url_in_browser(hwnd, url)?;
                    Ok(json!({"url": redact_text(url)}))
                } else {
                    Err("open_url requires 'url'".to_string())
                }
            }
            "wait" => {
                let raw_secs = args
                    .get("seconds")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(default_wait_s);
                let secs = if raw_secs.is_finite() {
                    raw_secs.clamp(0.1, 10.0)
                } else {
                    default_wait_s.clamp(0.1, 10.0)
                };
                thread::sleep(Duration::from_secs_f64(secs));
                Ok(json!({"seconds": secs}))
            }
            other => Err(format!("unknown tool '{other}'")),
        }
    }

    fn append_trace(path: &Path, entry: &Value) {
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{entry}");
        }
    }

    pub fn run_cli() {
        win32::init_dpi_awareness();
        let args: Vec<String> = env::args().skip(1).collect();
        let mut config_path: Option<PathBuf> = None;
        let mut model_override: Option<String> = None;
        let mut positional: Vec<String> = Vec::new();
        let mut idx = 0usize;

        while idx < args.len() {
            match args[idx].as_str() {
                "--config" if idx + 1 < args.len() => {
                    config_path = Some(PathBuf::from(&args[idx + 1]));
                    idx += 2;
                }
                "--model" if idx + 1 < args.len() => {
                    model_override = Some(args[idx + 1].clone());
                    idx += 2;
                }
                other => {
                    positional.push(other.to_string());
                    idx += 1;
                }
            }
        }

        let cfg = match load_config(config_path.as_deref()) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("Config error: {e}");
                std::process::exit(1);
            }
        };

        let cmd = positional.first().map(|s| s.as_str()).unwrap_or("health");
        let sub_args = if positional.len() > 1 {
            &positional[1..]
        } else {
            &[]
        };

        let exit_code = match cmd {
            "health" => {
                let (ok, val) = exec_health_json(&cfg, model_override.as_deref());
                println!("{}", serde_json::to_string_pretty(&val).unwrap());
                if ok {
                    0
                } else {
                    1
                }
            }
            "apps" => {
                let val = exec_apps_json();
                println!("{}", serde_json::to_string_pretty(&val).unwrap());
                0
            }
            "state" => {
                let mut app = cfg.default_app.clone();
                let mut max_chars = None;
                let mut raw_tree = false;
                let mut i = 0;
                while i < sub_args.len() {
                    match sub_args[i].as_str() {
                        "--app" if i + 1 < sub_args.len() => {
                            app = sub_args[i + 1].clone();
                            i += 2;
                        }
                        "--max-chars" if i + 1 < sub_args.len() => {
                            max_chars = sub_args[i + 1].parse().ok();
                            i += 2;
                        }
                        "--raw-tree" => {
                            raw_tree = true;
                            i += 1;
                        }
                        _ => i += 1,
                    }
                }
                match exec_state_json(&cfg, &app, max_chars, raw_tree) {
                    Ok(val) => {
                        println!("{}", serde_json::to_string_pretty(&val).unwrap());
                        0
                    }
                    Err(e) => {
                        eprintln!("{e}");
                        1
                    }
                }
            }
            "run" => {
                let mut goal = String::new();
                let mut app = None;
                let mut max_steps = None;
                let mut vision = None;
                let mut dry_run = false;
                let mut ignore_safety = false;
                let mut i = 0;
                while i < sub_args.len() {
                    match sub_args[i].as_str() {
                        "--goal" if i + 1 < sub_args.len() => {
                            goal = sub_args[i + 1].clone();
                            i += 2;
                        }
                        "--app" if i + 1 < sub_args.len() => {
                            app = Some(sub_args[i + 1].clone());
                            i += 2;
                        }
                        "--max-steps" if i + 1 < sub_args.len() => {
                            max_steps = sub_args[i + 1].parse().ok();
                            i += 2;
                        }
                        "--vision" if i + 1 < sub_args.len() => {
                            vision = Some(sub_args[i + 1].clone());
                            i += 2;
                        }
                        "--dry-run" => {
                            dry_run = true;
                            i += 1;
                        }
                        "--ignore-safety-keywords" => {
                            ignore_safety = true;
                            i += 1;
                        }
                        _ => i += 1,
                    }
                }
                if goal.trim().is_empty() {
                    eprintln!("Missing required --goal");
                    1
                } else {
                    let (code, val) = exec_run_task(
                        &cfg,
                        RunOpts {
                            goal,
                            app,
                            model: model_override,
                            max_steps,
                            vision,
                            dry_run,
                            ignore_safety_keywords: ignore_safety,
                        },
                    );
                    println!("{}", serde_json::to_string_pretty(&val).unwrap());
                    code
                }
            }
            "bench" => {
                let mut opts = BenchOpts {
                    app: cfg.default_app.clone(),
                    ..BenchOpts::default()
                };
                let mut i = 0;
                while i < sub_args.len() {
                    match sub_args[i].as_str() {
                        "--app" if i + 1 < sub_args.len() => {
                            opts.app = sub_args[i + 1].clone();
                            i += 2;
                        }
                        "--runs" if i + 1 < sub_args.len() => {
                            if let Ok(n) = sub_args[i + 1].parse() {
                                opts.runs = n;
                            }
                            i += 2;
                        }
                        "--warmup" if i + 1 < sub_args.len() => {
                            if let Ok(n) = sub_args[i + 1].parse() {
                                opts.warmup = n;
                            }
                            i += 2;
                        }
                        "--max-chars" if i + 1 < sub_args.len() => {
                            opts.max_chars = sub_args[i + 1].parse().ok();
                            i += 2;
                        }
                        "--raw-tree" => {
                            opts.raw_tree = true;
                            i += 1;
                        }
                        _ => i += 1,
                    }
                }
                let backend = Win32Backend;
                match run_bench_with_backend(&backend, &cfg, &opts) {
                    Ok(val) => {
                        println!("{}", serde_json::to_string_pretty(&val).unwrap());
                        0
                    }
                    Err(e) => {
                        eprintln!("{e}");
                        1
                    }
                }
            }
            "mcp" => mcp::serve_stdio(&cfg),
            _ => {
                eprintln!("Usage: cua-w [--config PATH] [--model ID] <health|apps|state|bench|run|mcp> [args...]");
                1
            }
        };
        std::process::exit(exit_code);
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use cua_w::{config, llm, png_enc};

        #[test]
        fn test_prune_and_diff() {
            let mut lines = vec![
                "Window \"Microsoft Edge\"".to_string(),
                "  Group".to_string(),
                "  Pane".to_string(),
                "  [e1] Button \"Submit\" (50.0,20.0)".to_string(),
                "  [e1] Button \"Submit\" (50.0,20.0)".to_string(),
            ];
            for i in 2..=15 {
                lines.push(format!("  [e{i}] Link \"Item {i}\" (30.0,{}.0)", i * 5));
            }
            let raw = lines.join("\n");
            let (pruned, stats) = prune_uia_tree(&raw, 4000);
            assert!(pruned.contains("Submit"));
            assert!(!pruned.contains("\nGroup\n"));
            assert!(stats.saved_pct > 5);

            let updated = pruned.replace("Item 10", "Item 10 (Active)");
            let (diff_txt, ratio, used) = compute_uia_diff(&pruned, &updated, 0.50);
            assert!(used);
            assert!(ratio < 0.25);
            assert!(diff_txt.contains("+ [e10] Link \"Item 10 (Active)\""));
        }

        #[test]
        fn test_safety_gate_and_hotkey_canonicalization() {
            let cfg = load_config(Some(&project_root().join("config.example.json"))).unwrap();
            assert!(check_step_safety(
                "press_key",
                &json!({"key": "r", "modifiers": ["win"]}),
                &cfg
            )
            .is_some());
            assert!(check_step_safety("press_key", &json!({"key": "r+win"}), &cfg).is_some());
            assert!(check_step_safety(
                "press_key",
                &json!({"key": "F4", "modifiers": ["Alt"]}),
                &cfg
            )
            .is_some());
            assert!(check_step_safety("open_app", &json!({"app": "1Password"}), &cfg).is_some());
            assert!(check_step_safety(
                "press_key",
                &json!({"key": "l", "modifiers": ["ctrl"]}),
                &cfg
            )
            .is_none());
            assert_eq!(
                config::normalize_hotkey(&["Alt".into(), "Control".into()], "Delete"),
                "alt+ctrl+del"
            );
        }

        #[test]
        fn test_png_and_base64() {
            let bgra = vec![
                255u8, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
            ];
            let png = png_enc::encode_bgra_to_png(&bgra, 2, 2).unwrap();
            assert_eq!(&png[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
            assert!(png_enc::encode_bgra_to_png(&bgra, 0, 2).is_err());
            assert!(png_enc::encode_bgra_to_png(&bgra[..4], 2, 2).is_err());
            let b64 = png_enc::base64_encode(b"cua");
            assert_eq!(b64, "Y3Vh");
        }

        #[test]
        fn test_localhost_http_and_ipv6_parsing() {
            assert!(llm::parse_host_port_prefix("http://127.0.0.1:8080/v1", false).is_ok());
            assert!(llm::parse_host_port_prefix("http://localhost:11434/v1", false).is_ok());
            assert!(llm::parse_host_port_prefix("http://[::1]:8080/v1", false).is_ok());
            assert!(llm::parse_host_port_prefix("http://10.0.0.5:8080/v1", false).is_err());
            assert!(llm::parse_host_port_prefix("http://10.0.0.5:8080/v1", true).is_ok());
            assert!(
                llm::parse_host_port_prefix("http://127.0.0.1:8080/v1\r\nX-Bad: 1", false).is_err()
            );
        }

        #[test]
        fn test_extract_json_with_think_and_chunked() {
            let raw =
            "<think>planning {nested}</think>\nSure: {\"status\":\"done\",\"steps\":[]} trailing";
            let v = llm::extract_json_object(raw).unwrap();
            assert_eq!(v["status"], "done");

            let chunked = b"4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n";
            assert_eq!(llm::decode_chunked(chunked).unwrap(), b"Wikipedia");
            assert!(llm::decode_chunked(b"zz\r\nbad\r\n").is_err());
        }

        #[test]
        fn test_redact_and_utf8_truncate() {
            let redacted = redact_text("ok\ntoken: abc123\nsk-secretvalue\nkeep");
            assert_eq!(redacted, "ok\n<REDACTED_LINE>\n<REDACTED_LINE>\nkeep");

            let mut zh = "你好世界".to_string();
            truncate_utf8(&mut zh, 5);
            assert_eq!(zh, "你");
        }

        #[test]
        fn test_mcp_protocol_compliance() {
            let cfg = load_config(Some(&project_root().join("config.example.json"))).unwrap();
            // Notification must produce no response
            assert!(mcp::handle_rpc_line(
                &cfg,
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#
            )
            .is_none());
            // Parse error
            let pe = mcp::handle_rpc_line(&cfg, "{bad json").unwrap();
            assert_eq!(pe["error"]["code"], -32700);
            // Ping
            let ping =
                mcp::handle_rpc_line(&cfg, r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#).unwrap();
            assert_eq!(ping["id"], 1);
            assert!(ping["result"].is_object());
            // Initialize version negotiation
            let init = mcp::handle_rpc_line(
            &cfg,
            r#"{"jsonrpc":"2.0","id":"req-1","method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#,
        )
        .unwrap();
            assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
            assert_eq!(
                init["result"]["serverInfo"]["version"],
                env!("CARGO_PKG_VERSION")
            );
            // Invalid params on empty goal
            let bad_goal = mcp::handle_rpc_line(
            &cfg,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"cua_run_task","arguments":{"goal":"  "}}}"#,
        )
        .unwrap();
            assert_eq!(bad_goal["error"]["code"], -32602);
        }
    }
}
