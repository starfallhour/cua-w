# cua-w

[![CI](https://img.shields.io/github/actions/workflow/status/starfallhour/cua-w/ci.yml?branch=main&label=CI)](https://github.com/starfallhour/cua-w/actions/workflows/ci.yml)
[![Latest Release](https://img.shields.io/github/v/release/starfallhour/cua-w?label=release)](https://github.com/starfallhour/cua-w/releases/latest)
[![License: MIT](https://img.shields.io/github/license/starfallhour/cua-w?color=yellow)](LICENSE)
![Platform: Windows](https://img.shields.io/badge/platform-Windows-0078D4)

A tiny, native Rust Windows Computer-Use Agent (CUA) engine and stdio MCP server.

`cua-w` talks directly to raw Win32 FFI (`EnumWindows`, `PrintWindow`, `SendInput`) and COM `IUIAutomation` (with batched `IUIAutomationCacheRequest`) with only **3 direct crates** (`serde`, `serde_json`, `miniz_oxide` — 13 total transitive crates, 8 linked into the release binary). No `windows-rs`, no `tokio`, no `reqwest`, no Python or Node runtime. It compiles down to a single **<1 MB** (`~895 KB` in `v0.1.7`) release binary with sub-second full window observation.

## Reference Benchmark (Author Machine)

Author-measured on Windows 11 (`x86_64`) via `cua-w bench` (`v0.1.4+`, `IUIAutomationCacheRequest` + thread-local COM session reuse). Actual latency depends on hardware, OS load, and the target window's UIA tree depth:

| Target Window | Stage | v0.1.3 (uncached) | v0.1.4+ (`CacheRequest`) | Notes |
| --- | --- | --- | --- | --- |
| Microsoft Edge (16 tabs, 552 nodes) | `IUIAutomation` tree walk (p50) | `1,980 ms` | **`204 ms`** (`~9.7×`) | Identical 552 nodes / 9,034 pruned chars (`~2,179` est. tokens in `v0.1.5`) |
| Microsoft Edge (16 tabs, 3085×1837) | **Full parallel observe** (p50) | `1,980 ms` | **`211 ms`** (`~9.4×`) | Screenshot + pruned accessibility tree |
| Windows Terminal (22 nodes) | `IUIAutomation` tree walk (p50) | — | **`52 ms`** | `total_observe_ms` p50 `67 ms` |
| Trae IDE (14 nodes) | `IUIAutomation` tree walk (p50) | — | **`39 ms`** | `total_observe_ms` p50 `132 ms` |

**Token & KV-cache slimming (`v0.1.5`):** `prompts/system_prompt.md` trimmed `-38.7%` (`2,931 B` → `1,796 B`), multi-turn history compressed into single-line telegraph summaries (`T1:click:ok,type_text:ok | T2:...`), and the invariant `system` + static `Goal / Target app` prefix kept ahead of dynamic state/screenshots with `cache_prompt: true` (default) plus zero-dep `estimate_tokens` reporting in `bench` and `run`.

**Transport & COM session hardening (`v0.1.6`):** built-in HTTP/1.1 client reuses thread-local Keep-Alive TCP connections with exact `Content-Length`/chunked framing, transparent stale-socket reconnect, and bounded exponential backoff retries on transient `408/429/502/503/504` (honoring `Retry-After`, configurable via `http_max_retries`, default `2`); remaining UIA fallback paths (`uia_invoke_at_point`, `uia_set_value_focused`) now reuse the thread-local COM `UiaSession` and batched `CacheRequest`.

**Vision payload slimming & frame dedup (`v0.1.7`):** PNG encoder upgraded from Filter Type 0 (None) to Filter Type 1 (Sub) with zero extra allocation for smaller desktop UI screenshots; added configurable `screenshot_max_width` (default `1280`) and 64-bit FNV-1a frame-hash deduplication (`dedup_unchanged_screenshot`, default `true`) in `run` to skip re-uploading identical consecutive frames (automatically bypassed when the model requests `need_vision: true`).

**Strict OpenAI / Gemini API compatibility (`v0.1.8`):** `efficiency.cache_prompt` now defaults to `false` (opt-in for `llama-server` / backends supporting the non-standard `cache_prompt` field) so strict OpenAI-compatible gateways (such as Google Gemini) never reject requests with HTTP `400 Unknown name "cache_prompt"`, while still preserving automatic prefix KV caching via the invariant `system` + static prefix layout; if `cache_prompt: true` is explicitly set and rejected with HTTP `400` mentioning `cache_prompt`, `cua-w` automatically strips the field and retries once.

**Action-audit traces & visible-only safety stops (`v0.1.9`):** `safety_stop_keywords` now scans only visible on-screen UIA elements (`[eN]` with bounding boxes, excluding background browser `TabItem` entries) using ASCII word-boundary matching and logs the exact `matched_line` when triggered; `trace.jsonl` now records redacted `thought`, `changed_ratio`, active `window`, sanitized `args`, and resolved execution metadata (`element_id`, UIA `target` label, `norm_xy`, `screen_xy`, normalized `hotkey`, `via`) for every step without inflating prompt history tokens.

Reproduce on your own Windows machine with the built-in benchmark subcommand (e.g., against Edge or built-in Notepad):

```powershell
cua-w bench --app "Microsoft Edge" --runs 10 --warmup 2
cua-w bench --app "Notepad" --runs 10 --warmup 2
```

## Key Features

- **Minimal dependency footprint** — raw Win32/COM FFI, batched `IUIAutomationCacheRequest` subtree caching with thread-local COM session reuse, custom single-pass downscale + PNG encoder (256-entry CRC32 LUT), parallel UIA + screenshot observation, adaptive window settle, and built-in plaintext HTTP/1.1 client (no TLS) for local OpenAI-compatible vision endpoints (`llama-server`, `vllm`, `ollama`, or a local HTTPS reverse proxy).
- **Token-efficient & KV-cache-friendly observation** — UIA tree pruning with zero-width/whitespace normalization, screen diff gating, `vision_mode: "auto"` to skip screenshots when the text tree already carries enough signal, invariant `system` + static task prefix layout with `cache_prompt: true` for prefix KV caching (`llama-server` / `vllm` / OpenAI), compact telegraph turn history, and built-in token estimation.
- **Built-in safety guardrails** — blocks dangerous hotkeys (`win+r`, `alt+f4`, `ctrl+alt+del`, etc.), sensitive apps (password managers, `regedit`, `taskmgr`), and stops on CAPTCHA/2FA keywords.
- **stdio MCP server** — mount `cua-w.exe mcp` directly inside Claude Code, Codex, Cursor, or any MCP client.

## Build

Requires Windows and a stable Rust toolchain (MSVC).

```powershell
cargo test
cargo build --release
```

The release binary is written to `target\release\cua-w.exe`.

## Configuration

Copy `config.example.json` to `config.json` and point `api_base_url` at an OpenAI-compatible `http://` endpoint (e.g. `llama-server`, `vllm`, `ollama`, or a local reverse proxy). Set your key via the `CUA_W_API_KEY` or `OPENAI_API_KEY` environment variable. Under `efficiency`, `cache_prompt` (default `false`; set `true` for `llama-server`) toggles the `llama.cpp` `cache_prompt` request field, and `compact_history_turns` (default `5`) controls how many recent turns are kept in compact telegraph format.

> **Transport note (HTTP only, no built-in TLS):** To stay at 3 direct crates with zero TLS stack, `cua-w` only speaks plaintext `http://`. Direct `https://` URLs are rejected; non-localhost `http://` hosts are also blocked by default unless `"allow_insecure_http": true` is explicitly set in `config.json`. For remote HTTPS APIs, route through a local reverse proxy on `127.0.0.1`.

## Usage

```powershell
# List visible windows
cua-w apps

# Capture pruned UIA tree + screenshot
cua-w state --app "Microsoft Edge"

# Benchmark observation latency (min / p50 / p95 / max / mean)
cua-w bench --app "Microsoft Edge" --runs 10 --warmup 2

# Check engine + vision endpoint health
cua-w health

# Dry-run 1 planning step without clicking
cua-w run --app "Microsoft Edge" --goal "Switch to the Output tab" --dry-run

# Run as a stdio MCP server
cua-w mcp
```

## License

MIT
