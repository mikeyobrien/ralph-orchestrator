# Agent Waves & Bounded Swarms

Agent Waves add intra-loop parallelism to Ralph Orchestrator (`v2.14.0`). Instead of processing work items one at a time, a hat can dispatch a **wave** of items that run as bounded parallel backend instances — and optionally overlap heterogeneous hats with `allow_parallel_hats` — all within a single orchestration loop.

## When to Use Waves

Waves are useful when a single iteration needs to fan out work across multiple independent items:

- Running specialized read-only reviewers or aspect verifiers in parallel (`contract-edge`, `security-compass`)
- Researching N questions simultaneously
- Running isolated candidate implementations in ephemeral git worktrees with `first_verified`

Without waves, a hat processes items sequentially across iterations. Waves collapse that into one bounded parallel burst.

## How It Works

```mermaid
flowchart LR
    D[Coordinator / Verify Gate] -->|"ralph wave emit"| W1["Worker 0"]
    D --> W2["Worker 1"]
    D --> W3["Worker 2"]
    W1 -->|"ralph emit"| A[Aggregator / Verdict]
    W2 --> A
    W3 --> A
```

A wave lifecycle has three phases:

1. **Dispatch** — A hat (or `ralph factory verify --fanout-aspects`) emits N events sharing a `wave_id`
2. **Execute** — The loop runner spawns bounded parallel workers inside a `JoinSet`, enforcing 3-tier caps, isolation (`read_only` or `worktree`), `ProgressWatchdog`, and `.ralph/swarm-trails.jsonl` leases
3. **Aggregate** — Results merge back into the main event stream under the configured `aggregate` mode (`wait_for_all`, `quorum`, `first_verified`, or `veto_on_fail`)

Each wave worker runs with its own events file and environment variables. Workers publish results via `ralph emit`, and the loop runner merges results (plus any orchestrator-synthesized `scope_violation`, `merge.conflict`, or `swarm.trail.summary` events) back into the main loop.

## Bounded Swarm Caps (3 Tiers)

Ralph enforces parallelism, token, and wall-clock limits across three tiers so swarms stay thermally and budget safe:

### Tier 1: Global Loop Ceiling (`event_loop.swarm`)

```yaml
event_loop:
  swarm:
    max_parallel_workers: 3   # Hard global worker ceiling (default: 2)
    max_tokens: 2000000       # Optional loop-wide effective token cap (cannot be 0)
    trail_ttl_secs: 600       # Default TTL for .ralph/swarm-trails.jsonl (default: 600)
    allow_parallel_hats: false # Opt in to overlapping distinct hats (default: false)
```

| Field | Default | Description |
|-------|---------|-------------|
| `max_parallel_workers` | `2` | Hard global ceiling across concurrent workers. When omitted, `effective_max_parallel_workers()` uses `max(2, max_hat_concurrency)` so legacy `v2.x` configs with `concurrency: 3..4` remain compatible. When set explicitly, validation rejects any hat with `concurrency > max_parallel_workers`. Must be `>= 1`. |
| `max_tokens` | `None` | Optional global cumulative effective-token ceiling. Exhausting it stops pending workers and terminates the loop with `TerminationReason::MaxTokens` (exit code `2`). Cannot be `0`. |
| `trail_ttl_secs` | `600` | Default integer evaporation TTL in seconds for `.ralph/swarm-trails.jsonl` records. |
| `allow_parallel_hats` | `false` | Opt-in heterogeneous parallel stage overlap (see [Parallel Hats and Fork-Join Barriers](#parallel-hats-and-fork-join-barriers)). |

### Tier 2: Per-Hat Caps (`hats.<id>`)

```yaml
hats:
  builder:
    name: "Builder"
    triggers: ["plan.build"]
    publishes: ["verify.ready"]
    concurrency: 2
    max_in_flight: 2        # Cap wave items dispatched in one activation
    token_budget: 700000    # Per-stage cumulative effective token ceiling
    wall_budget_secs: 900   # Per-stage aggregate wall-clock cap (seconds)
    isolation: worktree
```

| Field | Default | Description |
|-------|---------|-------------|
| `concurrency` | `1` | Maximum parallel worker instances for this hat (`>= 1`). When `1`, the hat runs sequentially. |
| `max_in_flight` | `None` | Optional cap on wave items dispatched in a single wave activation (cannot be `0`). Items beyond `max_in_flight` record synthetic failures (`Skipped by max_in_flight (<cap>)`). |
| `token_budget` | `None` | Optional per-stage effective token ceiling across workers (cannot be `0`). Wave workers check it before spawn; parallel-hat batches emit `<hat>.budget_exhausted` when exceeded. |
| `wall_budget_secs` | `None` | Optional per-stage wall-clock cap (seconds) that clamps the wave's aggregate timeout (cannot be `0`). |

### Tier 3: Adaptive Recruitment (`hats.<id>.scale`)

`scale` ramps worker count from `min` to `max` only when a response threshold fires:

```yaml
hats:
  builder:
    concurrency: 2
    isolation: worktree
    scale:
      min: 1
      max: 2
      recruit_on:
        pending_items: 2   # Optional: ramp to max when wave items >= threshold
        failures: 1        # Optional: ramp to max when recent consecutive failures >= threshold
```

Validation enforces `1 <= min <= max <= concurrency` and `scale.max <= effective_max_parallel_workers`. At runtime, `effective_worker_limit()` returns `scale.max` if either `pending_items >= threshold` or `recent_failures >= threshold`, otherwise `scale.min`, always clamped to `min(hat.concurrency, global_cap)`.

## Aggregation Policies (`hats.<id>.aggregate`)

Configure `aggregate` on a **separate** downstream `concurrency: 1` hat (validation forbids `aggregate` on any hat with `concurrency > 1`). The `mode` tag is `snake_case` and flattened alongside `timeout`:

```yaml
hats:
  synthesizer:
    triggers: ["review.done"]
    publishes: ["review.complete"]
    aggregate:
      mode: wait_for_all
      timeout: 300
```

| `mode` | Mode-Specific Fields | Behavior |
|--------|----------------------|----------|
| `wait_for_all` | *(none)* | Waits for every dispatched worker (or `timeout`) before triggering the aggregator. |
| `quorum` | `min: u32` (`>= 1`), `cancel_remaining: bool` (default `true`) | Completes as soon as `min` workers succeed or quorum becomes impossible (`succeeded + remaining < min`). |
| `first_verified` | `gate: [argv...]` (non-empty, no NUL bytes), `cancel_remaining: bool` (default `true`) | Spawns `gate` directly (zero shell interpolation) inside each successful worker's cwd/worktree and accepts the first exit-`0` winner. Automatically appends `--exit-code` to `ralph factory verify` invocations that omit it. Records a `verified` trail entry, merges only the winner's worktree, and cancels siblings if `cancel_remaining: true`. |
| `veto_on_fail` | `cancel_remaining: bool` (default `true`) | Cross-inhibition stop-signal: the first worker failure or veto event (`verify.rejected`, or topics ending in `.rejected`, `.veto`, `.failed`, or `.scope_violation`) cancels remaining siblings (when `cancel_remaining: true`) and delivers the veto finding immediately. |

Example `first_verified` and `veto_on_fail` blocks:

```yaml
aggregate:
  mode: first_verified
  gate: ["ralph", "factory", "verify"]
  cancel_remaining: true
  timeout: 300
```

```yaml
aggregate:
  mode: veto_on_fail
  cancel_remaining: true
  timeout: 300
```

**Timeout resolution (two orthogonal deadlines):**
- **Per-worker deadline:** `hat.timeout` → override → default → `300s` (does not use `aggregate.timeout`).
- **Wave aggregate wait:** uses the downstream subscriber's `aggregate.timeout` when defined; otherwise `per_worker_timeout * ceil(dispatch_count / effective_concurrency) + 30s`. Clamped by `hat.wall_budget_secs` when set.

## Isolation Modes (`hats.<id>.isolation`)

| Mode | Description |
|------|-------------|
| `auto` *(default)* | Resolves to `read_only` when `disallowed_tools` forbids both `Edit` and `Write`. Otherwise keeps shared-directory behavior and emits a config validation warning on hats with `concurrency > 1`. |
| `read_only` | Shared workspace protected by a **fail-closed content-hashed guard**. Rejected at validation on `concurrency > 1` hats unless both `Edit` and `Write` are in `disallowed_tools`. |
| `worktree` | Creates an ephemeral git worktree per worker at `.worktrees/wave-<wave_id>-<index>` on branch `ralph/wave-<wave_id>-<index>`. |

### How `read_only` Fails Closed

Before and after the wave, `snapshot_read_only_state()` runs `git status --porcelain -uall -z` and computes `(size, sha256)` for every modified, staged, or untracked path outside `.ralph/` and `.worktrees/` (symlink targets hash `symlink\0<target>`; nested directories hash `dir\0<rel_path>`).

- If the workspace is not a git repo, `git status` fails, or any dirty/untracked file cannot be read or hashed, the guard **fails closed** and emits `<hat>.scope_violation`.
- Any added, removed/reverted, status-changed, or content-mutated file emits `<hat>.scope_violation` with the changed paths and records worker failure (triggering immediate cancellation under `veto_on_fail`).
- When a `read_only` hat runs concurrently alongside a sibling writer in a parallel-hat batch, `filter_sibling_invariant_mutations()` excludes `.ralph-invariants/`; pure `read_only` waves keep strict enforcement.

### How `worktree` Merges and Cleans Up

1. Tracks `pre_existing_untracked` files copied during worktree creation so unchanged pre-existing untracked files are not committed onto the worker branch.
2. On completion, commits dirty paths (excluding `.ralph/` and `.worktrees/`) and merges into the main checkout with `git merge --no-ff --no-edit`.
3. Under `first_verified`, only the winning worker's worktree is merged.
4. On conflict, Ralph runs `git merge --abort` (never silently overwriting) and emits `merge.conflict`.
5. Ephemeral worktrees and temporary branches are cleaned up best-effort after the wave completes.

## Process-Group Cleanup & Watchdog

Every wave worker and `first_verified` gate subprocess runs in its own Unix process group:

- On per-worker timeout, aggregate timeout, early-exit cancellation (`quorum`, `first_verified`, `veto_on_fail`), or a `ProgressWatchdog` stall trip, `terminate_pid_group()` sends `SIGTERM` to `-pgid`, polls `waitid(Id::Pid(pid), WEXITED | WNOHANG | WNOWAIT)` for up to **2 seconds** (preventing PID/PGID reuse), and sends unconditional `SIGKILL` to `-pgid` unless the leader has already disappeared.
- After an early break or aggregate timeout, Ralph allows a **4-second** drain window for `JoinSet` tasks; any stragglers are aborted via `join_set.abort_all()` followed by a synchronous `SIGKILL` sweep (`force_kill_pid_group()`).
- Wave workers feed stdout lines into `ProgressWatchdog` (see [Loop Detection](loop-detection.md)) to terminate stuck read/exec loops without waiting for the full worker timeout.

## Stigmergic Blackboard (`.ralph/swarm-trails.jsonl`)

Bounded swarms coordinate through an append-only, `flock()`-protected JSONL file at `.ralph/swarm-trails.jsonl` (`SwarmTrailStore`). There are no continuous pheromone weights — only typed records, integer TTL evaporation, synchronous lease releases, and SHA-256 duplicate suppression.

Each JSONL line matches `TrailRecord`:

| Field | Type | Description |
|-------|------|-------------|
| `ts` | RFC 3339 UTC | Creation timestamp. |
| `wave` | string | Wave or parallel-batch identifier. |
| `worker` | integer (`u32`) | Worker index within the wave or batch. |
| `kind` | enum | `lease`, `release`, `finding`, `dead_end`, `claim`, `veto`, or `verified`. |
| `scope` | string | Canonical path, module seam, topic, or worktree label. |
| `ttl_secs` | integer (`u64`) | Evaporation TTL in seconds (`now > ts + ttl_secs` is expired). |
| `fingerprint` | 16-char hex | First **8 bytes** (16 lowercase hex chars) of SHA-256 over `kind \0 normalize(scope) \0 normalize(summary)`. |
| `summary` | string *(optional)* | Concise note omitted when absent. |

`normalize` trims whitespace, converts ASCII characters to lowercase, and collapses internal whitespace runs to single spaces. Active `finding`, `dead_end`, `claim`, `veto`, and `verified` records sharing a fingerprint collapse into one deduplicated entry with sorted `seen_by` worker indices.

Worker completion, stall termination, cancellation, and timeout all call `release_worker_leases()` synchronously to append `release` records. After a wave finishes, the loop runner can publish a compacted `swarm.trail.summary` event containing the deduplicated markdown summary.

## Live Message Board (`ralph swarm`)

Workers and callers can share discoveries mid-run with zero LLM overhead via `ralph swarm post` and `ralph swarm read` (backed by `.ralph/swarm-trails.jsonl`):

```bash
# Post a note (--wave defaults to $RALPH_WAVE_ID or "global"; --worker to $RALPH_WAVE_INDEX or 0)
ralph swarm post \
  --kind dead-end \
  --scope src/store.mjs:40 \
  --summary "Empty db repro returns ok" \
  --ttl 600

# Read deduplicated, unexpired entries (prints "(empty board)" if none)
ralph swarm read --wave "$RALPH_WAVE_ID" --limit 20
```

- `post` flags: `--kind <finding|dead-end|claim|veto>` (stored and displayed as `dead_end` in `.ralph/swarm-trails.jsonl` and `ralph swarm read`), `--scope <str>`, `--summary <str>`, `--ttl <u64, default 600>`, optional `--wave <str>`, optional `--worker <u32>`. Rejects empty `--scope`/`--summary` or `--ttl 0`. Prints `posted [<kind>] <scope> (<fingerprint>) wave=<wave> worker=<worker> ttl=<ttl>s`.
- `read` flags: optional `--wave <str>`, `--limit <usize, default 20>`. Prints the latest `limit` deduplicated lines formatted as `[<kind>] <scope> (<fingerprint>) seen_by=<count>[<w0,w1,...>] <summary>`.

## Parallel Hats and Fork-Join Barriers

Enable overlapping **distinct** hats on the same trigger with `event_loop.swarm.allow_parallel_hats: true`, and synchronize downstream stages with `requires_seen`:

```yaml
event_loop:
  swarm:
    max_parallel_workers: 3
    allow_parallel_hats: true

hats:
  build_planner:
    triggers: ["spec.ready"]
    publishes: ["plan.build"]
    isolation: read_only
    disallowed_tools: [Edit, Write]

  invariant_author:
    triggers: ["spec.ready"]
    publishes: ["invariants.ready"]
    isolation: worktree

  builder:
    triggers: ["plan.build"]
    requires_seen: ["invariants.ready"]   # Parks pending events until seen
    publishes: ["verify.ready"]
```

- **Write-isolation invariant:** At both validation time (`UnsafeParallelHatOverlap`) and dispatch time (`take_parallel_hat_batch()`), at most **one** shared-directory writer (neither `read_only` nor `worktree` effective isolation) may run in a parallel-hat batch. Script hats are excluded from parallel-hat batches.
- **Fork-join barrier (`requires_seen`):** Pending events for a hat stay parked in the bus until every topic in `requires_seen` appears in `state.seen_topics`.

## Zero-Token Verifier Fan-Out (`ralph factory verdict`)

Software Factory swarm presets pair parallel aspect verification with a deterministic zero-token script-hat aggregator:

```bash
# On green checks, emits 2 wave events on `checks.green`:
#   index 0: contract-edge, index 1: security-compass (wave_id: w-verify-<ms>-<pid>)
ralph factory verify --fanout-aspects

# Side-effect-free check mode (skips event emission; exits non-zero unless checks.green)
ralph factory verify --exit-code

# Deterministic aggregator (no CLI flags)
ralph factory verdict
```

`ralph factory verdict` reads consumed trigger events from `RALPH_TRIGGER_EVENTS_FILE` (untruncated JSONL), falling back to `RALPH_TRIGGER_TOPIC`, `RALPH_TRIGGER_PAYLOAD`, `RALPH_TRIGGER_WAVE_ID`, `RALPH_TRIGGER_WAVE_INDEX`, and `RALPH_TRIGGER_WAVE_TOTAL`.

Strict fail-closed evaluation precedence:

1. **No trigger events** → emits `verify.rejected`.
2. **Any rejection** (`aspect.rejected`, `wave.worker.failed`, topics ending in `.rejected`, `.veto`, `.failed`, `.timeout`, or `.scope_violation`, payloads starting with `## Worker ` containing `(FAILED)`, or `read_only wave worker ... mutated files`) → emits `verify.rejected` (deduplicated, truncated to 16 KiB).
3. **Strict wave-member join:** every trigger must have topic `aspect.passed` or `aspect.slice_passed`, include `(wave_id, wave_index, wave_total)`, share the exact same `wave_id` and `wave_total > 0`, and supply **exactly one** result for each `wave_index` in `0..wave_total`. Missing, duplicate, stale/mixed `wave_id`, inconsistent `wave_total`, out-of-range `wave_index`, or unexpected topics fail closed with `verify.rejected`.
4. **Any `aspect.slice_passed`** → emits `slice.passed`.
5. **Otherwise** → emits `review.passed`, then `LOOP_COMPLETE` in exact order.

`ralph factory verdict` prints a JSON summary (`{"status": "PASSED"|"SLICE_PASSED"|"REJECTED", "triggers": N, "emitted": [...]}`) and **exits `0`** even on `REJECTED` (non-zero only on I/O or event-emission errors). For gating inside `first_verified` or shell checks, use `ralph factory verify --exit-code`.

## Wave Dispatch

Hats dispatch waves manually using `ralph wave emit`:

```bash
ralph wave emit <topic> --payloads "item1" "item2" "item3"
```

Each payload becomes a separate event tagged with a shared `wave_id`. When a hat's `publishes` target a wave-capable hat (`concurrency > 1`), Ralph automatically injects a **Wave Dispatch** section into its prompt showing the available topics, target hat, and usage syntax.

## Worker Isolation Environment

Each wave worker runs with:

| Environment Variable | Purpose |
|---------------------|---------|
| `RALPH_WAVE_WORKER=1` | Marks this process as a wave worker |
| `RALPH_WAVE_ID` | Shared wave correlation ID |
| `RALPH_WAVE_INDEX` | 0-based index of this worker |
| `RALPH_EVENTS_FILE` | Per-worker events file path |

Workers publish results via standard `ralph emit`. Nested waves are prevented at two levels: `ralph wave emit` refuses to run when `RALPH_WAVE_WORKER` is set, and worker prompts prohibit sub-wave dispatch.

## Three-Hat Pattern

```yaml
event_loop:
  starting_event: "review.start"
  completion_promise: "LOOP_COMPLETE"

hats:
  coordinator:
    name: "📋 Coordinator"
    triggers: ["review.start"]
    publishes: ["review.perspective"]
    instructions: |
      Dispatch specialized reviewers as a wave.

  reviewer:
    name: "🔍 Reviewer"
    triggers: ["review.perspective"]
    publishes: ["review.done"]
    concurrency: 3
    isolation: read_only
    disallowed_tools: [Edit, Write]
    instructions: |
      Review strictly from your assigned perspective.

  synthesizer:
    name: "📊 Synthesizer"
    triggers: ["review.done"]
    publishes: ["review.complete"]
    aggregate:
      mode: veto_on_fail
      cancel_remaining: true
      timeout: 300
    instructions: |
      Merge findings or surface any veto immediately.
```

## Built-in Wave & Swarm Presets

| Preset | File | Pattern |
|--------|------|---------|
| `wave-review` | `presets/wave-review.yml` | Parallel specialized code review (Rust, Frontend, Docs) |
| `software-factory-swarm` | `presets/software-factory-swarm.yml` | Worktree-isolated adaptive builder (`scale: 1..2`), parallel `read_only` aspect verifiers (`veto_on_fail`), Live Board, and zero-token `ralph factory verdict` |
| `software-factory-invariants-swarm` | `presets/software-factory-invariants-swarm.yml` | Swarm software factory with SHA-256-locked black-box invariant gates and `allow_parallel_hats` |

```bash
ralph run -c ralph.yml -H presets/wave-review.yml -p "Review the authentication module"
ralph run -c ralph.yml -H builtin:software-factory-swarm
```

## Diagnostics & TUI Drill-Down

Wave IDs follow `w-<hex-nanos>-<pid>-<seq>` (or `w-verify-<millis>-<pid>` for `ralph factory verify --fanout-aspects`). Live wave activity streams to the TUI via:

- `WaveStarted` — target hat, worker count, and timeout banner
- `WaveWorkerDone` — per-worker success/failure, duration, and payload preview
- `WaveCompleted` — aggregate success/failure count and duration
- `WaveWorkerTextDelta` — live per-worker output buffer

Press `w` on an iteration with wave data to enter drill-down view (`h`/`l` cycle workers, `Esc` exits). Standard orchestration diagnostics (`RALPH_DIAGNOSTICS=1`) write to `.ralph/diagnostics/*/orchestration.jsonl`, while swarm trail records persist to `.ralph/swarm-trails.jsonl`.

## Waves vs. Parallel Loops

- **Waves** are intra-loop fan-out/fan-in with optional `read_only` content-hash guarding or ephemeral per-worker `worktree` isolation and automatic merge-back.
- **Parallel loops** run completely separate Ralph loops in persistent git worktrees with independent loop state and merge-queue coordination.

## Current Limitations

- **One wave per iteration** — If multiple waves appear in one event read, only the lexicographically first `wave_id` runs
- **No nested waves** — Workers cannot dispatch sub-waves
- **Git required for strong isolation** — `read_only` fails closed outside a git repository, and `worktree` requires git
- **Global backend fallback** — Workers inherit the global backend when a hat sets no backend override
- **Limited non-TUI observability** — Per-worker live output drill-down is TUI-only today; web dashboard and `ralph loops` views do not mirror it

## See Also

- [Software Factory Guide](../guide/software-factory.md) — End-to-end sequential and swarm factory workflows
- [Event System Design](event-system.md) — `gates:`, `default_publishes` gating, scope enforcement, and script caps
- [Loop Detection](loop-detection.md) — `ProgressWatchdog` intra-iteration stall detection and termination limits
- [Hats & Events](../concepts/hats-and-events.md) — Core orchestration concepts
- [Parallel Loops](parallel-loops.md) — Inter-loop parallelism via worktrees
- [Diagnostics](diagnostics.md) — Debugging orchestration issues
- [Presets](../guide/presets.md) — Available hat collections
