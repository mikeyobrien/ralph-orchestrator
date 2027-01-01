# Changelog

All notable changes to ralph-orchestrator are documented here.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Fixed

- RPC `get_state` reports the task store's counts (now including `failed`) and the in-progress task instead of zeros and no active task, and logs a warning when `tasks.jsonl` cannot be loaded.

## [2.14.1] - 2026-12-31

### Fixed

- Replaced all four Linux-only `nix::sys::wait::{Id, waitid}` calls (`hooks/executor.rs`, `pty_executor.rs`, `cli_executor.rs`, `swarm_runner.rs`) with a shared cross-platform Unix helper (`ralph_core::unix_process::poll_child_exited_nowait`) backed by `rustix::process::waitid`, fixing macOS (`aarch64-apple-darwin` and `x86_64-apple-darwin`) compilation while preserving non-reaping `WNOWAIT` semantics and `unsafe_code = "forbid"`.
- Aligned `ralph swarm post --kind` prompt/help strings from `dead_end` to `dead-end` in `factory_sugar.rs`, `software-factory-invariants-swarm.yml` (and its embedded copy), and `swarm_cli.rs` to match clap's kebab-case enum parsing.

### Changed

- Added a `Check macOS` CI job (`macos-15`, `cargo check --workspace --all-targets`) to `.github/workflows/ci.yml` so macOS compilation regressions are caught on every PR and `main` push.

## [2.14.0] - 2026-12-31

### Added

- Software Factory workflow and `factory:` top-level YAML sugar (`invariants`, `parallel_verify`, `planning`, `max_workers`), native `ralph factory init|probe|verify|gate|invariants|verdict` CLI (`verify --invariants --fanout-aspects`, `invariants red-gate|dispute-gate|helpers`, `init --with-invariants --parallel-verify --force`), `COMPASS.md` scaffold (`<=30` lines), and SHA-256-locked immutable `.ralph-invariants/_helpers.mjs` (#456).
- Bounded swarm semantics: `event_loop.swarm` global caps (`max_parallel_workers`, `max_tokens`, `trail_ttl_secs`, `allow_parallel_hats`) alongside per-hat `scale` (`min`/`max`/`recruit_on`) adaptive recruitment; `AggregateMode` (`Quorum`, `FirstVerified`, `VetoOnFail` with `cancel_remaining`); `IsolationMode` (`Auto`, `ReadOnly`, `Worktree`); `flock()`-protected `.ralph/swarm-trails.jsonl` with TTL evaporation and SHA-256 deduplication; `requires_seen` gating; and live `ralph swarm post|read` message board (`finding`, `dead-end`, `claim`, `veto`) (#456).
- Native `ProgressWatchdog` stall detection (`event_loop.stall_detection` across CLI, PTY, and ACP executors) terminating stalled loops with `TerminationReason::LoopStalled` (exit code `1`), calibrated against `agy` NDJSON traces (`max_identical_reads` default `2`), while preserving user `core.guardrails` verbatim (#456).
- Promoted Software Factory presets: `software-factory`, `software-factory-invariants`, `software-factory-swarm`, and `software-factory-invariants-swarm` (#456).
- Astra review and evidence workflows (independent signoff, reusable evidence packets, retained behavior checks, and the `code-assist-astra` preset) with shared runtime and test paths across CLI, core, adapters, and scenario runners.

### Changed

- Replaced `code-assist` with a lean two-hat implementation workflow featuring independent read-only review (#456).
- Bumped dashboard dependency `tailwind-merge` from `3.4.0` to `3.4.1` (#440).
- Shared task status, RPC helpers, and test fixtures across the web server and dashboard, handling pending tasks on the detail page while preserving existing actions and response contracts.
- Updated workspace formatting and lint compliance for Rust 1.101 `clippy` (including `clippy::ifs_as_logical_ops`) and `rustfmt` (#456).

### Fixed

- Deterministic local `ralph hats graph` rendering for `unicode`, `ascii`, `compact`, and `mermaid`, with `--format ai` kept as an explicit opt-in (#410, #456).
- OpenCode `--format json` NDJSON stream parser (`opencode_stream.rs`) reporting live input/output tokens, prompt cache read/write counts, context utilization, turn count, and cumulative USD cost from `step_finish` events (#441, #456).
- Wall-clock `hats.<hat>.timeout` enforcement on sequential activations, `TerminationType::WallTimeout` classification, termination hook guards, and ACP kill-race handling (#412, #456).
- Routed `default_publishes` through `gate_event` and suppressed `default_publishes` on non-zero backend exits (#456).
- Independent `64 KiB` output cap (`DEFAULT_SCRIPT_HAT_MAX_OUTPUT_BYTES`) for script hats (#456).
- Process-group `SIGKILL` cleanup on timeouts across CLI, PTY, gate, and hook executors (#456).
- Isolated sibling `.ralph-invariants/` writes during parallel runs and fixed swarm/factory preflight edge cases (#456).
- Fixed search, diagnostics, and cancellation regressions during the v2 simplification pass.

### Documentation

- Added fresh-context per-hat scratchpad isolation documentation and tests, with `prompt-log.md` recording `Scratchpad: disabled (fresh context)` or `Scratchpad: enabled (<path>)` when `RALPH_DIAGNOSTICS=1` (#414, #456).
- Moved the full agent guide to `docs/agent-guide.md` and trimmed `AGENTS.md` (#456).
- Recorded Ralph workflow experiments and parked v3 designs.
- Updated Software Factory and `code-assist` preset descriptions in `presets/index.json` (#456).
- Overhauled release documentation with the Software Factory quick-start guide (`docs/guide/software-factory.md`) and updated getting-started, CLI, configuration, presets, backends, and advanced swarm/stall-detection/event docs, plus `docs/reference/changelog.md`.

## [2.13.0] - 2026-12-15

### Added

- Antigravity (`agy`) backend support, selectable as `agy` or `antigravity` (#444). Headless runs use `agy --output-format stream-json` with a new NDJSON stream parser; the backend catalog, doctor auth checks (GEMINI_API_KEY, ANTIGRAVITY_API_KEY, gcloud ADC, or the Antigravity OAuth token file), presets, and e2e accept the new backend. Context window defaults to 1,000,000 tokens.
- Model-specific prompt fragments and a first-class hat model: hats and `cli` carry a `model:` field mapped to each backend flag, and top-level fragments append to a hat's instructions while its effective model matches (#424).

## [2.12.0] - 2026-11-13

### Added

- Cite NVIDIA’s “You Don’t Need Long Context” (arXiv 2611.05306) in the README as measured prior-art validation of Ralph’s reset-per-iteration context pattern.
- A notice when a later major version is out. It says the release has breaking changes and that updating does not install it, and links to the release's page. The TUI header shows it as its own badge; `ralph run` prints it after the run, at most once a day and only in a terminal. `RALPH_NO_UPDATE_CHECK=1` turns the update check off.

### Changed

- The TUI's update badge offers only releases of the major version you run. A later major version is no longer shown as an update.

### Fixed

- Text backends such as Codex are no longer stopped a few seconds into an iteration when their output quotes the `Event emitted:` message, as Ralph's own prompt does. Only the line `ralph emit` prints now starts the post-event grace deadline.

## [2.11.0] - 2026-11-12

### Added

- Script hats and event gates (#420).
- Per-hat `effort` setting, with presets and the core prompt rewritten for current Claude models (#415).
- OMP (oh-my-pi) backend (#358).
- Native Ralph hats for dsh, with validated draft restoration.
- `ralph clean --events` (#357).
- Opt-in `ralph hats validate --instructions` checks (#356).
- `ralph doctor` recognizes OrcaRouter as a named provider for models.dev backends (#364).
- Dev CLI builds report their Git hash in the version string (#396).

### Changed

- The build/review preset drops per-task bookkeeping and replans on signal (#416).
- Plugin and repo skills updated with lessons from live Ralph loops (#417).

### Fixed

- Headless runs report cost and token metrics; tests isolate event files; artifacts are auto-committed (#423).
- Termination hook payloads report the hat that actually executed (#422).
- A completion signal on the final iteration takes precedence over budget limits (#421).
- Post-event handoff success is preserved (#371).
- Spawned run stderr is drained continuously in the API (#373).
- The Claude adapter waits for stream result events (#355).
- MCP tool schema roots are inlined instead of emitted as bare `$ref` (#351).
- Clippy lints new in recent stable Rust (#378, #419).

## [2.10.1] - 2026-06-22

### Fixed

- Restore e2e mock-mode verification by passing prompts to the cassette-backed custom backend over stdin.
- Update the mock e2e single-iteration scenario to validate the completion signal instead of legacy scratchpad writes.
- Isolate gitignore integration tests from user/global Git exclude files.

## [2.10.0] - 2026-06-21

### Added

- Forge CLI backend integration.
- RObot (human-in-the-loop) RPC domain in the control plane, plus a file-backed web mode that drives human interaction through files instead of a live socket.
- Worktree loops can publish remote review branches, with rebase support.
- Local file-based hat imports in preflight, including import resolution and schema validation with imported-file context.
- On-demand export of TUI iteration buffers to disk: `e` exports the current iteration, `E` exports all iterations.
- Context-window utilization telemetry, surfaced in the TUI.

### Changed

- Updated the Pi backend package reference to `@earendil-works/pi-coding-agent`.
- Refreshed agent waves observability documentation and added the hat imports design spec.

### Fixed

- TUI search mode now captures typed query characters instead of leaking them to keybindings (e.g. an `e` in the query no longer triggers export); the `Search:` prompt, `N/M` match counter, and `n`/`N` navigation work again.
- Runtime now requires an explicit completion signal after guidance, preventing premature loop termination.
- Persist loop continue state across iterations.
- Honor per-hat scratchpad configuration in generated instructions.
- Drain ACP terminal output before exit so the final output is no longer truncated.
- Canonicalize Ralph artifact paths to avoid path-mismatch errors.
- Deduplicate MCP tool schemas exposed over the API.

## [2.9.3] - 2026-05-08

### Added

- `ralph-docs` skill for `llms.txt`-driven introspection.
- Unified preset mechanism under `-H <name>`, supporting both YAML and TOML presets.
- `ralph plan` support for the kiro-acp backend, including a completion fallback.
- Visual workflow editor (builder) with live agent observation.
- Per-hat scratchpad configuration.
- Hats can set a cancellation promise.
- Improved `--no-tui` UX with a loop banner, per-iteration footer, and resume hint.

### Changed

- Switched Linux distribution targets to musl for Amazon Linux 2 / 2023 compatibility.
- Documented global user config for hooks, added an FAQ section, and linked the autoloop authoring guide for the TOML preset format.

### Fixed

- Claude child sessions now default to `--setting-sources project,local`, preventing host user-level `~/.claude/settings.json` hooks, plugins, and MCP servers from leaking into Ralph orchestration runs. Users who want the old behavior can opt back in with `cli.args: ["--setting-sources", "user,project,local"]`.
- Route the text completion fallback through `check_completion_event()`.
- Propagate the `RALPH_EVENTS_FILE` env var and preserve late termination reasons.
- Prevent lingering text backends from stalling loop progression.
- Resolve Rust 1.95 `duration_suboptimal_units` clippy warnings.

### Security

- Replaced `source` with a safe variable parser in `sync-embedded-files.sh`.
- Use `npm ci` instead of `npm install` in `test-fresh-install.sh`.

## [2.9.2] - 2026-04-10

### Changed

- Added a post-publish `cargo install` smoke test to the release workflow for faster detection of broken release artifacts.
- Expanded `ralph doctor` auth environment variable detection for the Pi and Roo backends.
- Documented the Pi backend in the backend guide.

### Fixed

- Fixed Claude + TUI blank/stuck output on large prompts by avoiding the PTY stdin deadlock in non-interactive PTY execution.

## [2.9.1] - 2026-04-04

### Fixed

- `cargo install ralph-cli` fails due to cross-crate `#[path]` include of `tool_preview.rs` from `ralph-adapters` into `ralph-tui`. Moved `tool_preview` to a public module in `ralph-adapters` and added it as a proper dependency.

## [2.9.0] - 2026-04-03

### Added

- Agent waves for intra-loop parallel hat execution.
- Current branch display in the TUI header.
- Richer Copilot JSON stream event handling.

### Changed

- Improved rich TUI tool output and the end-to-end harness.
- Shifted coverage and Rust gate validation earlier in CI, with aligned local/GitHub checks.
- Refreshed documentation links and coverage publishing plumbing.

### Fixed

- TUI mouse toggle behavior.
- Scratchpad path resolution for loop state.
- Large prompt handoff for arg-based backends by routing through temp files.
- CLI executor streaming and inactivity-timeout handling.
- Self-loop event publishing guidance and backend contract validation coverage.

## [2.8.1] - 2026-03-16

### Changed

- Version bump for 2.8.1 release.

## [2.8.0] - 2026-03-10

### Added

- `ralph mcp serve` for exposing Ralph as a workspace-scoped MCP server over stdio.
- User-scoped default config discovery and support for per-user Ralph defaults.
- TUI update availability notices in the header.
- Human guidance can now trigger a clean restart request flow.

### Changed

- Consolidated the core preset set around the maintained workflows and refreshed preset docs, examples, and evaluation tooling.
- Refined PDD and code-task guidance to reduce Ralph-specific noise and improve handoff quality.

### Fixed

- Hardened multi-hat preset event contracts, late-event recovery, active hat display, and downstream debug/review handoffs.
- Preserved runtime limits from core config when using hats.
- Fixed headless loop runner backend selection.
- Made restart resumption use the required single-command shell flow and added contract coverage for it.

## [2.7.0] - 2026-03-06

### Added

- Per-project orchestrator lifecycle hooks v1.
- `kiro-acp` backend with ACP executor support.
- Subprocess TUI over JSON-RPC stdin/stdout.
- Improved TUI tool rendering for ACP-backed flows.

### Changed

- Simplified internal code paths by removing redundant clones and deduplicating `now_ts`.
- Replaced deprecated `Duration` method usage with `from_secs`.
- `ralph plan` PDD SOP now syncs from the canonical `strands-agents/agent-sop` upstream source, with a small Ralph-specific loop handoff addendum.
- Added embedded asset sync, check, and upstream refresh helpers for SOP maintenance.
- Unified and modernized preset documentation.
- Added `llms.txt` map generation and CI validation.
- Hardened web `tsx` preflight behavior and added funding metadata.

### Fixed

- Avoid self-lock contention in subprocess TUI mode.
- Accumulate Pi text deltas into flowing paragraphs in the TUI.
- Clean up zombie worktree loops more reliably.
- Fix ACP orphaned processes, garbled TUI output, and missing tool details.
- Resolve clippy issues and missing struct fields.

## [2.6.0] - 2026-02-25

### Added

- Rust RPC v1 control plane and web client migration to the new RPC contract.
- Shell completions support for `ralph` CLI.
- `fresh-eyes` preset with enforced review passes.

### Fixed

- Hat display no longer gets stuck on the previous iteration's hat.
- UTF-8 safe truncation to prevent panics on multi-byte characters.
- Hat-level backend shorthand `args` is honored for custom hats (including OpenCode).
- Deprecated `project.*` config keys now fail fast with a clear migration hint to `core.*`.

## [2.5.1] - 2026-02-14

### Changed

- Version bump for 2.5.1 release.

## [2.3.0] - 2025-01-28

### Added

- **Web Dashboard (Alpha)**: Full-featured web UI for monitoring and managing Ralph orchestration loops
  - React + Vite + TailwindCSS frontend with Fastify + tRPC + SQLite backend
  - `ralph web` command to launch both servers (backend:3000, frontend:5173)
  - Preflight checks and auto-install for fresh installs
  - Port conflict detection, labeled output, and automatic browser open
  - Node 22 pinned for backend dev with tsc+node compilation
- **Hats CLI**: Topology visualization and AI-powered diagrams (`ralph hats`)
- **Event Publishing Guide**: Skip topology display when a hat is already active
- **Parallel config gate**: `features.parallel` config option to control worktree spawning
- **Per-hat backend args**: `args` support in hat-level backend configurations
- **New presets**: Additional presets and improved workflow patterns
- **Documentation**: Reorganized docs with governance files and enhanced README

### Fixed

- Honor hat-level backend configuration and args overrides
- Backend dev workflow uses tsc+node instead of ts-node

## [2.2.5] - 2025-01-17

### Added

- Loop merge command (`ralph loop merge`) and custom backend args
- Config override support for core fields via CLI
- Mock adapter for cost-free E2E testing
- CI: Run mock E2E tests on every PR/push

### Fixed

- CI workaround for claude-code-action fork PR bug
- CI write permissions for handling fork PRs

## [2.2.4] - 2025-01-14

### Fixed

- TUI hang under npx process group
- Clarify cost display as estimate for subscription users

## [2.2.3] - 2025-01-12

### Added

- Multi-loop concurrency via git worktrees
- OBJECTIVE section in prompts to prevent goal drift
- Claude Code GitHub workflow

### Fixed

- UTF-8 truncation panics in event output

### Changed

- Updated preset configurations

## [2.2.2] - 2025-01-10

### Fixed

- Signal handler registration moved after TUI initialization
- Docs: markdown attribute on divs for badge rendering

## [2.2.1] - 2025-01-08

### Added

- CLI ergonomics: backend flag, builtin presets, URL configs
- Comprehensive MkDocs documentation site for v2

### Fixed

- TUI: require stdin to be terminal for TUI enablement
- MkDocs strict build failures
- Confession-loop preset updated to use `ralph emit` command

### Changed

- Modularized codebase and fixed TUI mode

[Unreleased]: https://github.com/mikeyobrien/ralph-orchestrator/compare/v2.14.1...HEAD
[2.14.1]: https://github.com/mikeyobrien/ralph-orchestrator/compare/v2.14.0...v2.14.1
[2.14.0]: https://github.com/mikeyobrien/ralph-orchestrator/compare/v2.13.0...v2.14.0
[2.13.0]: https://github.com/mikeyobrien/ralph-orchestrator/compare/v2.12.0...v2.13.0
[2.12.0]: https://github.com/mikeyobrien/ralph-orchestrator/compare/v2.11.0...v2.12.0
[2.11.0]: https://github.com/mikeyobrien/ralph-orchestrator/compare/v2.10.1...v2.11.0
[2.10.1]: https://github.com/mikeyobrien/ralph-orchestrator/compare/v2.10.0...v2.10.1
[2.10.0]: https://github.com/mikeyobrien/ralph-orchestrator/compare/v2.9.3...v2.10.0
[2.9.3]: https://github.com/mikeyobrien/ralph-orchestrator/compare/v2.9.2...v2.9.3
[2.9.2]: https://github.com/mikeyobrien/ralph-orchestrator/compare/v2.9.1...v2.9.2
[2.9.1]: https://github.com/mikeyobrien/ralph-orchestrator/compare/v2.9.0...v2.9.1
[2.9.0]: https://github.com/mikeyobrien/ralph-orchestrator/compare/v2.8.1...v2.9.0
[2.8.1]: https://github.com/mikeyobrien/ralph-orchestrator/compare/v2.8.0...v2.8.1
[2.8.0]: https://github.com/mikeyobrien/ralph-orchestrator/compare/v2.7.0...v2.8.0
[2.7.0]: https://github.com/mikeyobrien/ralph-orchestrator/compare/v2.6.0...v2.7.0
[2.6.0]: https://github.com/mikeyobrien/ralph-orchestrator/compare/v2.5.1...v2.6.0
[2.5.1]: https://github.com/mikeyobrien/ralph-orchestrator/compare/v2.5.0...v2.5.1
[2.3.0]: https://github.com/mikeyobrien/ralph-orchestrator/compare/v2.2.5...v2.3.0
[2.2.5]: https://github.com/mikeyobrien/ralph-orchestrator/compare/v2.2.4...v2.2.5
[2.2.4]: https://github.com/mikeyobrien/ralph-orchestrator/compare/v2.2.3...v2.2.4
[2.2.3]: https://github.com/mikeyobrien/ralph-orchestrator/compare/v2.2.2...v2.2.3
[2.2.2]: https://github.com/mikeyobrien/ralph-orchestrator/compare/v2.2.1...v2.2.2
[2.2.1]: https://github.com/mikeyobrien/ralph-orchestrator/compare/v2.2.0...v2.2.1
