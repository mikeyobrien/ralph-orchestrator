# Event System Design

Ralph Orchestrator (`v2.14.0`) routes all hat communication, backpressure, completion promises, and wave dispatch through one event-processing pipeline in `crates/ralph-core/src/event_loop/mod.rs` (`process_parse_result()`).

## Processing Pipeline

Every iteration drains JSONL events and runs them through a single deterministic order:

1. **Malformed-line backpressure** — Invalid JSONL lines emit `event.malformed` and increment `consecutive_malformed_events` (3 consecutive malformed lines terminate with `TerminationReason::ValidationFailure`).
2. **Drop synthetic observer rows** — `iteration.summary` is stripped before scope enforcement so Ralph's own telemetry is never flagged as an out-of-scope agent event.
3. **Hat scope enforcement** — When enabled (or always for script iterations), unauthorized topics are dropped and replaced with `<hat_id>.scope_violation`.
4. **Event gates (`gates:` / `gate_event()`)** — Configured project gates and any attached run-local `ReviewGate` run **before** topic-specific handling, so a gated `completion_promise` or `cancellation_promise` that fails is never acted on.
5. **Topic handling & bus publishing** — Passing events (or gate-rewritten blocked events) are recorded and published to subscribers.

Partitioned **wave dispatch events** are also passed through `gate_event()` before spawning workers: a wave event whose gate fails is rewritten to its blocked topic and never launches workers.

## Event Gates (`gates:` & `gate_event()`)

Event gates (`crates/ralph-core/src/gates.rs` and `crates/ralph-core/src/event_loop/gating.rs`) require deterministic evidence before an event is routed.

```yaml
gates:
  - event: merge.done
    blocked: merge.blocked        # Optional; defaults to <prefix>.blocked (or <event>.blocked)
    requires:
      - field: tests
        status: passed
      - field: coverage
        min: 80
      - field: commit
        verify:
          commit:
            reachable_from: HEAD
            new: true
      - command: ["cargo", "test", "--workspace"]
        timeout: 300              # Optional; default 300s
```

### Requirement Types

Requirements evaluate **in order** and stop at the first unmet requirement (`Shortfall`), so an expensive command never runs after a cheap field check fails:

| Requirement | Fields | Semantics |
|-------------|--------|-----------|
| **Field** (`FieldRequirement`) | `field`, optional `status`, `min`, `max`, `verify` | Parses either JSON object payloads (`{"k": "v"}` or `{"k": {"value": "v", "status": "passed"}}`) or token strings (`k=v`, optional trailing status word `passed`/`failed`/`failing`/`passing`). Vacuous values (`""`, `false`, `null`, arrays, objects without `value`) count as missing. Numbers strip one trailing `%`. `verify: commit` is shorthand for `verify: { commit: { reachable_from: "HEAD", new: true } }`. |
| **Command** (`CommandRequirement`) | `command` (`Vec<String>` argv), optional `timeout` (default `300s`) | Runs via `HookGateCommandRunner` in its own process group (`own_process_group: true`). Exit `0` passes; non-zero, signal, or timeout fails. |

For `new: true` commit checks, Ralph records `HEAD` at iteration start (`StartHead::Commit`, `Unborn`, or `Unknown`) only when at least one gate sets `new: true`. If `HEAD` cannot be recorded (or git fails), the check **fails closed** (`ShortfallReason::GitFailed`).

### Blocked Event Format & Caps

When a gate fails, `project_gate()` rewrites the event to `gate.blocked_topic()` (explicit `blocked`, else `<prefix>.blocked` splitting on the last `.`, else `<event>.blocked`) with a stable headline on line 1 so thrashing detection groups repeated failures:

```text
Gate on `<topic>` failed: <requirement>: <reason>
<detail>

Original payload:
<payload>
```

Gate runtime caps in `crates/ralph-core/src/gates.rs` and `gating.rs`:

| Constant | Value | Purpose |
|----------|-------|---------|
| `DEFAULT_GATE_COMMAND_TIMEOUT_SECS` | `300` s | Default timeout for `command` requirements |
| `GATE_COMMAND_MAX_OUTPUT_BYTES` | `1 MiB` (`1024 * 1024`) | Max command output captured before stopping |
| `GATE_EVENT_PAYLOAD_ENV_MAX_BYTES` | `64 KiB` (`64 * 1024`) | Cap on `RALPH_EVENT_PAYLOAD` env var (NUL-sanitized; Linux rejects single env strings over 128 KiB `MAX_ARG_STRLEN`) |
| `GATE_EVENT_TOPIC_ENV_MAX_BYTES` | `1 KiB` (`1024`) | Cap on `RALPH_EVENT_TOPIC` env var |
| `GATE_STDERR_TAIL_BYTES` | `4 KiB` (`4 * 1024`) | Max failing-command stderr tail attached to a shortfall |
| `SHORTFALL_TEXT_MAX_CHARS` | `8 KiB` chars (`8 * 1024`) | Cap on shortfall detail embedded in the blocked event payload |

Gate commands receive `topic` on stdin as JSON (`{"topic": "..."}`) rather than duplicating the payload on stdin, avoiding pipe deadlocks on large payloads.

### Every Path Through `gate_event()`

`gate_event()` runs `project_gate()` first, then any run-local `ReviewGate::observe(hat, topic, payload)`:

1. **Regular emitted events** — Inside `process_parse_result()`, before `completion_promise` or `cancellation_promise` handling.
2. **Wave dispatch events** — Partitioned out before spawning workers; blocked dispatches emit their blocked topic instead of starting workers.
3. **`default_publishes` fallback** — `check_default_publishes()` passes `(default_topic, "")` through `gate_event()`. If a gate rejects the empty default event, Ralph publishes the blocked event instead. Additionally, if `default_publishes` equals `completion_promise`, Ralph refuses to complete silently and injects `task.resume` targeted back at the hat.
4. **Events arriving during `human.interact` wait** — Gated on the same path before bus publishing.
5. **Text-detected completion promises** — `completion_text_passes_gate()` tracks per-iteration `CompletionGate` state (`NotGated` / `Passed` / `Blocked`). If the completion promise was already emitted and gated this iteration, its outcome is reused (no double-gating, and a blocked emitted completion cannot be bypassed via text output). Otherwise it gates `(promise, "")`.

## Hat Scope Enforcement & Wave-Member Events

`event_loop.enforce_hat_scope` defaults to `false` (permissive), except on **script hat iterations**, which always enforce scope (`self.config.event_loop.enforce_hat_scope || self.state.script_iteration`) because a script has no prose fallback for a wrong topic.

When scope enforcement is active:
- Out-of-scope events are dropped and replaced with `<violation_hat>.scope_violation` (where `violation_hat` is the first active hat ID, or `unknown`).
- When processing **merged wave or parallel-hat results** (`active_hat_override: Some(...)` via `process_wave_results_from_jsonl()` or `process_parallel_hat_results_from_jsonl()`):
  - Scope is evaluated against `self.config.event_loop.enforce_hat_scope` (it does **not** inherit `script_iteration` from a launching script dispatcher hat).
  - Events are checked against the **worker hat(s)**, never the dispatcher hat.
  - Orchestrator-synthesized diagnostic events pass through directly so they are never swallowed:
    - `wave.worker.failed`
    - `merge.conflict`
    - `swarm.trail.summary`
    - `<hat_id>.scope_violation`
    - `<hat_id>.timeout`
    - `<hat_id>.failed`

For strict wave-member completeness checking on parallel verifier results (requiring exact `wave_id`, `wave_total > 0`, and exactly one event per `wave_index` in `0..wave_total`), see [`ralph factory verdict`](agent-waves.md#zero-token-verifier-fan-out-ralph-factory-verdict).

## Script Hat Output & Payload Caps (`64 KiB`)

Script hats (`hats.<id>.run`) run through `HookExecutor` (`crates/ralph-cli/src/script_hat.rs`) with caps decoupled from lifecycle hooks (`hooks.defaults.max_output_bytes` is `8 KiB` / `8192`):

| Constant | Value | Purpose |
|----------|-------|---------|
| `DEFAULT_SCRIPT_HAT_MAX_OUTPUT_BYTES` | `64 KiB` (`65_536`) | Independent per-stream stdout/stderr capture cap for script hats, even when `hooks.enabled` is `false`. Truncated stderr appends `\n[stderr truncated at max_output_bytes]`. |
| `TRIGGER_PAYLOAD_ENV_MAX_BYTES` | `64 KiB` (`64 * 1024`) | Cap for `RALPH_TRIGGER_PAYLOAD` (NUL-sanitized). Full untruncated consumed triggers — including `source`, `wave_id`, `wave_index`, and `wave_total` — are written as JSONL to `RALPH_TRIGGER_EVENTS_FILE`. |
| `SHORT_ENV_MAX_BYTES` | `1 KiB` (`1024`) | Cap for `RALPH_HAT`, `RALPH_LOOP_ID`, and `RALPH_TRIGGER_TOPIC`. |

The built-in `software-factory*.yml` presets also set `hooks.defaults.max_output_bytes: 65536` for consistency across hooks and script hats.

## Emitting Events

```bash
ralph emit plan.complete "Architecture plan written"
ralph emit test.pass '{"tests": {"value": "42", "status": "passed"}, "coverage": "88%"}'
```

## See Also

- [Agent Waves & Bounded Swarms](agent-waves.md) — Wave dispatch, isolation, `ralph swarm`, and `ralph factory verdict`
- [Loop Detection](loop-detection.md) — `ProgressWatchdog` and all `TerminationReason` limits
- [Software Factory Guide](../guide/software-factory.md) — Sequential and swarm factory pipelines
- [Hats & Events](../concepts/hats-and-events.md) — Core concepts
- [Backpressure](../concepts/backpressure.md) — Backpressure mechanisms
- [Creating Custom Hats](custom-hats.md) — Custom hat development
