# AGENTS.md

Guidance for coding agents working in `ralph-orchestrator`. Full reference (tenets, parallel loops, waves, RObot, diagnostics, smoke/E2E workflows): [docs/agent-guide.md](docs/agent-guide.md).

> The orchestrator is a thin coordination layer, not a platform. Agents are smart; let them do the work.

## Stack & Entrypoints

- **Rust workspace** (`Cargo.toml`):
  - `crates/ralph-cli`: CLI binary (`ralph run|plan|task|loops|wave|web|tools`)
  - `crates/ralph-core`: event loop (`event_loop/mod.rs`), hats, memories, tasks, waves, config
  - `crates/ralph-adapters`: CLI/ACP/PTY backend adapters
  - `crates/ralph-proto`, `crates/ralph-tui`, `crates/ralph-telegram`, `crates/ralph-e2e`, `crates/ralph-bench`
- **Web dashboard** (optional Node workspaces in `package.json`): `backend/` (Fastify/tRPC/SQLite), `frontend/` (React/Vite).
- **Presets**: `presets/*.yml` (mirrored to `crates/ralph-cli/presets/*.yml`).

## Build & Test Commands

```bash
cargo build --offline
cargo test --offline                         # Run workspace tests (use --test-threads=1 for ralph-cli if needed)
cargo test -p ralph-core smoke_runner        # Replay-based smoke tests
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --check
cargo run -p ralph-e2e -- --mock             # CI-safe mock E2E tests
```

## Key Runtime State & Env Vars

- `.ralph/agent/memories.md`, `.ralph/agent/tasks.jsonl`, `.ralph/loop.lock`, `.ralph/loops.json`
- `RALPH_DIAGNOSTICS=1` (structured diagnostics in `.ralph/diagnostics/`), `RALPH_TELEGRAM_BOT_TOKEN` (RObot)

## Rules

- Run `cargo test` before declaring work done; prefer replay-based smoke tests over live API calls.
- Never commit ephemeral files or weaken/remove `#[ignore]` on live integration tests.
- When changing `ralph tools` subcommands, update `crates/ralph-core/data/ralph-tools*.md`.
