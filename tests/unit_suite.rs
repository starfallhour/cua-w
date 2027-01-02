use cua_w::backend::{DesktopBackend, MockBackend, Rect, UiaSnapshot, WindowInfo};
use cua_w::bench::{percentile_sorted, run_bench_with_backend, BenchOpts, LatencyStats};
use cua_w::config::{
    check_app_safety, check_step_safety, load_config, normalize_hotkey, redact_text, CuaConfig,
};
use cua_w::diff::{compute_uia_diff, estimate_tokens, format_compact_history, prune_uia_tree};
use cua_w::llm::{
    build_chat_payload, call_llm_vision_cached, check_llm_models, decode_chunked,
    extract_json_object, is_retryable_status, parse_host_port_prefix, parse_retry_after_ms,
    reset_http_pool,
};
use cua_w::png_enc::{base64_encode, encode_bgra_to_png, frame_hash_64};
use cua_w::{truncate_utf8, validate_norm_coords};
use serde_json::json;
use std::path::Path;

fn sample_cfg() -> CuaConfig {
    load_config(Some(Path::new("config.example.json"))).expect("load config.example.json")
}

fn default_cfg() -> CuaConfig {
    serde_json::from_str::<CuaConfig>("{}").expect("default CuaConfig")
}

// ---------- lib helpers (6) ----------

#[test]
fn test_truncate_utf8_ascii_within_limit() {
    let mut s = "hello".to_string();
    truncate_utf8(&mut s, 10);
    assert_eq!(s, "hello");
}

#[test]
fn test_truncate_utf8_multibyte_boundary() {
    let mut s = "你好世界".to_string();
    truncate_utf8(&mut s, 5);
    assert_eq!(s, "你");
}

#[test]
fn test_truncate_utf8_zero_limit() {
    let mut s = "abc".to_string();
    truncate_utf8(&mut s, 0);
    assert!(s.is_empty());
}

#[test]
fn test_validate_norm_coords_valid_bounds() {
    assert_eq!(validate_norm_coords(0.0, 100.0).unwrap(), (0.0, 100.0));
    assert_eq!(validate_norm_coords(50.5, 25.25).unwrap(), (50.5, 25.25));
}

#[test]
fn test_validate_norm_coords_rejects_nan_and_inf() {
    assert!(validate_norm_coords(f64::NAN, 50.0).is_err());
    assert!(validate_norm_coords(50.0, f64::INFINITY).is_err());
    assert!(validate_norm_coords(f64::NEG_INFINITY, 10.0).is_err());
}

#[test]
fn test_validate_norm_coords_rejects_out_of_range() {
    assert!(validate_norm_coords(-0.1, 50.0).is_err());
    assert!(validate_norm_coords(100.1, 50.0).is_err());
    assert!(validate_norm_coords(50.0, -1.0).is_err());
}

// ---------- config & safety (14) ----------

#[test]
fn test_default_config_has_non_empty_safety_guardrails() {
    let cfg = default_cfg();
    assert!(!cfg.safety_stop_keywords.is_empty());
    assert!(!cfg.blocked_hotkeys.is_empty());
    assert!(!cfg.blocked_apps.is_empty());
    assert!(!cfg.allow_insecure_http);
}

#[test]
fn test_hotkey_normalization_sorts_and_dedups_modifiers() {
    assert_eq!(
        normalize_hotkey(&["Control".into(), "Alt".into(), "ctrl".into()], "Delete"),
        "alt+ctrl+del"
    );
}

#[test]
fn test_hotkey_normalization_splits_inline_plus() {
    assert_eq!(normalize_hotkey(&[], "Win+R"), "win+r");
    assert_eq!(normalize_hotkey(&["win".into()], "r"), "win+r");
}

#[test]
fn test_hotkey_normalization_aliases() {
    assert_eq!(normalize_hotkey(&["Super".into()], "Return"), "win+enter");
    assert_eq!(normalize_hotkey(&["Shift".into()], "Escape"), "shift+esc");
}

#[test]
fn test_safety_blocks_win_r_both_forms() {
    let cfg = sample_cfg();
    assert!(check_step_safety(
        "press_key",
        &json!({"key": "r", "modifiers": ["win"]}),
        &cfg
    )
    .is_some());
    assert!(check_step_safety("press_key", &json!({"key": "win+r"}), &cfg).is_some());
}

#[test]
fn test_safety_blocks_alt_f4_case_insensitive() {
    let cfg = sample_cfg();
    assert!(check_step_safety(
        "press_key",
        &json!({"key": "F4", "modifiers": ["ALT"]}),
        &cfg
    )
    .is_some());
}

#[test]
fn test_safety_allows_benign_ctrl_l() {
    let cfg = sample_cfg();
    assert!(check_step_safety(
        "press_key",
        &json!({"key": "l", "modifiers": ["ctrl"]}),
        &cfg
    )
    .is_none());
}

#[test]
fn test_safety_blocks_sensitive_apps() {
    let cfg = sample_cfg();
    assert!(check_app_safety("1Password", &cfg).is_some());
    assert!(check_app_safety("KeePassXC", &cfg).is_some());
    assert!(check_app_safety("Microsoft Edge", &cfg).is_none());
}

#[test]
fn test_safety_blocks_open_app_step() {
    let cfg = sample_cfg();
    assert!(check_step_safety("open_app", &json!({"app": "1Password"}), &cfg).is_some());
    assert!(check_step_safety("open_app", &json!({"app": "Notepad"}), &cfg).is_none());
}

#[test]
fn test_safety_blocks_ctrl_alt_del() {
    let cfg = sample_cfg();
    assert!(check_step_safety(
        "press_key",
        &json!({"key": "Delete", "modifiers": ["Control", "Alt"]}),
        &cfg
    )
    .is_some());
    assert!(check_step_safety("type_text", &json!({"text": "hello github"}), &cfg).is_none());
}

#[test]
fn test_redact_text_redacts_secrets_and_preserves_normal() {
    let raw = "normal line\nAuthorization: Bearer xyz\nsk-12345678\npassword=foo\nok";
    let out = redact_text(raw);
    assert!(out.contains("normal line"));
    assert!(out.contains("\nok"));
    assert!(!out.contains("Bearer xyz"));
    assert!(!out.contains("sk-12345678"));
    assert!(!out.contains("password=foo"));
}

#[test]
fn test_redact_text_handles_empty_string() {
    assert_eq!(redact_text(""), "");
}

#[test]
fn test_effective_shots_dir_non_empty() {
    let cfg = default_cfg();
    assert!(!cfg.effective_shots_dir().as_os_str().is_empty());
}

#[test]
fn test_load_missing_config_returns_err() {
    assert!(load_config(Some(Path::new("definitely_nonexistent_config_12345.json"))).is_err());
}

// ---------- diff & prune (10) ----------

#[test]
fn test_prune_drops_noise_containers() {
    let raw = "Window \"Edge\"\n  Group\n  Pane\n  Custom\n  [e1] Button \"OK\" (50.0,50.0)";
    let (pruned, stats) = prune_uia_tree(raw, 4000);
    assert!(pruned.contains("[e1] Button \"OK\""));
    assert!(!pruned.contains("Group"));
    assert!(!pruned.contains("Pane"));
    assert!(stats.pruned_chars < stats.raw_chars);
}

#[test]
fn test_prune_deduplicates_adjacent_lines() {
    let raw = "  [e1] Button \"Go\" (10.0,10.0)\n  [e1] Button \"Go\" (10.0,10.0)\n  [e2] Link \"Next\" (20.0,20.0)";
    let (pruned, _) = prune_uia_tree(raw, 4000);
    assert_eq!(pruned.matches("[e1] Button \"Go\"").count(), 1);
}

#[test]
fn test_prune_respects_max_chars_and_utf8() {
    let raw = "  [e1] Button \"你好世界测试按钮一二三四五六七八九十\" (10.0,10.0)\n  [e2] Button \"第二个按钮内容很长很长很长\" (20.0,20.0)";
    let (pruned, _) = prune_uia_tree(raw, 25);
    assert!(pruned.contains("truncated"));
    assert!(pruned.len() < raw.len());
}

#[test]
fn test_prune_word_boundary_role_matching() {
    // "Edit" should not accidentally match "Credit" as a role token when unnamed/unanchored
    let raw = "  CreditCard\n  [e1] Edit \"Search\" (50.0,10.0)";
    let (pruned, _) = prune_uia_tree(raw, 4000);
    assert!(pruned.contains("[e1] Edit \"Search\""));
    assert!(!pruned.contains("CreditCard"));
}

#[test]
fn test_diff_identical_trees_zero_ratio() {
    let tree = (1..=12)
        .map(|i| format!("  [e{i}] Button \"B{i}\" (10.0,{}.0)", i * 5))
        .collect::<Vec<_>>()
        .join("\n");
    let (diff_txt, ratio, used) = compute_uia_diff(&tree, &tree, 0.5);
    assert!(used);
    assert_eq!(ratio, 0.0);
    assert!(diff_txt.contains("unchanged") || !diff_txt.contains("+ "));
}

#[test]
fn test_diff_small_change_uses_incremental_mode() {
    let mut lines = Vec::new();
    for i in 1..=20 {
        lines.push(format!("  [e{i}] Link \"Row {i}\" (10.0,{}.0)", i * 4));
    }
    let prev = lines.join("\n");
    let curr = prev.replace("Row 7", "Row 7 Updated");
    let (diff_txt, ratio, used) = compute_uia_diff(&prev, &curr, 0.5);
    assert!(used);
    assert!(ratio < 0.2);
    assert!(diff_txt.contains("+ "));
    assert!(diff_txt.contains("Row 7 Updated"));
}

#[test]
fn test_diff_large_change_falls_back_to_full_tree() {
    let prev = "  [e1] Button \"A\"\n  [e2] Button \"B\"";
    let curr = "  [e1] Button \"X\"\n  [e2] Button \"Y\"\n  [e3] Button \"Z\"";
    let (out, ratio, used) = compute_uia_diff(prev, curr, 0.3);
    assert!(!used);
    assert!(ratio > 0.3);
    assert_eq!(out, curr);
}

#[test]
fn test_diff_multiset_duplicate_line_count() {
    let mut lines: Vec<String> = (1..=15)
        .map(|i| format!("  [e{i}] Text \"T{i}\""))
        .collect();
    lines.push("  [e16] Button \"Dup\"".to_string());
    let prev = lines.join("\n");
    lines.push("  [e16] Button \"Dup\"".to_string());
    let curr = lines.join("\n");
    let (diff_txt, _ratio, used) = compute_uia_diff(&prev, &curr, 0.5);
    assert!(used);
    assert!(
        diff_txt.contains("+   [e16] Button \"Dup\"")
            || diff_txt.contains("+ [e16] Button \"Dup\"")
    );
}

#[test]
fn test_diff_empty_prev_returns_full() {
    let curr = "  [e1] Button \"Hello\"";
    let (out, _, used) = compute_uia_diff("", curr, 0.5);
    assert!(!used);
    assert_eq!(out, curr);
}

#[test]
fn test_prune_empty_input() {
    let (out, stats) = prune_uia_tree("", 1000);
    assert!(out.is_empty());
    assert_eq!(stats.raw_chars, 0);
}

// ---------- png_enc & base64 (8) ----------

#[test]
fn test_png_valid_2x2_signature_and_ihdr() {
    let bgra = vec![255u8; 2 * 2 * 4];
    let png = encode_bgra_to_png(&bgra, 2, 2).unwrap();
    assert_eq!(&png[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
    assert_eq!(&png[12..16], b"IHDR");
    assert_eq!(u32::from_be_bytes([png[16], png[17], png[18], png[19]]), 2);
    assert_eq!(u32::from_be_bytes([png[20], png[21], png[22], png[23]]), 2);
}

#[test]
fn test_png_ends_with_iend_chunk() {
    let bgra = vec![0u8; 4];
    let png = encode_bgra_to_png(&bgra, 1, 1).unwrap();
    let iend = b"IEND";
    assert!(png.windows(4).any(|w| w == iend));
}

#[test]
fn test_png_rejects_zero_dimensions() {
    assert!(encode_bgra_to_png(&[], 0, 10).is_err());
    assert!(encode_bgra_to_png(&[], 10, 0).is_err());
}

#[test]
fn test_png_rejects_short_buffer() {
    assert!(encode_bgra_to_png(&[0u8; 8], 2, 2).is_err());
}

#[test]
fn test_png_rejects_dimension_overflow() {
    assert!(encode_bgra_to_png(&[0u8; 16], u32::MAX, u32::MAX).is_err());
}

#[test]
fn test_base64_empty() {
    assert_eq!(base64_encode(b""), "");
}

#[test]
fn test_base64_padding_cases() {
    assert_eq!(base64_encode(b"f"), "Zg==");
    assert_eq!(base64_encode(b"fo"), "Zm8=");
    assert_eq!(base64_encode(b"foo"), "Zm9v");
    assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
}

#[test]
fn test_base64_binary_bytes() {
    assert_eq!(base64_encode(&[0x00, 0xff, 0x80]), "AP+A");
}

// ---------- llm URL, HTTP chunked & JSON extraction (12) ----------

#[test]
fn test_parse_url_allows_localhost_variants() {
    let (h1, p1, pre1) = parse_host_port_prefix("http://127.0.0.1:8080/v1", false).unwrap();
    assert_eq!((h1.as_str(), p1, pre1.as_str()), ("127.0.0.1", 8080, "/v1"));

    let (h2, p2, _) = parse_host_port_prefix("http://localhost:11434/v1", false).unwrap();
    assert_eq!((h2.as_str(), p2), ("localhost", 11434));

    let (h3, p3, _) = parse_host_port_prefix("http://[::1]:8000/v1", false).unwrap();
    assert_eq!((h3.as_str(), p3), ("[::1]", 8000));
}

#[test]
fn test_parse_url_rejects_remote_http_by_default() {
    assert!(parse_host_port_prefix("http://192.168.1.50:8080/v1", false).is_err());
    assert!(parse_host_port_prefix("http://example.com:8080/v1", false).is_err());
}

#[test]
fn test_parse_url_allows_remote_http_when_opted_in() {
    let (h, p, pre) = parse_host_port_prefix("http://192.168.1.50:8080/v1", true).unwrap();
    assert_eq!((h.as_str(), p, pre.as_str()), ("192.168.1.50", 8080, "/v1"));
}

#[test]
fn test_parse_url_rejects_crlf_injection() {
    assert!(parse_host_port_prefix("http://127.0.0.1:8080/v1\r\nEvil: 1", false).is_err());
    assert!(parse_host_port_prefix("http://127.0.0.1:8080/v1\nEvil: 1", false).is_err());
}

#[test]
fn test_parse_url_default_port_80() {
    let (h, p, _) = parse_host_port_prefix("http://localhost/v1", false).unwrap();
    assert_eq!((h.as_str(), p), ("localhost", 80));
}

#[test]
fn test_decode_chunked_basic_and_extensions() {
    let body = b"4;ext=1\r\nRust\r\n3\r\nCUA\r\n0\r\n\r\n";
    assert_eq!(decode_chunked(body).unwrap(), b"RustCUA");
}

#[test]
fn test_decode_chunked_rejects_malformed_hex() {
    assert!(decode_chunked(b"nothex\r\nabc\r\n").is_err());
}

#[test]
fn test_decode_chunked_rejects_truncated_body() {
    assert!(decode_chunked(b"a\r\nshort\r\n").is_err());
}

#[test]
fn test_extract_json_plain_object() {
    let v = extract_json_object(r#"{"status":"continue","steps":[]}"#).unwrap();
    assert_eq!(v["status"], "continue");
}

#[test]
fn test_extract_json_strips_think_block_with_braces() {
    let raw = "<think>let x = {\"fake\": true};</think>\n{\"status\":\"done\",\"reason\":\"ok\"}";
    let v = extract_json_object(raw).unwrap();
    assert_eq!(v["status"], "done");
    assert_eq!(v["reason"], "ok");
}

#[test]
fn test_extract_json_handles_braces_inside_quoted_strings() {
    let raw = r#"Here: {"status":"done","text":"brace } inside \"quoted\" string { ok"}"#;
    let v = extract_json_object(raw).unwrap();
    assert_eq!(v["status"], "done");
    assert!(v["text"].as_str().unwrap().contains("brace }"));
}

#[test]
fn test_extract_json_rejects_missing_object() {
    assert!(extract_json_object("no json object here").is_err());
}

// ---------- backend & bench (10) ----------

#[test]
fn test_mock_backend_lists_and_resolves_window() {
    let b = MockBackend::default();
    assert_eq!(b.list_windows().len(), 1);
    let w = b.resolve_target_window("Edge", None).unwrap();
    assert_eq!(w.hwnd, 1001);
    let w2 = b.resolve_target_window("ignored", Some(4242)).unwrap();
    assert_eq!(w2.process, "msedge.exe");
}

#[test]
fn test_mock_backend_missing_window_returns_err() {
    let b = MockBackend::default();
    assert!(b.resolve_target_window("Photoshop", None).is_err());
    assert!(b.capture_window_png(9999).is_err());
    assert!(b.walk_uia_tree(9999, Rect::default(), 100).is_err());
}

#[test]
fn test_percentile_sorted_edge_cases() {
    assert_eq!(percentile_sorted(&[], 50.0), 0.0);
    assert_eq!(percentile_sorted(&[42.0], 95.0), 42.0);
    assert_eq!(percentile_sorted(&[10.0, 20.0, 30.0, 40.0], 50.0), 25.0);
    assert_eq!(percentile_sorted(&[10.0, 20.0, 30.0, 40.0], 0.0), 10.0);
    assert_eq!(percentile_sorted(&[10.0, 20.0, 30.0, 40.0], 100.0), 40.0);
}

#[test]
fn test_latency_stats_from_samples_accuracy() {
    let stats = LatencyStats::from_samples(&[50.0, 10.0, 30.0, 20.0, 40.0]);
    assert_eq!(stats.count, 5);
    assert_eq!(stats.min_ms, 10.0);
    assert_eq!(stats.p50_ms, 30.0);
    assert_eq!(stats.p95_ms, 48.0);
    assert_eq!(stats.max_ms, 50.0);
    assert_eq!(stats.mean_ms, 30.0);
}

#[test]
fn test_latency_stats_ignores_non_finite() {
    let stats = LatencyStats::from_samples(&[f64::NAN, 12.0, f64::INFINITY, 18.0]);
    assert_eq!(stats.count, 2);
    assert_eq!(stats.mean_ms, 15.0);
}

#[test]
fn test_latency_stats_empty_samples() {
    let stats = LatencyStats::from_samples(&[]);
    assert_eq!(stats.count, 0);
    assert_eq!(stats.p50_ms, 0.0);
}

#[test]
fn test_bench_runs_with_mock_backend() {
    let backend = MockBackend::default();
    let cfg = default_cfg();
    let opts = BenchOpts {
        app: "Edge".to_string(),
        runs: 5,
        warmup: 1,
        max_chars: Some(2000),
        raw_tree: false,
    };
    let out = run_bench_with_backend(&backend, &cfg, &opts).unwrap();
    assert_eq!(out["ok"], true);
    assert_eq!(out["runs"], 5);
    assert_eq!(out["warmup"], 1);
    assert_eq!(out["last_uia_nodes"], 3);
    assert_eq!(out["stats"]["total_observe_ms"]["count"], 5);
    assert_eq!(out["stats"]["capture_png_ms"]["count"], 5);
}

#[test]
fn test_bench_rejects_zero_runs() {
    let backend = MockBackend::default();
    let cfg = default_cfg();
    let opts = BenchOpts {
        runs: 0,
        ..BenchOpts::default()
    };
    assert!(run_bench_with_backend(&backend, &cfg, &opts).is_err());
}

#[test]
fn test_bench_raw_tree_mode() {
    let backend = MockBackend {
        snapshot: UiaSnapshot {
            tree_text: "Window \"Test\"\n  Group\n  [e1] Button \"Save\" (50.0,50.0)".to_string(),
            node_count: 3,
            ..Default::default()
        },
        ..MockBackend::default()
    };
    let cfg = default_cfg();
    let opts = BenchOpts {
        app: "Edge".to_string(),
        runs: 2,
        warmup: 0,
        max_chars: Some(1000),
        raw_tree: true,
    };
    let out = run_bench_with_backend(&backend, &cfg, &opts).unwrap();
    assert_eq!(out["last_pruned_chars"], backend.snapshot.tree_text.len());
}

#[test]
fn test_bench_unknown_app_returns_err() {
    let backend = MockBackend {
        windows: vec![WindowInfo {
            hwnd: 1,
            pid: 2,
            process: "notepad.exe".to_string(),
            title: "Untitled - Notepad".to_string(),
            rect: Rect {
                left: 0,
                top: 0,
                right: 800,
                bottom: 600,
            },
        }],
        ..MockBackend::default()
    };
    let cfg = default_cfg();
    let opts = BenchOpts {
        app: "NonExistentApp".to_string(),
        runs: 2,
        warmup: 0,
        ..BenchOpts::default()
    };
    assert!(run_bench_with_backend(&backend, &cfg, &opts).is_err());
}

#[test]
fn test_png_fused_downscale_preserves_aspect_and_signature() {
    let bgra = vec![0x40u8; 40 * 20 * 4];
    let (png, out_w, out_h) = cua_w::png_enc::encode_bgra_scaled_to_png(&bgra, 40, 20, 10).unwrap();
    assert_eq!((out_w, out_h), (10, 5));
    assert_eq!(&png[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
    // Verify IHDR width/height bytes (offset 16..24)
    assert_eq!(u32::from_be_bytes([png[16], png[17], png[18], png[19]]), 10);
    assert_eq!(u32::from_be_bytes([png[20], png[21], png[22], png[23]]), 5);
}

#[test]
fn test_png_scaled_unscaled_matches_direct_encode() {
    let bgra = vec![
        10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255,
    ];
    let direct = cua_w::png_enc::encode_bgra_to_png(&bgra, 2, 2).unwrap();
    let (scaled, w, h) = cua_w::png_enc::encode_bgra_scaled_to_png(&bgra, 2, 2, 1280).unwrap();
    assert_eq!((w, h), (2, 2));
    assert_eq!(direct, scaled);
}

#[test]
fn test_png_scaled_rejects_short_buffer() {
    let bgra = vec![0u8; 12];
    assert!(cua_w::png_enc::encode_bgra_scaled_to_png(&bgra, 4, 4, 2).is_err());
}

#[test]
fn test_base64_encode_with_prefix_data_uri() {
    let s = cua_w::png_enc::base64_encode_with_prefix("data:image/png;base64,", b"cua-w");
    assert_eq!(s, "data:image/png;base64,Y3VhLXc=");
    assert_eq!(cua_w::png_enc::base64_encode_with_prefix("p:", b""), "p:");
    assert_eq!(
        cua_w::png_enc::base64_encode_with_prefix("p:", b"a"),
        "p:YQ=="
    );
}

#[test]
fn test_bench_reports_parallel_observe_flag() {
    let backend = MockBackend::default();
    let cfg = default_cfg();
    let opts = BenchOpts {
        app: "Edge".to_string(),
        runs: 2,
        warmup: 1,
        ..BenchOpts::default()
    };
    let out = run_bench_with_backend(&backend, &cfg, &opts).unwrap();
    assert_eq!(out["parallel_observe"], true);
    assert!(out["last_pruned_tokens_est"].as_u64().unwrap() > 0);
}

// ---------- v0.1.5 KV cache & token slimming (8) ----------

#[test]
fn test_estimate_tokens_ascii_and_cjk() {
    assert_eq!(estimate_tokens(""), 0);
    assert_eq!(estimate_tokens("abcd"), 1);
    assert_eq!(estimate_tokens("hello world!"), 3);
    let cjk = estimate_tokens("你好世界测试");
    assert!((3..=6).contains(&cjk));
}

#[test]
fn test_prune_strips_zero_width_and_collapses_spaces() {
    let raw = "  [e1] Button \"Microsoft\u{200B}   Edge\t\tTab\"   (50.0,10.0)";
    let (pruned, stats) = prune_uia_tree(raw, 4000);
    assert!(!pruned.contains('\u{200B}'));
    assert!(pruned.contains("Microsoft Edge Tab"));
    assert!(stats.raw_tokens_est >= stats.pruned_tokens_est);
    assert!(stats.pruned_tokens_est > 0);
}

#[test]
fn test_format_compact_history_empty_and_zero_limit() {
    assert_eq!(format_compact_history(&[], 5), "none");
    let h = vec![json!({"turn": 1, "results": [{"tool": "click", "ok": true}]})];
    assert_eq!(format_compact_history(&h, 0), "none");
}

#[test]
fn test_format_compact_history_shrinks_json_turns() {
    let hist = vec![
        json!({
            "turn": 1,
            "thought": "Click the search box and enter query text cleanly",
            "results": [
                {"tool": "click", "ok": true},
                {"tool": "type_text", "ok": true}
            ]
        }),
        json!({
            "turn": 2,
            "thought": "Submit form and wait",
            "results": [
                {"tool": "press_key", "ok": false, "error": "SendInput blocked by UIPI"}
            ]
        }),
    ];
    let raw_json = serde_json::to_string(&hist).unwrap();
    let compact = format_compact_history(&hist, 5);
    assert!(compact.contains("T1:click:ok,type_text:ok"));
    assert!(compact.contains("T2:press_key:err(SendInput blocked"));
    assert!(compact.len() * 2 < raw_json.len());
}

#[test]
fn test_format_compact_history_respects_window_size() {
    let hist: Vec<_> = (1..=6)
        .map(|t| json!({"turn": t, "results": [{"tool": "click", "ok": true}]}))
        .collect();
    let compact = format_compact_history(&hist, 2);
    assert!(!compact.contains("T4:"));
    assert!(compact.contains("T5:click:ok"));
    assert!(compact.contains("T6:click:ok"));
}

#[test]
fn test_build_chat_payload_preserves_invariant_kv_prefix() {
    let mut cfg = default_cfg();
    cfg.efficiency.cache_prompt = true;
    let sys = "SYSTEM_PROMPT_INVARIANT";
    let prefix = "Goal: Open settings\nTarget app: Edge";
    let p1 = build_chat_payload(&cfg, "m1", sys, Some(prefix), "T1 dynamic state", None);
    let p2 = build_chat_payload(
        &cfg,
        "m1",
        sys,
        Some(prefix),
        "T2 changed state",
        Some(b"png"),
    );

    assert_eq!(p1["cache_prompt"], true);
    assert_eq!(p1["messages"][0], p2["messages"][0]);
    assert_eq!(
        p1["messages"][1]["content"][0],
        p2["messages"][1]["content"][0]
    );
    assert_eq!(p1["messages"][1]["content"][0]["text"], prefix);
    assert_eq!(p1["messages"][1]["content"][1]["text"], "T1 dynamic state");
    assert_eq!(p2["messages"][1]["content"][1]["text"], "T2 changed state");
    assert_eq!(p2["messages"][1]["content"][2]["type"], "image_url");
}

#[test]
fn test_build_chat_payload_omits_cache_prompt_when_disabled() {
    let cfg = default_cfg();
    assert!(!cfg.efficiency.cache_prompt);
    let p = build_chat_payload(&cfg, "m1", "sys", None, "dyn", None);
    assert!(p.get("cache_prompt").is_none());
    assert_eq!(p["messages"][1]["content"].as_array().unwrap().len(), 1);
}

#[test]
fn test_efficiency_config_defaults_include_kv_cache_fields() {
    let cfg = default_cfg();
    assert!(!cfg.efficiency.cache_prompt);
    assert_eq!(cfg.efficiency.compact_history_turns, 5);
    let ex = sample_cfg();
    assert!(!ex.efficiency.cache_prompt);
    assert_eq!(ex.efficiency.compact_history_turns, 5);
}

// ---------- v0.1.6 HTTP/1.1 Keep-Alive & transient retry (8) ----------

fn read_mock_http_request(reader: &mut std::io::BufReader<std::net::TcpStream>) -> bool {
    use std::io::{BufRead, Read};
    let mut line = String::new();
    let mut content_len = 0usize;
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => return false,
            Ok(_) => {
                if line == "\r\n" || line == "\n" {
                    break;
                }
                if let Some((k, v)) = line.split_once(':') {
                    if k.trim().eq_ignore_ascii_case("content-length") {
                        content_len = v.trim().parse::<usize>().unwrap_or(0);
                    }
                }
            }
            Err(_) => return false,
        }
    }
    if content_len > 0 {
        let mut body = vec![0u8; content_len];
        if reader.read_exact(&mut body).is_err() {
            return false;
        }
    }
    true
}

#[test]
fn test_config_default_http_max_retries() {
    let cfg = default_cfg();
    assert_eq!(cfg.http_max_retries, 2);
    let ex = sample_cfg();
    assert_eq!(ex.http_max_retries, 2);
}

#[test]
fn test_retryable_status_and_retry_after_parsing() {
    assert!(is_retryable_status(408));
    assert!(is_retryable_status(429));
    assert!(is_retryable_status(502));
    assert!(is_retryable_status(503));
    assert!(is_retryable_status(504));
    assert!(!is_retryable_status(200));
    assert!(!is_retryable_status(400));
    assert!(!is_retryable_status(401));
    assert!(!is_retryable_status(404));
    assert!(!is_retryable_status(500));

    assert_eq!(
        parse_retry_after_ms("HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0\r\n\r\n"),
        Some(0)
    );
    assert_eq!(
        parse_retry_after_ms("HTTP/1.1 429 Too Many Requests\r\nretry-after: 2\r\n\r\n"),
        Some(2000)
    );
    assert_eq!(
        parse_retry_after_ms("HTTP/1.1 429 Too Many Requests\r\nRetry-After: 999\r\n\r\n"),
        Some(5000)
    );
    assert_eq!(
        parse_retry_after_ms("HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n"),
        None
    );
}

#[test]
fn test_http_keep_alive_reuses_single_tcp_connection() {
    use std::io::{BufReader, Write};
    use std::net::TcpListener;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use std::thread;

    reset_http_pool();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let accepts = Arc::new(AtomicUsize::new(0));
    let accepts_srv = Arc::clone(&accepts);

    let srv = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        accepts_srv.fetch_add(1, Ordering::SeqCst);
        let mut reader = BufReader::new(stream);
        let body = r#"{"data":[{"id":"gpt-4o-mini"}]}"#;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}",
            body.len(),
            body
        );
        for _ in 0..2 {
            assert!(read_mock_http_request(&mut reader));
            reader.get_mut().write_all(resp.as_bytes()).unwrap();
            reader.get_mut().flush().unwrap();
        }
    });

    let mut cfg = default_cfg();
    cfg.api_base_url = format!("http://127.0.0.1:{port}/v1");

    let (c1, f1) = check_llm_models(&cfg, "gpt-4o-mini").unwrap();
    let (c2, f2) = check_llm_models(&cfg, "gpt-4o-mini").unwrap();
    assert_eq!((c1, f1), (1, true));
    assert_eq!((c2, f2), (1, true));

    reset_http_pool();
    srv.join().unwrap();
    assert_eq!(accepts.load(Ordering::SeqCst), 1);
}

#[test]
fn test_http_keep_alive_recovers_from_stale_server_close() {
    use std::io::{BufReader, Write};
    use std::net::TcpListener;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use std::thread;

    reset_http_pool();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let accepts = Arc::new(AtomicUsize::new(0));
    let accepts_srv = Arc::clone(&accepts);

    let srv = thread::spawn(move || {
        let body = r#"{"data":[{"id":"m1"}]}"#;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}",
            body.len(),
            body
        );
        for _ in 0..2 {
            let (stream, _) = listener.accept().unwrap();
            accepts_srv.fetch_add(1, Ordering::SeqCst);
            let mut reader = BufReader::new(stream);
            assert!(read_mock_http_request(&mut reader));
            reader.get_mut().write_all(resp.as_bytes()).unwrap();
            reader.get_mut().flush().unwrap();
            // Immediately drop connection despite keep-alive header to simulate idle peer close.
        }
    });

    let mut cfg = default_cfg();
    cfg.api_base_url = format!("http://127.0.0.1:{port}/v1");
    cfg.http_max_retries = 0;

    assert_eq!(check_llm_models(&cfg, "m1").unwrap(), (1, true));
    assert_eq!(check_llm_models(&cfg, "m1").unwrap(), (1, true));

    reset_http_pool();
    srv.join().unwrap();
    assert_eq!(accepts.load(Ordering::SeqCst), 2);
}

#[test]
fn test_http_retries_transient_429_with_retry_after() {
    use std::io::{BufReader, Write};
    use std::net::TcpListener;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use std::thread;

    reset_http_pool();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let req_count = Arc::new(AtomicUsize::new(0));
    let req_count_srv = Arc::clone(&req_count);

    let srv = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream);

        assert!(read_mock_http_request(&mut reader));
        req_count_srv.fetch_add(1, Ordering::SeqCst);
        let r1 = "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0\r\nContent-Length: 9\r\nConnection: keep-alive\r\n\r\nrate-wait";
        reader.get_mut().write_all(r1.as_bytes()).unwrap();
        reader.get_mut().flush().unwrap();

        assert!(read_mock_http_request(&mut reader));
        req_count_srv.fetch_add(1, Ordering::SeqCst);
        let ok_body = r#"{"choices":[{"message":{"content":"{\"status\":\"done\",\"thought\":\"ok\",\"steps\":[]}"}}]}"#;
        let r2 = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            ok_body.len(),
            ok_body
        );
        reader.get_mut().write_all(r2.as_bytes()).unwrap();
        reader.get_mut().flush().unwrap();
    });

    let mut cfg = default_cfg();
    cfg.api_base_url = format!("http://127.0.0.1:{port}/v1");
    cfg.http_max_retries = 2;

    let (parsed, _, _) =
        call_llm_vision_cached(&cfg, "m1", "sys", Some("Goal: test"), "state", None).unwrap();
    assert_eq!(parsed["status"], "done");
    reset_http_pool();
    srv.join().unwrap();
    assert_eq!(req_count.load(Ordering::SeqCst), 2);
}

#[test]
fn test_http_retries_transient_503_and_reads_chunked_response() {
    use std::io::{BufReader, Write};
    use std::net::TcpListener;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use std::thread;

    reset_http_pool();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let req_count = Arc::new(AtomicUsize::new(0));
    let req_count_srv = Arc::clone(&req_count);

    let srv = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream);

        assert!(read_mock_http_request(&mut reader));
        req_count_srv.fetch_add(1, Ordering::SeqCst);
        let r1 = "HTTP/1.1 503 Service Unavailable\r\nRetry-After: 0\r\nContent-Length: 4\r\nConnection: keep-alive\r\n\r\nbusy";
        reader.get_mut().write_all(r1.as_bytes()).unwrap();
        reader.get_mut().flush().unwrap();

        assert!(read_mock_http_request(&mut reader));
        req_count_srv.fetch_add(1, Ordering::SeqCst);
        let part1 = r#"{"choices":[{"message":{"content":"#;
        let part2 = r#""{\"status\":\"done\",\"steps\":[]}"}}]}"#;
        let r2 = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: keep-alive\r\n\r\n{:x}\r\n{}\r\n{:x}\r\n{}\r\n0\r\n\r\n",
            part1.len(),
            part1,
            part2.len(),
            part2
        );
        reader.get_mut().write_all(r2.as_bytes()).unwrap();
        reader.get_mut().flush().unwrap();
    });

    let mut cfg = default_cfg();
    cfg.api_base_url = format!("http://127.0.0.1:{port}/v1");
    cfg.http_max_retries = 2;

    let (parsed, _, _) = call_llm_vision_cached(&cfg, "m1", "sys", None, "state", None).unwrap();
    assert_eq!(parsed["status"], "done");
    reset_http_pool();
    srv.join().unwrap();
    assert_eq!(req_count.load(Ordering::SeqCst), 2);
}

#[test]
fn test_http_does_not_retry_non_retryable_400() {
    use std::io::{BufReader, Write};
    use std::net::TcpListener;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use std::thread;

    reset_http_pool();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let req_count = Arc::new(AtomicUsize::new(0));
    let req_count_srv = Arc::clone(&req_count);

    let srv = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream);
        assert!(read_mock_http_request(&mut reader));
        req_count_srv.fetch_add(1, Ordering::SeqCst);
        let r1 = "HTTP/1.1 400 Bad Request\r\nContent-Length: 11\r\nConnection: close\r\n\r\nbad payload";
        reader.get_mut().write_all(r1.as_bytes()).unwrap();
        reader.get_mut().flush().unwrap();
    });

    let mut cfg = default_cfg();
    cfg.api_base_url = format!("http://127.0.0.1:{port}/v1");
    cfg.http_max_retries = 3;

    let err = call_llm_vision_cached(&cfg, "m1", "sys", None, "state", None).unwrap_err();
    assert!(err.contains("HTTP 400"));
    reset_http_pool();
    srv.join().unwrap();
    assert_eq!(req_count.load(Ordering::SeqCst), 1);
}

#[test]
fn test_http_respects_zero_max_retries() {
    use std::io::{BufReader, Write};
    use std::net::TcpListener;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use std::thread;

    reset_http_pool();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let req_count = Arc::new(AtomicUsize::new(0));
    let req_count_srv = Arc::clone(&req_count);

    let srv = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream);
        assert!(read_mock_http_request(&mut reader));
        req_count_srv.fetch_add(1, Ordering::SeqCst);
        let r1 = "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 4\r\nConnection: close\r\n\r\nbusy";
        reader.get_mut().write_all(r1.as_bytes()).unwrap();
        reader.get_mut().flush().unwrap();
    });

    let mut cfg = default_cfg();
    cfg.api_base_url = format!("http://127.0.0.1:{port}/v1");
    cfg.http_max_retries = 0;

    let err = call_llm_vision_cached(&cfg, "m1", "sys", None, "state", None).unwrap_err();
    assert!(err.contains("HTTP 503"));
    reset_http_pool();
    srv.join().unwrap();
    assert_eq!(req_count.load(Ordering::SeqCst), 1);
}

// ---------- v0.1.7 PNG Sub-filter, configurable scaling & frame hash dedup (5) ----------

fn extract_idat_payload(png: &[u8]) -> Vec<u8> {
    let mut pos = 8usize;
    let mut idat = Vec::new();
    while pos + 12 <= png.len() {
        let len = u32::from_be_bytes([png[pos], png[pos + 1], png[pos + 2], png[pos + 3]]) as usize;
        let kind = &png[pos + 4..pos + 8];
        let data = &png[pos + 8..pos + 8 + len];
        if kind == b"IDAT" {
            idat.extend_from_slice(data);
        }
        pos += 12 + len;
    }
    idat
}

#[test]
fn test_png_sub_filter_roundtrip_pixel_exact() {
    let (w, h) = (5usize, 3usize);
    let mut bgra = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            let b = ((x * 37 + y * 13) % 256) as u8;
            let g = ((x * 19 + y * 53 + 10) % 256) as u8;
            let r = ((x * 71 + y * 29 + 200) % 256) as u8;
            bgra.extend_from_slice(&[b, g, r, 255]);
        }
    }
    let png = encode_bgra_to_png(&bgra, w as u32, h as u32).unwrap();
    let idat = extract_idat_payload(&png);
    let raw = miniz_oxide::inflate::decompress_to_vec_zlib(&idat).unwrap();
    assert_eq!(raw.len(), h * (1 + w * 3));

    for y in 0..h {
        let row = &raw[y * (1 + w * 3)..(y + 1) * (1 + w * 3)];
        assert_eq!(row[0], 1, "expected PNG Filter Type 1 (Sub)");
        let (mut pr, mut pg, mut pb) = (0u8, 0u8, 0u8);
        for x in 0..w {
            let r = row[1 + x * 3].wrapping_add(pr);
            let g = row[1 + x * 3 + 1].wrapping_add(pg);
            let b = row[1 + x * 3 + 2].wrapping_add(pb);
            pr = r;
            pg = g;
            pb = b;
            let src_i = (y * w + x) * 4;
            assert_eq!((r, g, b), (bgra[src_i + 2], bgra[src_i + 1], bgra[src_i]));
        }
    }
}

#[test]
fn test_png_sub_filter_scaled_roundtrip() {
    let (sw, sh) = (16usize, 8usize);
    let mut bgra = Vec::with_capacity(sw * sh * 4);
    for y in 0..sh {
        for x in 0..sw {
            bgra.extend_from_slice(&[(x * 15) as u8, (y * 30) as u8, 128u8, 255u8]);
        }
    }
    let (png, ow, oh) =
        cua_w::png_enc::encode_bgra_scaled_to_png(&bgra, sw as u32, sh as u32, 8).unwrap();
    assert_eq!((ow, oh), (8, 4));
    let idat = extract_idat_payload(&png);
    let raw = miniz_oxide::inflate::decompress_to_vec_zlib(&idat).unwrap();
    assert_eq!(raw.len(), (oh as usize) * (1 + (ow as usize) * 3));
    for y in 0..(oh as usize) {
        assert_eq!(raw[y * (1 + (ow as usize) * 3)], 1);
    }
}

#[test]
fn test_png_sub_filter_compresses_ui_gradient_compactly() {
    let (w, h) = (256usize, 64usize);
    let mut bgra = Vec::with_capacity(w * h * 4);
    for _y in 0..h {
        for x in 0..w {
            let v = x as u8;
            bgra.extend_from_slice(&[v, v, v, 255]);
        }
    }
    let png = encode_bgra_to_png(&bgra, w as u32, h as u32).unwrap();
    assert!(
        png.len() < (w * h * 3) / 10,
        "Sub-filtered PNG should compress smooth UI gradient to <10% raw size, got {} bytes",
        png.len()
    );
}

#[test]
fn test_frame_hash_64_deterministic_and_sensitive() {
    let mut buf = vec![0x20u8; 4096];
    let h1 = frame_hash_64(&buf);
    let h2 = frame_hash_64(&buf);
    assert_eq!(h1, h2);
    buf[2048] ^= 0x01;
    let h3 = frame_hash_64(&buf);
    assert_ne!(h1, h3);
}

#[test]
fn test_efficiency_config_v017_vision_defaults() {
    let cfg = default_cfg();
    assert_eq!(cfg.efficiency.screenshot_max_width, 1280);
    assert!(cfg.efficiency.dedup_unchanged_screenshot);
    let ex = sample_cfg();
    assert_eq!(ex.efficiency.screenshot_max_width, 1280);
    assert!(ex.efficiency.dedup_unchanged_screenshot);
}

// ---------- v0.1.8 strict OpenAI/Gemini cache_prompt compatibility (1) ----------

fn read_mock_http_body(reader: &mut std::io::BufReader<std::net::TcpStream>) -> Option<String> {
    use std::io::{BufRead, Read};
    let mut line = String::new();
    let mut content_len = 0usize;
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => return None,
            Ok(_) => {
                if line == "\r\n" || line == "\n" {
                    break;
                }
                if let Some((k, v)) = line.split_once(':') {
                    if k.trim().eq_ignore_ascii_case("content-length") {
                        content_len = v.trim().parse::<usize>().unwrap_or(0);
                    }
                }
            }
            Err(_) => return None,
        }
    }
    let mut body = vec![0u8; content_len];
    if content_len > 0 && reader.read_exact(&mut body).is_err() {
        return None;
    }
    Some(String::from_utf8_lossy(&body).to_string())
}

#[test]
fn test_http_400_unknown_cache_prompt_auto_fallback() {
    use std::io::{BufReader, Write};
    use std::net::TcpListener;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use std::thread;

    reset_http_pool();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let req_count = Arc::new(AtomicUsize::new(0));
    let req_count_srv = Arc::clone(&req_count);

    let srv = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream);

        let body1 = read_mock_http_body(&mut reader).unwrap();
        req_count_srv.fetch_add(1, Ordering::SeqCst);
        assert!(body1.contains("\"cache_prompt\":true"));
        let err_body = r#"{"error":{"message":"Invalid JSON payload received. Unknown name \"cache_prompt\": Cannot find field."}}"#;
        let r1 = format!(
            "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}",
            err_body.len(),
            err_body
        );
        reader.get_mut().write_all(r1.as_bytes()).unwrap();
        reader.get_mut().flush().unwrap();

        let body2 = read_mock_http_body(&mut reader).unwrap();
        req_count_srv.fetch_add(1, Ordering::SeqCst);
        assert!(!body2.contains("cache_prompt"));
        let ok_body =
            r#"{"choices":[{"message":{"content":"{\"status\":\"done\",\"steps\":[]}"}}]}"#;
        let r2 = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            ok_body.len(),
            ok_body
        );
        reader.get_mut().write_all(r2.as_bytes()).unwrap();
        reader.get_mut().flush().unwrap();
    });

    let mut cfg = default_cfg();
    cfg.api_base_url = format!("http://127.0.0.1:{port}/v1");
    cfg.efficiency.cache_prompt = true;

    let (parsed, _, _) = call_llm_vision_cached(&cfg, "m1", "sys", None, "state", None).unwrap();
    assert_eq!(parsed["status"], "done");
    reset_http_pool();
    srv.join().unwrap();
    assert_eq!(req_count.load(Ordering::SeqCst), 2);
}

// ---------- v0.1.9 visible-only safety stop & action-audit trace helpers (7) ----------

#[test]
fn test_safety_keyword_matches_visible_element_with_word_boundary() {
    use cua_w::config::find_safety_stop_keyword;

    let kws = vec![
        "captcha".to_string(),
        "2fa".to_string(),
        "验证码".to_string(),
    ];
    let tree = "\
[e1] Document \"Sign in\" (50.0,50.0)
  [e2] Text \"Please complete the CAPTCHA below\" (45.0,32.0)
";
    let hit = find_safety_stop_keyword(tree, &kws).expect("expected visible captcha match");
    assert_eq!(hit.keyword, "captcha");
    assert!(hit.matched_line.contains("[e2]"));

    let tree_2fa = "[e7] Button \"Enter 2FA code\" (50.0,60.0)";
    let hit2 = find_safety_stop_keyword(tree_2fa, &kws).expect("expected visible 2fa match");
    assert_eq!(hit2.keyword, "2fa");

    let tree_cjk = "[e9] Edit \"请输入短信验证码\" (50.0,40.0)";
    let hit3 = find_safety_stop_keyword(tree_cjk, &kws).expect("expected visible CJK match");
    assert_eq!(hit3.keyword, "验证码");
}

#[test]
fn test_safety_keyword_ignores_hidden_zero_area_nodes() {
    use cua_w::config::find_safety_stop_keyword;

    let kws = vec!["captcha".to_string(), "verification code".to_string()];
    let tree = "\
Text \"hidden captcha widget\"
Pane \"verification code modal (offscreen)\"
[e1] Button \"Continue\" (50.0,50.0)
";
    assert!(find_safety_stop_keyword(tree, &kws).is_none());
}

#[test]
fn test_safety_keyword_ignores_background_tab_items() {
    use cua_w::config::find_safety_stop_keyword;

    let kws = vec!["captcha".to_string(), "2fa".to_string()];
    let tree = "\
[e1] TabItem \"2FA Recovery Guide - Docs\" (12.0,2.5)
[e2] TabItem \"reCAPTCHA v3 Overview\" (28.0,2.5)
[e3] Document \"Dashboard\" (50.0,55.0)
  [e4] Button \"Refresh\" (80.0,20.0)
";
    assert!(find_safety_stop_keyword(tree, &kws).is_none());
}

#[test]
fn test_safety_keyword_ignores_alphanumeric_substrings() {
    use cua_w::config::find_safety_stop_keyword;

    let kws = vec!["2fa".to_string(), "captcha".to_string()];
    let tree = "\
[e1] Link \"commit 0x2fa9c8\" (30.0,40.0)
[e2] Text \"token_a2fa3_ok\" (30.0,50.0)
[e3] Text \"mycaptcha123\" (30.0,60.0)
";
    assert!(find_safety_stop_keyword(tree, &kws).is_none());
}

#[test]
fn test_lookup_element_label_finds_exact_id() {
    use cua_w::config::lookup_element_label;

    let tree = "\
[e1] Button \"First\" (10.0,10.0)
  [e12] Button \"Submit Order\" (42.5,61.0)
  [e120] Link \"Help\" (90.0,95.0)
";
    assert_eq!(
        lookup_element_label(tree, "e12").as_deref(),
        Some("[e12] Button \"Submit Order\" (42.5,61.0)")
    );
    assert_eq!(
        lookup_element_label(tree, "e1").as_deref(),
        Some("[e1] Button \"First\" (10.0,10.0)")
    );
    assert!(lookup_element_label(tree, "e99").is_none());
}

#[test]
fn test_sanitize_step_args_redacts_secrets_and_caps_text() {
    use cua_w::config::sanitize_step_args;

    let long_txt = "a".repeat(120);
    let sanitized = sanitize_step_args("type_text", &json!({"text": long_txt, "clear": true}));
    assert_eq!(sanitized["text_len"], 120);
    assert_eq!(sanitized["text"].as_str().unwrap().len(), 64);
    assert_eq!(sanitized["clear"], true);

    let secret_args = sanitize_step_args(
        "type_text",
        &json!({"text": "Bearer eyJ_dummy_secret_value"}),
    );
    assert_eq!(secret_args["text"], "<REDACTED_LINE>");
}

#[test]
fn test_compact_history_compatible_with_enriched_trace_results() {
    let hist = vec![json!({
        "turn": 1,
        "thought": "click submit",
        "results": [{
            "tool": "click",
            "ok": true,
            "args": {"element_id": "e12"},
            "resolved": {
                "element_id": "e12",
                "target": "[e12] Button \"Submit\" (42.5,61.0)",
                "norm_xy": [42.5, 61.0],
                "screen_xy": [640, 480],
                "via": "element_screen_pt"
            }
        }]
    })];
    assert_eq!(format_compact_history(&hist, 5), "T1:click:ok");
}
