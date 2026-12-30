# cua-w

[![CI](https://img.shields.io/github/actions/workflow/status/starfallhour/cua-w/ci.yml?branch=main&label=CI)](https://github.com/starfallhour/cua-w/actions/workflows/ci.yml)
[![Latest Release](https://img.shields.io/github/v/release/starfallhour/cua-w?label=release)](https://github.com/starfallhour/cua-w/releases/latest)
[![License: MIT](https://img.shields.io/github/license/starfallhour/cua-w?color=yellow)](LICENSE)
![Platform: Windows](https://img.shields.io/badge/platform-Windows-0078D4)

A tiny, native Rust Windows Computer-Use Agent (CUA) engine and stdio MCP server.

`cua-w` talks directly to raw Win32 FFI (`EnumWindows`, `PrintWindow`, `SendInput`) and COM `IUIAutomation` with only **3 direct crates** (`serde`, `serde_json`, `miniz_oxide` — 13 total transitive crates, 8 linked into the release binary). No `windows-rs`, no `tokio`, no `reqwest`, no Python or Node runtime. It compiles down to a single **~700 KB** release binary with sub-second full window observation.

## Measured Performance

On a 25-tab Microsoft Edge window (Windows 11):

| Stage | Latency | Notes |
| --- | --- | --- |
| `EnumWindows` | `13 ms` | Replaces multi-second Node/Python MCP cold starts |
| `PrintWindow` + PNG encode | `75 ms` | 1549x925 -> 75 KB PNG (`miniz_oxide`) |
| COM `IUIAutomation` tree + prune | `807 ms` | Character footprint cut by ~72% |
| **Full end-to-end observation** | **`895 ms`** | Screenshot + pruned accessibility tree |

## Key Features

- **Minimal dependency footprint** — raw Win32/COM FFI, custom single-pass downscale + PNG encoder (256-entry CRC32 LUT), parallel UIA + screenshot observation, adaptive window settle, and built-in HTTP/1.1 client for any local OpenAI-compatible vision endpoint (`llama-server`, `vllm`, `ollama`, or local proxy).
- **Token-efficient observation** — UIA tree pruning, screen diff gating, and `vision_mode: "auto"` to skip screenshots when the text tree already carries enough signal.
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

Copy `config.example.json` to `config.json` and point `api_base_url` at any OpenAI-compatible `http://` endpoint (e.g. `llama-server`, `vllm`, `ollama`, or a local HTTPS proxy). Set your key via the `CUA_W_API_KEY` or `OPENAI_API_KEY` environment variable.

## Usage

```powershell
# List visible windows (~13 ms)
cua-w apps

# Capture pruned UIA tree + screenshot (<0.9 s)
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
