# Loop Detection & Stall Protection

In Ralph Orchestrator (`v2.14.0`), stuck-loop protection operates across two complementary layers:

1. **Native engine `ProgressWatchdog`** (`crates/ralph-adapters/src/stall_detector.rs`) — Monitors normalized tool calls and lightweight workspace/events progress probes inside every iteration across CLI, PTY, ACP, and wave-worker executors, without relying on prompt prose.
2. **Behavioral guardrails (`core.guardrails`)** — Remains the first-class user-facing prompt layer on top for workflow invariants (fresh context, search before assuming, backpressure, live testing, decision recording, atomic commits).

Loop-level termination checks (`LoopThrashing`, `LoopStale`, `ValidationFailure`, `MaxIterations`, `MaxScriptRuns`, `MaxRuntime`, `MaxCost`, `MaxTokens`) backstop both layers.

> **Note:** Earlier versions of this page described a legacy Python `SafetyGuard` class based on `rapidfuzz` output similarity. That mechanism is superseded in Ralph Orchestrator `v2.14.0` by the native Rust `ProgressWatchdog` and event-loop termination checks documented below.

## Native Engine `ProgressWatchdog`

Configure `ProgressWatchdog` under `event_loop.stall_detection` (`StallDetectionConfig` in `crates/ralph-core/src/config.rs`):

```yaml
event_loop:
  stall_detection:
    enabled: true
    max_identical_reads: 2
    max_no_progress_tool_calls: 8
    no_progress_timeout_secs: 120
    max_stalls: 2
```

| Field | Default | Description |
|-------|---------|-------------|
| `enabled` | `true` | Enables intra-iteration stall detection. |
| `max_identical_reads` | `2` | Maximum identical read-only tool calls without intervening progress (`0` disables). Trips at `max_identical_reads` consecutive identical reads (default `2`) **or** `max_identical_reads + 1` total identical reads since the last mutation/emit (default `3`), catching alternating `A → B → A → B` loops. Calibrated against 130 real `agy` NDJSON traces (2,451 tool calls, 0 false positives). |
| `max_no_progress_tool_calls` | `8` | Maximum tool calls completed since the last progress token without any new evidence or mutation (`0` disables). |
| `no_progress_timeout_secs` | `120` | Maximum wall-clock seconds since the last progress token while actively completing tool calls without progress (`0` disables). **Never interrupts a single slow in-flight build or test command mid-execution** — evaluated only when a tool completes without progress or on text output activity. |
| `max_stalls` | `2` | Consecutive stalled iterations before terminating with `TerminationReason::LoopStalled` (effective minimum `1`). Resets to `0` on any non-stalled iteration. |

### Failure Modes (`StallTrigger`)

| Trigger | Condition | Summary Format |
|---------|-----------|----------------|
| `IdenticalReadLoop` | Same normalized `(tool, path, start-end, query)` read `>= max_identical_reads` times consecutively or `>= max_identical_reads + 1` times total without mutation/emit | `identical read repeated {count}x: {signature}` |
| `NoProgressToolCalls` | Completed tool calls since last progress token reach `max_no_progress_tool_calls` | `{calls} tool calls without progress (limit {limit})` |
| `NoProgressTimeout` | Wall-clock time since last progress token reaches `no_progress_timeout_secs` while churning without progress | `{elapsed_secs}s elapsed without progress (limit {limit_secs}s)` |

### Tool Classification & Progress Signals

`ProgressWatchdog` normalizes backend tool aliases so read loops are caught identically across models:

- **Read** (`read`, `glob`, `grep`, `ls`) — e.g. `Read`, `read_file`, `view_file`, `grep_search`, `ripgrep`, `find_by_name`, `list_dir`. Canonical signature: `{norm_tool}:{path}:{start}-{end}:{query}`.
- **Mutate** — e.g. `Edit`, `Write`, `MultiEdit`, `edit_file`, `write_file`, `replace_file_content`, `apply_patch`, `str_replace`, `fs_write`. Always resets progress and clears read/command loop state.
- **Exec** — e.g. `Bash`, `run_command`, `shell`, `exec`, `execute_command`, `terminal`. Tracks command signature and hashed stdout outputs; commands containing `ralph emit` also reset progress when the events file advances or stdout contains `Event emitted:`.
- **Other** — Any other tool checks the workspace fingerprint on completion.

Any of the following counts as real progress:

- A mutating tool call or completion
- A changed workspace fingerprint (`.ralph/events.jsonl` or `.ralph/current-events` target size+mtime, `git rev-parse --verify HEAD`, `git status --porcelain=v1`, plus size+mtime of up to 64 dirty files)
- A `ralph emit` advancing the events file or returning `Event emitted:`
- A **distinct new** read signature (resets `no_progress_tool_calls` and the clock while retaining `seen_reads` so alternating `A → B → A → B` loops remain detectable until mutation/emit)
- A **novel stdout hash** for a shell command signature

For plain-text streams (`OutputFormat::Text`), `on_text_activity()` never trips on silence or tool counts: it only checks the workspace/events fingerprint when output arrives, tripping `NoProgressTimeout` if active churning output exceeds `no_progress_timeout_secs` with no workspace/events change.

## Executor Coverage

`ProgressWatchdog` runs uniformly across all execution paths:

| Executor | Source | Wiring |
|----------|--------|--------|
| `CliExecutor` | `crates/ralph-adapters/src/cli_executor.rs` | Configured via `set_stall_detection(config, workspace_root)`; wraps stream handlers with `WatchdogStreamHandler` / `WatchdogOnlyHandler`. |
| `PtyExecutor` | `crates/ralph-adapters/src/pty_executor.rs` | Configured via `set_stall_detection(Option<StallDetectionConfig>)`; tracks live stream events and returns `TerminationType::Stalled` on trip. |
| `AcpExecutor` | `crates/ralph-adapters/src/acp_executor.rs` | Configured via `set_stall_detection(Option<StallDetectionConfig>)`; feeds `AcpEvent::ToolCall` and `AcpEvent::ToolResult` directly into the watchdog. |
| Wave workers | `crates/ralph-cli/src/loop_runner.rs` & `swarm_runner.rs` | `WaveStreamWatchdogState::observe_line()` feeds PTY output lines into `ProgressWatchdog` and triggers `terminate_wave_worker_pty_group()` (`SIGTERM` → 2s `waitid(..., WNOWAIT)` → `SIGKILL` to `-pgid`) on trip. |

## 1-Strike Recovery Hint

When a single iteration stalls, Ralph gives the agent a recovery attempt before terminating the loop:

1. `process_stalled_output()` increments `iteration` (and `script_runs` for script iterations) and `consecutive_stalls`, records `last_stall_reason`, and intentionally **does not** increment `consecutive_failures`. With the default `max_stalls: 2`, a single stall always recovers once unless a hard budget limit is hit first.
2. Unread partial events from the stalled iteration are discarded.
3. `publish_hat_stalled()` queues a one-line recovery hint prepended to the next prompt:
   ```text
   [Engine stall detector] Previous iteration stopped (<reason>). Change approach — do not repeat the same read/tool call — or emit loop.cancel if blocked.
   ```
4. If a hat subscribes to `<hat>.stalled`, Ralph publishes `<hat>.stalled` with JSON `{ "hat", "reason", "discarded_events", "consecutive_stalls" }`. Otherwise it publishes `task.resume` targeted back to the stalled hat (multi-hat mode) or to Ralph (solo/default mode).
5. Any subsequent non-stalled iteration resets `consecutive_stalls` to `0`.
6. Reaching `consecutive_stalls >= max_stalls.max(1)` terminates with `TerminationReason::LoopStalled` (`loop_stalled`, exit code `1`).

## Behavioral Guardrails (`core.guardrails`)

`ProgressWatchdog` catches objective no-progress mechanics; `core.guardrails` stays the first-class layer for behavioral guidance injected into every prompt:

```yaml
core:
  guardrails:
    - "Fresh context each iteration - scratchpad is memory"
    - "Don't assume 'not implemented' - search first"
    - "Backpressure is law - tests/typecheck/lint/audit must pass"
    - "When behavior is runnable or user-facing, exercise the real app with the strongest available harness (Playwright, tmux, real CLI/API) and try at least one adversarial path before reporting done"
    - "Make reversible decisions yourself and record consequential ones in .ralph/agent/decisions.md"
    - "Commit atomically - one logical change per commit, capture the why"
```

Customize `core.guardrails` to capture project-specific conventions without disabling `stall_detection`.

## Loop Termination Reasons

All `TerminationReason` variants in `crates/ralph-core/src/event_loop/mod.rs`:

| Variant | `as_str()` | Exit Code | Trigger |
|---------|------------|-----------|---------|
| `CompletionPromise` | `completed` | `0` | Completion promise accepted (after any configured gate) |
| `Cancelled` | `cancelled` | `0` | Graceful cancel via `cancellation_promise` (e.g. `loop.cancel`) |
| `ConsecutiveFailures` | `consecutive_failures` | `1` | `consecutive_failures >= max_consecutive_failures` (default `5`) |
| `LoopThrashing` | `loop_thrashing` | `1` | Abandoned task redispatched `>= 3` times |
| `LoopStale` | `loop_stale` | `1` | Same event signature emitted `>= 3` times consecutively |
| `LoopStalled` | `loop_stalled` | `1` | `consecutive_stalls >= max_stalls.max(1)` (default `2`) |
| `ValidationFailure` | `validation_failure` | `1` | `>= 3` consecutive malformed JSONL lines in events file |
| `Stopped` | `stopped` | `1` | `.ralph/stop-requested` sentinel present |
| `WorkspaceGone` | `workspace_gone` | `1` | Workspace directory removed externally |
| `MaxIterations` | `max_iterations` | `2` | Model iterations reach `max_iterations` (default `100`; script runs excluded) |
| `MaxScriptRuns` | `max_script_runs` | `2` | Script hat runs reach `max_script_runs` (default `500`) |
| `MaxRuntime` | `max_runtime` | `2` | Elapsed time reaches `max_runtime_seconds` (default `14400` / 4h) |
| `MaxCost` | `max_cost` | `2` | Cumulative cost reaches `max_cost_usd` |
| `MaxTokens` | `max_tokens` | `2` | Cumulative effective tokens reach `event_loop.swarm.max_tokens` |
| `RestartRequested` | `restart_requested` | `3` | `.ralph/restart-requested` sentinel present |
| `Interrupted` | `interrupted` | `130` | `SIGINT` / `SIGTERM` |

## Best Practices

1. **Leave `stall_detection.enabled: true` by default.** Only tune thresholds upward if a specialized workflow intentionally re-reads the same file without mutations, or set an individual threshold to `0` to disable just that check.
2. **Subscribe to `<hat>.stalled` for custom recovery.** Otherwise Ralph falls back cleanly to `task.resume` with the `[Engine stall detector]` feedback note.
3. **Budget script hats separately.** Use `event_loop.max_script_runs` (default `500`) to bound deterministic script-hat loops, since script iterations do not consume `max_iterations`.
4. **Use `event_loop.swarm.max_tokens` for token ceilings.** Parallel waves and sequential iterations both count toward `max_tokens` (`TerminationReason::MaxTokens`).

## Related Topics

- [Agent Waves & Bounded Swarms](agent-waves.md) — Parallel worker watchdogs, process-group cleanup, and `max_tokens`
- [Event System Design](event-system.md) — `gates:`, `default_publishes`, scope enforcement, and script caps
- [Safety Mechanisms](../guide/overview.md#3-safety-mechanisms)
- [Troubleshooting](../reference/troubleshooting.md)
- [Glossary: Loop Detection](../reference/glossary.md#l)
