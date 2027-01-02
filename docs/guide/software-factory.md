# Software Factory

Software Factory is the closed-loop delivery workflow in Ralph Orchestrator `v2.14.0`. A concise `factory:` block in `ralph.yml` expands into deterministic Rust gates (`ralph factory`) and read-only verification hats, keeping the workspace verifiable before completion.

!!! note "Version naming"
    Ralph Orchestrator remains on major version 2 (**`v2.14.0`**). Generated files and builtin preset headers include the internal workflow label `Software Factory v3.0`.

## 3-Step First Loop

1. **Scaffold `COMPASS.md` and `ralph.yml`:**

    ```bash
    ralph factory init
    ```

    This writes both files to the current directory (there is no `--dir` flag). Optional flags: `--with-invariants`, `--parallel-verify`, and `--force` to overwrite existing files.

2. **Write `PROMPT.md` and pick your backend:**

    ```bash
    cat > PROMPT.md << 'EOF'
    Add input validation to POST /users and cover invalid payloads with tests.
    EOF
    ```

    `ralph.yml` defaults to `cli.backend: "claude"`. Edit `cli:` in `ralph.yml` if you use another backend (or pass `-b <backend>` to `ralph run`). Adjust the generated `COMPASS.md` if you want architectural rules, protected seams, or LOC/YAGNI limits enforced during verification; `COMPASS.md` is optional at runtime.

3. **Preflight and run:**

    ```bash
    ralph preflight -c ralph.yml
    ralph run -P PROMPT.md
    ```

    `ralph run` reads `ralph.yml` by default (pass `-c ralph.yml` to be explicit, `--no-tui` for headless logs, or `--dry-run` to preview without executing). Use `ralph preflight -c ralph.yml --strict` to treat warnings as failures, or `--format json` for machine-readable output.

!!! tip "Zero-scaffold alternative"
    You can run the builtin hat collection directly without creating `ralph.yml`:

    ```bash
    ralph run -H builtin:software-factory -P PROMPT.md
    ```

    With `-H builtin:...`, Ralph overlays `hats`, `gates`, `fragments`, `events`, and only four `event_loop` keys (`completion_promise`, `starting_event`, `cancellation_promise`, `swarm`). Settings like `cli:`, `core.guardrails`, `core.scratchpad`, `event_loop.required_events`, `event_loop.enforce_hat_scope`, and iteration/runtime limits fall back to core defaults unless set in `ralph.yml`. Use `ralph factory init` whenever you want the full Software Factory defaults.

## Generated `ralph.yml`

Running `ralph factory init` produces this exact file:

```yaml
# Software Factory v3.0 configuration
# Inspect: ralph hats list -c ralph.yml && ralph hats validate -i -c ralph.yml

factory:
  invariants: false
  parallel_verify: false
  planning: inline
  max_workers: 2

cli:
  backend: "claude"
  prompt_mode: "arg"

core:
  guardrails:
    - "Fix root causes; never weaken tests, add skips/suppressions, hardcode secrets, or leave stray files."
```

### `factory:` Keys

Unknown keys under `factory:` are rejected at parse time.

| Key | Type / Values | Default | Effect |
|-----|---------------|---------|--------|
| `invariants` | `bool` | `false` | Adds pre-build black-box invariant authoring, `red-gate`, and `dispute-gate` hats, and passes `--invariants` to `probe`, `verify`, and `gate`. |
| `parallel_verify` | `bool` | `false` | Switches `verifier` to 2× parallel read-only aspect verifiers (`contract-edge`, `security-compass`) with the live swarm board (`ralph swarm post/read`) and adds the zero-token `verdict` aggregator (`veto_on_fail`). |
| `planning` | `inline` \| `separate` | `inline` | `inline` omits `build_planner` and has `builder` write a 3-bullet plan before editing. `separate` inserts a read-only `build_planner` hat before build/invariant authoring. |
| `max_workers` | integer ≥ `1` (optional) | unset (`2` when `parallel_verify: true`) | Sets `event_loop.swarm.max_parallel_workers`. Setting `0` fails config validation. |

`ralph factory init` also writes a 22-line `COMPASS.md` template covering Goals, 1-Year North Star, Architectural Principles, Protected Seams, and Anti-YAGNI Boundary.

## Tiers at a Glance

| Tier | `ralph factory init` Flags | `factory:` Flags | Preset Label | Hats (inline / separate) | When to Use |
|------|----------------------------|------------------|--------------|--------------------------|-------------|
| **Default** | *(none)* | `invariants: false`, `parallel_verify: false` | `software-factory` | 5 / 6 | Day-to-day feature work and fixes: `probe` → `[upgrader]` → `builder` → `verify_gate` → `verifier`. |
| **Locked invariants** | `--with-invariants` | `invariants: true`, `parallel_verify: false` | `software-factory-invariants` | 8 / 9 | High-risk contracts needing pre-build black-box verification locked before code changes. |
| **Parallel verify** | `--parallel-verify` | `invariants: false`, `parallel_verify: true` | `software-factory-swarm` | 6 / 7 | Faster split verification (`contract-edge` + `security-compass`) without invariant authoring. |
| **High-assurance swarm** | `--with-invariants --parallel-verify` | `invariants: true`, `parallel_verify: true` | `software-factory-invariants-swarm` | 9 / 10 | Locked black-box invariants plus 2× parallel aspect verifiers, live swarm board, and `veto_on_fail` verdict. |

!!! note "Sugar vs. standalone `software-factory-swarm` preset"
    `factory:` sugar with `invariants: false, parallel_verify: true, planning: inline` expands to 6 hats (sequential `builder`, 2× parallel read-only `verifier` using `ralph swarm post/read`, plus `verdict`). The standalone `builtin:software-factory-swarm` YAML preset instead includes `build_planner`, a worktree-isolated adaptive `builder` (`isolation: worktree`, `concurrency: 2`, `scale: 1..2`), and `event_loop.swarm.max_parallel_workers: 3` without Live Board instructions.

### How Locked Invariants Work (`invariants: true`)

- **Helpers:** `ralph factory invariants helpers` (run automatically during `probe --invariants` and `red-gate` for Node repos or when present) materializes read-only (`0444`) `.ralph-invariants/_helpers.mjs` with `withTempDir`, `runCli`, `withHttpServer`, `withSqliteDb`, and `countNonTestLoc`, integrity-checked against its compiled-in SHA-256 digest.
- **Red gate:** `invariant_author` writes `.ralph-invariants/verify_invariants.mjs` (hard ceiling `250` lines; zero mocks/stubs/fakes; superset export checks only). `ralph factory invariants red-gate` verifies it fails on the pre-build tree (red-before-green), records `.ralph/invariant-red-proof.json`, and writes SHA-256 locks to `.ralph/invariants.sha256`.
- **1-shot dispute gate:** If a current-wave assertion is mathematically self-contradictory against `PROMPT.md`, `builder` may emit `invariants.dispute` once. `ralph factory invariants dispute-gate` enforces `.ralph/invariant-dispute-count` (max `1` per wave) and lock integrity; a second dispute or tamper failure emits `loop.cancel`.
- **Safe lock promotion:** Passing `ralph factory verify --invariants` writes `.ralph/invariant-promotion.json` with `status: "PENDING_LOOP_COMPLETE"` and `promotable: false`. Only `ralph factory gate --invariants` promotes it to `status: "PROMOTABLE"` after confirming `checks_green: true` and a matching SHA-256 digest.

### How Parallel Verification Works (`parallel_verify: true`)

- `ralph factory verify --fanout-aspects` emits two aspect wave events (`contract-edge` and `security-compass`) on `checks.green`.
- Each read-only `verifier` runs `ralph swarm read` to inspect sibling notes and posts concise discoveries, dead ends, claims, or vetoes with `ralph swarm post --kind <finding|dead-end|claim|veto> --scope <path> --summary "<note>"` (stored and displayed as `dead_end` in `.ralph/swarm-trails.jsonl`, default TTL `600`s).
- `verdict` runs `ralph factory verdict` with `aggregate.mode: veto_on_fail` and `cancel_remaining: true` — a zero-token strict wave join that emits `verify.rejected` on any defect, missing/duplicate result, or stale wave ID; `slice.passed` if milestones remain; or `review.passed` followed by `LOOP_COMPLETE`.

## Inspecting the Expanded Workflow

```bash
# List compiled hats (table or --format json)
ralph hats list -c ralph.yml

# Validate topology and cross-check hat instructions against triggers/publishes
ralph hats validate -i -c ralph.yml

# Render the topology graph locally (deterministic)
ralph hats graph -c ralph.yml
ralph hats graph -c ralph.yml --format mermaid
```

`ralph hats graph` renders locally for `--format unicode` (default), `ascii`, `compact`, and `mermaid`. Passing `--format ai` calls a model (use `-b <backend>` to select one).

## Safe Overrides & Guardrails

`factory:` expansion merges cleanly with any explicit keys you add to `ralph.yml`:

- **`cli:`** — kept as written (`backend`, `prompt_mode`, `args`).
- **`event_loop.*`** — deep-merged; explicit user keys win (such as `prompt_file`, `max_iterations`, `max_runtime_seconds`, or `swarm.*`).
- **`core.guardrails`** — your entries stay verbatim in order; any missing canonical Software Factory guardrails are appended without duplicating matches.
- **`gates:`** — explicit user gates are kept; the default `LOOP_COMPLETE` gate is added only if you did not already define a gate for `LOOP_COMPLETE`.
- **`hats:`** — any hat key you define explicitly replaces the generated hat for that key.

## Related Guides

- [Configuration](configuration.md) — full `ralph.yml` schema and override rules
- [Presets](presets.md) — built-in hat collections and custom presets
- [CLI Reference](cli-reference.md) — complete `ralph` command flags
- [Agent Waves](../advanced/agent-waves.md) — parallel wave execution, `veto_on_fail`, and swarm trails
