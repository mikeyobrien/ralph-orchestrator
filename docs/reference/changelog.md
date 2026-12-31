# Changelog

All notable changes to Ralph Orchestrator will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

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
- Overhauled release documentation with the Software Factory quick-start guide (`docs/guide/software-factory.md`) and updated getting-started, CLI, configuration, presets, backends, and advanced swarm/stall-detection/event docs.

## [2.1.0] - 2026-01-20

### Added

- **TUI Iteration Architecture**: Refactored TUI to iteration-based model with snapshot testing
  - Each iteration gets its own buffer for clean separation
  - Iteration switcher (←/→ arrows) to review previous iterations
  - Snapshot-based testing for TUI components

### Fixed

- **TUI Content Display**: Removed ellipsis truncation that was cutting off content mid-word
  - Long lines now soft-wrap at viewport boundaries instead of being truncated with "..."
- **TUI Autoscroll**: Content now autoscrolls to keep latest output visible
- **TUI Artifacts**: Fixed viewport buffer clearing to prevent visual artifacts when switching iterations
- **Markdown Boundaries**: Preserved line boundaries when rendering markdown content
- **Backend Support**: Added `opencode` and `copilot` to valid backends for `ralph init` (#75, #77)
- **Interrupt Handling**: Fixed Ctrl+C race condition where process continued executing after interrupt (#76)

## [2.0.0] - 2026-01-14

### Added

- **Hatless Ralph Architecture**: Ralph is now a constant coordinator with optional hats
  - Solo mode: Ralph handles all events (no hats configured)
  - Multi-hat mode: Ralph orchestrates multiple specialized hats
  - Per-hat backend configuration (each hat can use different AI agent)
  - Default publishes: Hats can specify fallback events
- **JSONL Event Format**: Events written to `.ralph/events-YYYYMMDD-HHMMSS.jsonl` instead of XML in output
  - Each run creates unique timestamped events file for isolation
  - Structured event format: `{"topic":"...", "payload":"...", "ts":"..."}`
  - `ralph emit` command for safe event emission
  - EventReader for reading new events since last read
  - Backward compatible with existing event topics
- **Interactive TUI Mode**: Full-screen terminal UI for agent interaction
  - Embedded terminal widget with PTY integration
  - Prefix commands (Ctrl+a): quit, help, pause, skip, abort
  - Scroll mode with navigation (j/k/arrows/Page Up/Down/g/G)
  - Search in scroll mode (/ and ? for forward/backward, n/N for next/prev)
  - Iteration boundary handling (screen clears between iterations)
  - Configurable prefix key in ralph.yml
- **Mock Backend Testing**: Deterministic E2E testing with scripted responses
  - MockBackend for testing without real AI agents
  - Scenario YAML format for test cases
  - 5 scenario tests covering solo mode, multi-hat, orphaned events, default_publishes, mixed backends

### Changed

- **BREAKING**: No default hats - empty config = solo Ralph mode
- **BREAKING**: Planner hat removed from all presets
- **BREAKING**: Events must be written to `.ralph/` directory (XML format deprecated)
- **BREAKING**: HatRegistry no longer creates default planner/builder hats
- CLI flag `--tui` launches TUI mode for visual observation
- TUI mode provides scroll and search navigation while removing execution controls (pause, skip, abort)
- HatConfig now includes `backend` and `default_publishes` fields
- InstructionBuilder adds `build_hatless_ralph()` for new prompt format
- EventLoop uses EventReader instead of EventParser

### Removed

- **BREAKING**: XML event format no longer supported
- **BREAKING**: Automatic planner/builder hat creation

### Migration

See [Migration Guide](../migration/v2-hatless-ralph.md) for upgrading from v1.x.

## [1.2.3] - 2026-01-12

### Changed

- Documentation and version metadata updates

## [1.2.2] - 2026-01-08

### Added

- **Kiro CLI Integration**: Successor to Q Chat CLI support
  - Full support for `kiro-cli chat` command
  - Automatic fallback to legacy `q` command if Kiro is not found
  - Configurable via `kiro` adapter settings
  - Preserves all Q Chat functionality with new branding
- **Completion Marker Detection**: Task can now signal completion via `- [x] TASK_COMPLETE` checkbox marker in prompt file
  - Orchestrator checks for marker before each iteration
  - Immediately exits loop when marker is found
  - Supports both `- [x] TASK_COMPLETE` and `[x] TASK_COMPLETE` formats
- **Loop Detection**: Automatic detection of repetitive agent outputs using rapidfuzz
  - Compares current output against last 5 outputs
  - Uses 90% similarity threshold to detect loops
  - Prevents infinite loops from runaway agents
- New dependency: `rapidfuzz>=3.0.0,<4.0.0` for fast fuzzy string matching
- Documentation static site with MkDocs
- Comprehensive API reference documentation
- Additional example scenarios
- Performance monitoring tools

### Changed

- Improved error handling in agent execution
- Enhanced checkpoint creation logic
- `SafetyGuard.reset()` now also clears loop detection history

### Fixed

- Race condition in state file updates
- Memory leak in long-running sessions

## [1.2.0] - 2025-12

### Added

- **ACP (Agent Client Protocol) Support**: Full integration with ACP-compliant agents
  - JSON-RPC 2.0 message protocol implementation
  - Permission handling with four modes: `auto_approve`, `deny_all`, `allowlist`, `interactive`
  - File operations (`fs/read_text_file`, `fs/write_text_file`) with security validation
  - Terminal operations (`terminal/create`, `terminal/output`, `terminal/wait_for_exit`, `terminal/kill`, `terminal/release`)
  - Session management and streaming updates
  - Agent scratchpad mechanism for context persistence across iterations
- New CLI options: `--acp-agent`, `--acp-permission-mode`
- ACP configuration support in `ralph.yml` under `adapters.acp`
- Environment variable overrides: `RALPH_ACP_AGENT`, `RALPH_ACP_PERMISSION_MODE`, `RALPH_ACP_TIMEOUT`
- 305+ new ACP-specific tests

### Changed

- Expanded test suite to 920+ tests
- Updated documentation for ACP support

## [1.1.0] - 2025-12

### Added

- Async-first architecture for non-blocking operations
- Thread-safe async logging with rotation and security masking
- Rich terminal output with syntax highlighting
- Inline prompt support (`-p "your task"`)
- Claude Agent SDK integration with MCP server support
- Async git checkpointing (non-blocking)
- Security validation system with path traversal protection
- Sensitive data masking in logs (API keys, tokens, passwords)
- Thread-safe configuration with RLock
- VerboseLogger with session metrics and re-entrancy protection
- Iteration statistics tracking with memory-efficient storage

### Changed

- Expanded test suite to 620+ tests
- Improved error handling with ClaudeErrorFormatter
- Enhanced signal handling with subprocess-first cleanup

### Fixed

- Division by zero in countdown progress bar
- Process reference leak in QChatAdapter
- Blocking file I/O in async functions
- Exception chaining in error handlers

## [1.0.3] - 2025-09-07

### Added

- Production deployment guide
- Docker support with Dockerfile and docker-compose.yml
- Kubernetes deployment manifests
- Health check endpoint for monitoring

### Changed

- Improved resource limit handling
- Enhanced logging with structured JSON output
- Updated dependencies to latest versions

### Fixed

- Git checkpoint creation on Windows
- Agent timeout handling in edge cases

## [1.0.2] - 2025-09-07

### Added

- Q Chat integration improvements
- Real-time metrics collection
- Interactive CLI mode
- Bash and ZSH completion scripts

### Changed

- Refactored agent manager for better extensibility
- Improved context window management
- Enhanced progress reporting

### Fixed

- Unicode handling in prompt files
- State persistence across interruptions

## [1.0.1] - 2025-09-07

### Added

- Gemini CLI integration
- Advanced context management strategies
- Cost tracking and estimation
- HTML report generation

### Changed

- Optimized iteration performance
- Improved error recovery mechanisms
- Enhanced Git operations

### Fixed

- Agent detection on macOS
- Prompt archiving with special characters
- Checkpoint interval calculation

## [1.0.0] - 2025-09-07

### Added

- Initial release with core functionality
- Claude CLI integration
- Q Chat integration
- Git-based checkpointing
- Prompt archiving
- State persistence
- Comprehensive test suite
- CLI wrapper script
- Configuration management
- Metrics collection

### Features

- Auto-detection of available AI agents
- Configurable iteration and runtime limits
- Error recovery with exponential backoff
- Verbose and dry-run modes
- JSON configuration file support
- Environment variable configuration

### Documentation

- Complete README with examples
- Installation instructions
- Usage guide
- API documentation
- Contributing guidelines

## [0.9.0] - 2025-09-06 (Beta)

### Added

- Beta release for testing
- Basic orchestration loop
- Claude integration
- Simple checkpointing

### Known Issues

- Limited error handling
- No metrics collection
- Single agent support only

## [0.5.0] - 2025-09-05 (Alpha)

### Added

- Initial alpha release
- Proof of concept implementation
- Basic Ralph loop
- Manual testing only

---

## Version History Summary

### Major Versions

- **1.0.0** - First stable release with full feature set
- **0.9.0** - Beta release for community testing
- **0.5.0** - Alpha proof of concept

### Versioning Policy

We use Semantic Versioning (SemVer):

- **MAJOR** version for incompatible API changes
- **MINOR** version for backwards-compatible functionality additions
- **PATCH** version for backwards-compatible bug fixes

### Deprecation Policy

Features marked for deprecation will:

1. Be documented in the changelog
2. Show deprecation warnings for 2 minor versions
3. Be removed in the next major version

### Support Policy

- **Current version**: Full support with bug fixes and features
- **Previous minor version**: Bug fixes only
- **Older versions**: Community support only

## Upgrade Guide

### From 0.x to 1.0

1. **Configuration Changes**
   - Old: `max_iter` → New: `max_iterations`
   - Old: `agent_name` → New: `agent`

2. **API Changes**
   - `RalphOrchestrator.execute()` → `RalphOrchestrator.run()`
   - Return format changed from tuple to dictionary

3. **File Structure**
   - State files moved from `.ralph/` to `.agent/metrics/`
   - Checkpoint format updated

### Migration Script

```bash
#!/bin/bash
# Migrate from 0.x to 1.0

# Backup old data
cp -r .ralph .ralph.backup

# Create new structure
mkdir -p .agent/metrics .agent/prompts .agent/checkpoints

# Migrate state files
mv .ralph/*.json .agent/metrics/ 2>/dev/null

# Update configuration
if [ -f "ralph.conf" ]; then
    python -c "
import json
with open('ralph.conf') as f:
    old_config = json.load(f)
# Update keys
old_config['max_iterations'] = old_config.pop('max_iter', 100)
old_config['agent'] = old_config.pop('agent_name', 'auto')
# Save new config
with open('ralph.json', 'w') as f:
    json.dump(old_config, f, indent=2)
"
fi

echo "Migration complete!"
```

## Release Process

### 1. Pre-release Checklist

- [ ] All tests passing
- [ ] Documentation updated
- [ ] `CHANGELOG.md` updated
- [ ] Workspace version bumped in `Cargo.toml`
- [ ] npm package version bumped in `package.json`
- [ ] README/install examples tested
- [ ] Release workflow secrets and npm trusted publishing still configured

### 2. Release Steps

Ralph uses the tag-driven GitHub Actions workflow in `.github/workflows/release.yml`.
The release is created automatically by `cargo-dist`, then crates.io and npm publish jobs run.

```bash
# 1. Update release metadata
$EDITOR Cargo.toml
$EDITOR package.json
$EDITOR CHANGELOG.md

# 2. Validate locally
cargo test
cargo package -p ralph-cli --allow-dirty --list > /dev/null
npm test

# 3. Commit the release prep
git add Cargo.toml Cargo.lock package.json CHANGELOG.md README.md docs/
git commit -m "release: prepare vX.Y.Z"

# 4. Tag the release
git tag -a vX.Y.Z -m "vX.Y.Z"

# 5. Push the branch and tag
git push origin main
git push origin vX.Y.Z

# 6. Monitor the release workflow
gh run watch --workflow Release

# 7. Verify published outputs
gh release view vX.Y.Z
cargo install ralph-cli --version X.Y.Z
npm view @ralph-orchestrator/ralph-cli version
```

### 3. What the automated workflow publishes

On a successful tag push, the release workflow will:

- build GitHub Release archives/installers with `cargo-dist`
- create the GitHub Release automatically
- publish workspace crates to crates.io in dependency order
- publish the npm package via trusted publishing

### 4. Post-release

- [ ] Smoke-test npm install
- [ ] Smoke-test Cargo install
- [ ] Smoke-test the GitHub Releases shell installer
- [ ] Announce the release
- [ ] Update any external package taps or mirrors
- [ ] Plan the next release

## Contributors

Thanks to all contributors who have helped improve Ralph Orchestrator:

- Geoffrey Huntley (@ghuntley) - Original Ralph Wiggum technique
- Community contributors via GitHub

## How to Contribute

See [CONTRIBUTING.md](../contributing.md) for details on:

- Reporting bugs
- Suggesting features
- Submitting pull requests
- Development setup

## Links

- [GitHub Repository](https://github.com/mikeyobrien/ralph-orchestrator)
- [Issue Tracker](https://github.com/mikeyobrien/ralph-orchestrator/issues)
- [Discussions](https://github.com/mikeyobrien/ralph-orchestrator/discussions)
- [Documentation](https://mikeyobrien.github.io/ralph-orchestrator/)
