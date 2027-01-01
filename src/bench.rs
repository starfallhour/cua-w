use crate::backend::DesktopBackend;
use crate::config::{redact_text, CuaConfig};
use crate::diff::{estimate_tokens, prune_uia_tree};
use crate::truncate_utf8;
use serde::Serialize;
use serde_json::{json, Value};
use std::thread;
use std::time::Instant;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LatencyStats {
    pub count: usize,
    pub min_ms: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub max_ms: f64,
    pub mean_ms: f64,
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

pub fn percentile_sorted(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    if sorted.len() == 1 {
        return sorted[0];
    }
    let clamped = p.clamp(0.0, 100.0);
    let rank = (clamped / 100.0) * (sorted.len() - 1) as f64;
    let lo = rank.floor() as usize;
    let hi = rank.ceil() as usize;
    let frac = rank - lo as f64;
    sorted[lo] + (sorted[hi] - sorted[lo]) * frac
}

impl LatencyStats {
    pub fn from_samples(samples: &[f64]) -> Self {
        let mut sorted: Vec<f64> = samples.iter().copied().filter(|v| v.is_finite()).collect();
        if sorted.is_empty() {
            return Self {
                count: 0,
                min_ms: 0.0,
                p50_ms: 0.0,
                p95_ms: 0.0,
                max_ms: 0.0,
                mean_ms: 0.0,
            };
        }
        sorted.sort_by(|a, b| a.total_cmp(b));
        let sum: f64 = sorted.iter().sum();
        Self {
            count: sorted.len(),
            min_ms: round2(sorted[0]),
            p50_ms: round2(percentile_sorted(&sorted, 50.0)),
            p95_ms: round2(percentile_sorted(&sorted, 95.0)),
            max_ms: round2(*sorted.last().unwrap_or(&0.0)),
            mean_ms: round2(sum / sorted.len() as f64),
        }
    }
}

#[derive(Debug, Clone)]
pub struct BenchOpts {
    pub app: String,
    pub runs: usize,
    pub warmup: usize,
    pub max_chars: Option<usize>,
    pub raw_tree: bool,
}

impl Default for BenchOpts {
    fn default() -> Self {
        Self {
            app: "Microsoft Edge".to_string(),
            runs: 10,
            warmup: 2,
            max_chars: None,
            raw_tree: false,
        }
    }
}

pub fn run_bench_with_backend<B: DesktopBackend>(
    backend: &B,
    cfg: &CuaConfig,
    opts: &BenchOpts,
) -> Result<Value, String> {
    if opts.runs == 0 {
        return Err("Bench --runs must be >= 1".to_string());
    }
    let win = backend.resolve_target_window(&opts.app, None)?;
    let max_chars = opts.max_chars.unwrap_or(cfg.efficiency.ui_tree_max_chars);

    let mut enum_ms = Vec::with_capacity(opts.runs);
    let mut cap_ms = Vec::with_capacity(opts.runs);
    let mut uia_ms = Vec::with_capacity(opts.runs);
    let mut prune_ms = Vec::with_capacity(opts.runs);
    let mut total_ms = Vec::with_capacity(opts.runs);

    let mut last_size = (0u32, 0u32);
    let mut last_png_bytes = 0usize;
    let mut last_uia_nodes = 0usize;
    let mut last_pruned_chars = 0usize;
    let mut last_pruned_tokens_est = 0usize;

    let total_iters = opts.warmup + opts.runs;
    for iter in 0..total_iters {
        let t_enum = Instant::now();
        let _ = backend.list_windows();
        let d_enum = t_enum.elapsed().as_secs_f64() * 1000.0;

        let t_obs = Instant::now();
        let (cap_res, uia_res) = thread::scope(|s| {
            let cap_handle = s.spawn(|| {
                let t_cap = Instant::now();
                let res = backend
                    .capture_window_png_scaled(win.hwnd, cfg.efficiency.screenshot_max_width);
                (res, t_cap.elapsed().as_secs_f64() * 1000.0)
            });
            let t_uia = Instant::now();
            let uia = backend.walk_uia_tree(win.hwnd, win.rect, 1500);
            let d_uia = t_uia.elapsed().as_secs_f64() * 1000.0;
            let cap = cap_handle
                .join()
                .map_err(|_| "capture thread panicked".to_string());
            (cap, (uia, d_uia))
        });
        let (cap_out, d_cap) = cap_res?;
        let (png, w, h) = cap_out?;
        let (uia_out, d_uia) = uia_res;
        let uia = uia_out?;

        let t_prune = Instant::now();
        let clean = redact_text(&uia.tree_text);
        let (pruned_len, pruned_toks) = if !opts.raw_tree && cfg.efficiency.prune_uia_tree {
            let (p, stats) = prune_uia_tree(&clean, max_chars);
            (p.len(), stats.pruned_tokens_est)
        } else {
            let mut s = clean;
            truncate_utf8(&mut s, max_chars);
            let toks = estimate_tokens(&s);
            (s.len(), toks)
        };
        let d_prune = t_prune.elapsed().as_secs_f64() * 1000.0;
        let d_total = t_obs.elapsed().as_secs_f64() * 1000.0;

        last_size = (w, h);
        last_png_bytes = png.len();
        last_uia_nodes = uia.node_count;
        last_pruned_chars = pruned_len;
        last_pruned_tokens_est = pruned_toks;

        if iter >= opts.warmup {
            enum_ms.push(d_enum);
            cap_ms.push(d_cap);
            uia_ms.push(d_uia);
            prune_ms.push(d_prune);
            total_ms.push(d_total);
        }
    }

    Ok(json!({
        "ok": true,
        "version": env!("CARGO_PKG_VERSION"),
        "app": opts.app,
        "window": win,
        "runs": opts.runs,
        "warmup": opts.warmup,
        "parallel_observe": true,
        "last_image_size": [last_size.0, last_size.1],
        "last_png_bytes": last_png_bytes,
        "last_uia_nodes": last_uia_nodes,
        "last_pruned_chars": last_pruned_chars,
        "last_pruned_tokens_est": last_pruned_tokens_est,
        "stats": {
            "window_enum_ms": LatencyStats::from_samples(&enum_ms),
            "capture_png_ms": LatencyStats::from_samples(&cap_ms),
            "uia_walk_ms": LatencyStats::from_samples(&uia_ms),
            "prune_ms": LatencyStats::from_samples(&prune_ms),
            "total_observe_ms": LatencyStats::from_samples(&total_ms),
        }
    }))
}
