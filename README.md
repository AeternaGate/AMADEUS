# AMADEUS

Lightweight, local-first AI assistant daemon and terminal interface written in Rust for **Windows 10/11** and **Linux** (including Wayland / X11).

[![License: GPL v3](https://img.shields.io/badge/License-GPLv3-crimson.svg)](LICENSE)
![Rust](https://img.shields.io/badge/Rust-2024%20edition%20%28MSRV%201.89%29-black.svg)

---

## Current Status: Stage 1 (MVP Complete)

Stage 1 delivers the core runtime, secure local IPC, OpenAI-compatible model routing, session persistence, and adaptive terminal UI:

- **Background Daemon (`amadeus-daemon`):**
  - Binds strictly to `127.0.0.1:0` with a fresh 32-byte `OsRng` token (`runtime/daemon.lock`).
  - Constant-time `Authorization: Bearer <token>` validation (`subtle::ConstantTimeEq`) and `403 Forbidden` rejection of browser `Origin` headers.
  - File-locked startup guard (`runtime/daemon.start.lock` via `fs2` + PID liveness check) and seamless `system.restart` handoff.
- **Portable Workspace & Storage (`amadeus-home/`):**
  - Path resolution: `--home <path>` -> `AMADEUS_HOME` -> OS `home.path` pointer -> interactive First-Run Wizard.
  - Restricted permissions on `config/secrets.toml` and `runtime/daemon.lock` (`0600` on Unix / user-only SID DACL on Windows).
  - Secret redaction (`SecretRegistry`) before writing 5 × 5 MB rotating logs (`logs/amadeus.log`).
  - Append-only crash-safe dialogue log (`memory/session/current.jsonl`).
- **Model Routing (`amadeus-providers`):**
  - Streaming SSE client (`reqwest` with `rustls-tls`) for **OpenRouter**, **custom OpenAI-compatible endpoints**, and **local servers** (Ollama / LM Studio).
  - Automatic fallback chain on `429` / `5xx` / timeout, offline local `/models` probe, and localized errors (`RU` / `EN`).
- **Terminal UI (`amadeus`):**
  - Interactive 6-step First-Run Wizard (`RU` / `EN`) with hidden API key input.
  - Responsive `ratatui` layout: ASCII header on `>= 35` rows, compact single-line bar on smaller terminals, 4 palettes (`crimson`, `amber`, `monochrome`, `obsidian`), collapsible technical cards, and `F2` settings modal.
  - Zero-token local slash commands: `/help`, `/clear`, `/status`, `/model [id]`, `/restart`, `/quit`.
  - Self-diagnostics via `amadeus doctor`.

---

## Architecture

```text
crates/
├── amadeus-ipc         # Versioned JSON IPC v1, DaemonLock, OsRng token, Bearer/Origin checks
├── amadeus-storage     # amadeus-home resolution, TOML configs, ACLs, SecretRegistry, JSONL, i18n
├── amadeus-providers   # OpenAI-compatible SSE client, OpenRouter/custom/local fallback chain
├── amadeus-core        # DialogueBackend, sliding history window, zero-token slash commands
├── amadeus-daemon      # WebSocket loopback server, broadcast queue, cancel, graceful restart
└── amadeus-tui         # `amadeus` CLI, First-Run Wizard, adaptive ratatui UI, `doctor`
```

---

## Quick Start

### Build from Source

Prerequisites: Rust toolchain `1.89+` (`cargo`, `rustc`).

```bash
git clone https://github.com/AeternaGate/AMADEUS.git
cd AMADEUS
cargo build --release --bins --workspace
```

Compiled binaries:
- `target/release/amadeus` (`amadeus.exe` on Windows)
- `target/release/amadeus-daemon` (`amadeus-daemon.exe` on Windows)

### Run

```bash
# Interactive launch (starts First-Run Wizard if not configured yet)
cargo run --bin amadeus

# Or run with an isolated profile directory
./target/release/amadeus --home ./my-amadeus-home

# Run environment diagnostics
./target/release/amadeus doctor
```

### Portable Installers

Once GitHub Releases are tagged (`v*`), portable builds can be installed to `<amadeus-home>/bin/`:

- **Linux (`x86_64`):**
  ```sh
  curl -fsSL https://raw.githubusercontent.com/AeternaGate/AMADEUS/main/installers/install.sh | sh
  ```
- **Windows (`x86_64` PowerShell):**
  ```powershell
  irm https://raw.githubusercontent.com/AeternaGate/AMADEUS/main/installers/install.ps1 | iex
  ```

---

## Controls & Commands

| Key / Command | Action |
| :--- | :--- |
| `Enter` | Send message / toggle selected tech block (in feed focus) |
| `Shift+Enter` / `Ctrl+J` | Insert newline |
| `Tab` | Switch focus between input and dialogue feed |
| `Ctrl+T` | Collapse / expand all technical blocks |
| `F2` / `Ctrl+S` | Open Settings modal (`language`, `palette`, `limits`, `profile`, `models`, `endpoints`) |
| `Ctrl+L` / `/clear` | Reset active session context |
| `Esc` | Cancel generation (`chat.cancel`) or close modal |
| `Ctrl+Q` / `/quit` | Exit TUI (daemon keeps running in background) |
| `/status` | Show active provider profile, models, preset, and session tokens |
| `/model <id>` | Switch active model and save to `amadeus.toml` |
| `/restart` | Graceful daemon restart with seamless TUI reconnect |

---

## Development & Tests

Tests follow a strict boundary-contract discipline: no real external API requests (in-process `127.0.0.1` mocks only) and hard `<= 2s` async timeouts.

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

See [AGENTS.md](AGENTS.md) for engineering rules, IPC v1 schema, and security invariants.

---

## Roadmap

- **Stage 1 (Done):** Core daemon, IPC v1, OpenRouter/custom/local routing, adaptive TUI, First-Run Wizard, `doctor`, release packaging.
- **Stage 2:** Emotion Engine (`<mood>`), Markdown memory + SQLite FTS5 (`rusqlite`), hybrid XML/native tool protocol, Diff review (`[A]/[R]/[E]`), `allowed_workspaces`, lightweight web search, MCP & ACP harnesses, `amadeus update` / `export` / `import`.
- **Stage 3:** Local RU/EN voice pipeline embedded in daemon (Vosk + optional `whisper.cpp`, bilingual Piper TTS, Wayland PTT).
- **Stage 4:** Lightweight desktop overlay (`winit` + `softbuffer` for 2D/GIF; optional `wry` for 3D VRM).
- **Stage 5:** Minecraft 1.21.1 NeoForge mod (companion repository `AeternaGate/amadeus-minecraft`) over IPC v1.

---

## License

GNU General Public License v3.0 or later ([LICENSE](LICENSE)).
