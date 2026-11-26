# AMADEUS — Repository Engineering Rules

> **Note:** This repository-root `AGENTS.md` defines architecture, interface contracts, security invariants, and engineering discipline for AMADEUS development. It is distinct from the runtime `<amadeus-home>/AGENTS.md` created during profile initialization for external AI harnesses and user workspaces.

---

## 1. Workspace Architecture & Crate Boundaries

AMADEUS Stage 1 (MVP) is a cross-platform Rust workspace targeting **Windows 10/11** (`x86_64-pc-windows-msvc`) and **Linux** (CachyOS / Wayland & X11):

- Workspace settings in `Cargo.toml`: `resolver = "2"`, `license = "GPL-3.0-or-later"`.

### 6-Crate Workspace Layout

| Crate | Kind | Primary Dependencies | Responsibility |
| :--- | :--- | :--- | :--- |
| `amadeus-ipc` | `lib` | `serde`, `serde_json`, `subtle`, `rand` (`OsRng`), `chrono` | Versioned JSON IPC v1 (`IpcEnvelope`, `Channel`, event payloads), `DaemonLock` (`daemon.lock`), 32-byte `OsRng` hex token generation, `Origin` absence check, `subtle::ConstantTimeEq` Bearer token verification |
| `amadeus-storage` | `lib` | `toml`, `serde`, `uuid`, `tracing`, `tracing-subscriber`, `directories`, `fs2` | `amadeus-home/` path resolution (`--home` -> `AMADEUS_HOME` -> OS `home.path` -> Wizard), profile tree (`bin/`, `config/`, `runtime/`, `memory/{session,self,user,projects,knowledge}/`, `avatars/`, `models/`, `backups/`, `logs/`, `AGENTS.md`) & `portable`/`system` mode, atomic `amadeus.toml` & `secrets.toml` writes (`0o600` / user-only DACL), `SecretRegistry` log masking (`[REDACTED]`) with 5x5MB rotation (`logs/amadeus.log`), append-only `memory/session/current.jsonl` + crash-safe load, `RU`/`EN` i18n dictionaries, OS file locking (`daemon.start.lock`) & PID liveness |
| `amadeus-providers` | `lib` | `reqwest` (rustls), `tokio`, `tokio-stream`, `eventsource-stream` | `OpenAiCompatibleClient`, SSE parsing (`data: [DONE]`, `delta.content`, `usage`), OpenRouter (`HTTP-Referer`, `X-Title: AMADEUS`, `GET /api/v1/models` 3s timeout), custom & local endpoints (Ollama / LM Studio), `fast`/`strong` routing, fallback chain on `429`/timeout/`5xx`, fast offline `<local_endpoint>/models` probe (1–2s), localized error (`"Нет доступа к ИИ модели"` / `"No AI model available"`) |
| `amadeus-core` | `lib` | `amadeus-ipc`, `amadeus-storage`, `amadeus-providers` | Stage 1 dialogue orchestrator (`DialogueBackend` / `CoreBackend`), restoring `current.jsonl`, sliding history window (`history_window_turns`), system prompt (concise style, reply in language of last user turn), 0-token slash commands (`/help`, `/clear`, `/status`, `/model`, `/restart`, `/quit`) |
| `amadeus-daemon` | `bin` (`amadeus-daemon`) | `tokio`, `tokio-tungstenite`, `http`, `amadeus-core` | Background WebSocket server on `127.0.0.1:0`, `daemon.start.lock` startup race guard, `daemon.lock` lifecycle, `session.snapshot` on connect, multi-client `broadcast` (`chat.delta`, `chat.done`, `provider.status`), `chat.send` queue & `chat.cancel`, graceful `system.restart` |
| `amadeus-tui` | `bin` (`amadeus`) | `ratatui`, `crossterm`, `clap`, `tokio-tungstenite`, `amadeus-ipc`, `amadeus-storage` | CLI (`amadeus [--home <path>]`, `amadeus doctor [--home <path>]`), daemon discovery (`current_exe().parent()` -> `PATH`), autostart & reconnect (`50–500ms` backoff), non-TTY-testable 6-step First-Run Wizard (`RU`/`EN`), adaptive red UI (`>= 35` rows ASCII logo vs `< 35` rows 1-line header; palettes `crimson`/`amber`/`monochrome`/`obsidian`; collapsible tech cards, hotkeys, settings), `amadeus doctor` |

### Distribution Files (Stage 1, Milestone 1.5)
- `dist-workspace.toml`: `cargo-dist` configuration (Windows x64 / Linux x86_64).
- `installers/install.sh` (`curl | sh`) & `installers/install.ps1` (`irm | iex`): SHA-256 verification, install binaries to `<amadeus-home>/bin/`, register in `PATH`, **never** download voice models in base Stage 1 install.

### Explicit Stage 1 vs Stage 2–5 Scope Boundaries
Stage 1 MUST NOT implement Stage 2–5 features (interfaces/directories may only be scaffolded where explicitly specified):
- **No** SQLite FTS5 (`rusqlite`) search index.
- **No** Markdown memory population (`self/`, `user/`, `projects/`, `knowledge/`, `rolling_summary.md`).
- **No** Emotion Engine (`<mood>` state machine).
- **No** `<tool>` execution or XML output parser (`<say>`, `<thought>`, `<tool>`, `<memory>`, `<mood>`).
- **No** MCP client or external CLI harness (ACP / CLI-JSON adapter).
- **No** headless web search / HTML-to-Markdown parser.
- **No** local voice pipeline (Vosk STT, `whisper.cpp`, Piper TTS, Wayland PTT).
- **No** desktop avatar overlay (`2D/GIF/3D`, `wry`).
- **No** Minecraft 1.21.1 NeoForge mod (`.jar`).

---

## 2. IPC JSON v1 Contract (`amadeus-ipc`)

### Envelope (`IpcEnvelope`)
Every WebSocket text frame uses the versioned JSON v1 envelope:
```json
{
  "v": 1,
  "request_id": "req_...",
  "channel": "tui",
  "event_type": "chat.send",
  "payload": {},
  "timestamp": "2026-11-26T08:00:00Z"
}
```
- `v`: protocol version integer (`1`).
- `request_id`: correlation string.
- `channel`: Stage 1 active channels are `tui` and `system`. Reserved Stage 3/5 variants (`voice`, `minecraft:owner`, `minecraft:guest`) are parsed or rejected cleanly without breaking v1 compatibility.
- `event_type`: dot-separated event identifier.
- `payload`: event-specific JSON object.
- `timestamp`: RFC 3339 UTC timestamp string.

### Events & Payloads
- **Client -> Daemon:**
  - `system.ping` -> `{}`
  - `system.restart` -> `{}`
  - `chat.send` -> `{ "text": String }`
  - `chat.cancel` -> `{ "target_request_id": Option<String> }`
  - `session.reset` -> `{}`
  - `config.reload` -> `{}`
- **Daemon -> Client:**
  - `system.pong` -> `{ "pid": u32, "version": String }`
  - `system.restarting` -> `{ "reason": String }`
  - `system.error` -> `{ "code": String, "message": String }`
  - `chat.delta` -> `{ "request_id": String, "delta": String }`
  - `chat.done` -> `{ "request_id": String, "content": String, "tokens_in": u64, "tokens_out": u64, "model": String, "fallback_used": bool }`
  - `provider.status` -> `{ "status": "ok" | "rate_limited" | "fallback" | "offline", "provider": String, "model": String, "detail": Option<String> }`
  - `session.snapshot` -> `{ "messages": Vec<SessionSnapshotMessage>, "session_tokens_in": u64, "session_tokens_out": u64, "active_model": String, "active_provider": String }`

### Lock Files & Graceful Restart Protocol
- `runtime/daemon.lock`:
  ```json
  { "pid": 12345, "port": 54321, "token": "<64-lowercase-hex-chars>", "v": 1 }
  ```
- `runtime/daemon.start.lock`: OS file lock (`flock` on `#[cfg(unix)]`, `LockFileEx` on `#[cfg(windows)]`, via `fs2`) paired with PID liveness check to prevent startup races across concurrent `amadeus` launches.
- **Graceful Restart (`system.restart`):**
  1. Daemon emits `system.restarting` to connected clients.
  2. Daemon flushes `memory/session/current.jsonl` to disk and closes the WebSocket listener.
  3. Daemon spawns a new detached `amadeus-daemon` process and exits cleanly (removing stale lock as appropriate before/upon handoff; new daemon writes updated `daemon.lock` with new `pid`, `port`, and fresh 32-byte `OsRng` token).
  4. Clients observe connection close, re-read `runtime/daemon.lock` with `50–500ms` backoff, reconnect with the new Bearer token, and receive `session.snapshot`.

---

## 3. Security Invariants

1. **Loopback-Only Bind:** `amadeus-daemon` MUST bind strictly to `127.0.0.1:0` (OS-assigned ephemeral port). Never bind to `0.0.0.0` or non-loopback interfaces.
2. **CSWSH / `Origin` Rejection:** On HTTP WebSocket Upgrade, if an `Origin` header is present at all, reject immediately with `403 Forbidden`.
3. **Constant-Time Bearer Auth:** Generate a fresh 32-byte token from `OsRng` encoded as 64 lowercase hex characters per daemon start. Validate `Authorization: Bearer <token>` using `subtle::ConstantTimeEq`; reject missing/invalid tokens with `401 Unauthorized`.
4. **Atomic Writes & Restricted File Permissions:**
   - Write `config/amadeus.toml`, `config/secrets.toml`, and `runtime/daemon.lock` atomically via `<name>.tmp.<pid>` in the target directory -> `sync_all()` -> `rename()`.
   - Enforce restricted permissions on `config/secrets.toml` and `runtime/daemon.lock`: `0o600` (`PermissionsExt::from_mode(0o600)`) on `#[cfg(unix)]`, and current-user-only SID DACL on `#[cfg(windows)]`.
   - Remove `runtime/daemon.lock` on normal daemon shutdown.
5. **Log Masking (`SecretRegistry`):** Register all API keys from `secrets.toml` and the daemon ephemeral token in a thread-safe `SecretRegistry`. The `tracing` writer MUST replace every registered secret occurrence with `[REDACTED]` before writing to `logs/amadeus.log` (rotating across 5 files x 5 MB).
6. **Secret Isolation:** Never commit `secrets.toml`, never print secrets to stdout/stderr/TUI, never pass secrets in child-process environment variables, and never include secrets in future exports or AI tool contexts.

---

## 4. Mandatory `Тесты > Проект` (Test-First) Engineering Rule

All development across Stages 1–5 MUST follow **`Тесты > Проект`** (Test-First by contract):

1. **Contract Tests Before Implementation:** Before implementing each module/milestone, write **2–4 compact boundary contract tests** covering public crate APIs, security invariants, and error paths. Then write the minimal implementation needed to pass them.
2. **Hard Timeouts & Zero Polling Loops:** Every async/IPC test MUST wrap operations in a hard timeout `<= 2s` (e.g., `tokio::time::timeout(Duration::from_secs(2), ...)`), use deterministic channels/signals instead of polling `loop`s, and keep retry counts bounded (`max_retries <= 2`).
3. **Zero Real External API Calls:** Tests MUST NEVER contact real external APIs (OpenRouter, etc.) or spend tokens. Test SSE streaming, `429` rate-limits, `5xx` fallbacks, and offline behavior strictly against an in-process local mock server on `127.0.0.1`.
4. **No Test Bloat or Redundant Helper Tests:** Test module boundaries and real behavior — do NOT write unit tests for trivial getters, simple serde round-trips, or internal helpers, and do NOT re-run the entire workspace test suite after every small edit.
5. **Verification Cadence:**
   - During milestone development: run targeted tests (`cargo test -p <crate> <filter>`).
   - Once at the completion of each milestone/stage: run the full verification gate:
     - `cargo test --workspace`
     - `cargo clippy --workspace --all-targets -- -D warnings`
     - `cargo fmt --check`

---

## 5. Cross-Platform & Code Provenance Discipline

- **Cross-Platform Static Inspection (No WSL):** Primary build/test execution runs on Windows (`x86_64-pc-windows-msvc`). When WSL/Linux runners are unavailable, all `#[cfg(unix)]` code (`0o600` permissions, `flock`, `~/.config/amadeus/home.path`) and `installers/install.sh` MUST be carefully verified through static inspection and formatting/lint review.
- **Code Provenance & Integrity:**
  - Do NOT copy core implementation logic from existing open-source projects.
  - Do NOT delegate core functionality to external scripts or tools outside standard Rust build/test/packaging tooling.
  - All implementations must be genuine — never hardcode test results or create facade implementations.
- **Milestone Git Hygiene:** Commit cleanly at each milestone boundary (1.0–1.5). Preserve LF (`\n`) line endings without UTF-8 BOM across cross-platform files (`AGENTS.md`, `LICENSE`, `.gitignore`, `installers/install.sh`, Rust sources).
