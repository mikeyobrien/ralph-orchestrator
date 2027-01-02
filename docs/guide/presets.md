# Hat Collections

Built-in hat collections are now intentionally small. Ralph ships a core working set of defaults and documents broader workflow ideas as examples instead of treating every pattern as a supported builtin.

## Quick Start

```bash
ralph init --backend claude
ralph init --list-presets

ralph run -c ralph.yml -H builtin:code-assist -p "Add user authentication"

# Software Factory shortcut (scaffolds COMPASS.md + concise factory: ralph.yml)
ralph factory init
ralph factory init --with-invariants --parallel-verify
```

See [Software Factory](software-factory.md) for the closed-loop, locked-invariant, and swarm presets, plus `factory:` YAML sugar.

## Supported Builtins

Entries match `presets/index.json`:

| Collection | Category | Canonical source | Hats | Start event | Completion | Description |
|---|---|---|---|---|---|---|
| `autoresearch` | optimization | `presets/autoresearch.yml` | `strategist`, `implementer`, `benchmarker`, `judge`, `evaluator` | `experiment.start` | `LOOP_COMPLETE` | Autonomous experiment loop: try ideas, measure, keep what works, discard what doesn't |
| `code-assist` | development | `presets/code-assist.yml` | `builder`, `reviewer` | `build.start` | `LOOP_COMPLETE` | Lean two-hat implementation workflow with independent read-only review (`scratchpad.enabled: false`, fail-closed `reviewer.default_publishes: review.rejected`, `required_events: ["review.passed"]`, `builder.timeout: 240`, `reviewer.timeout: 120`) |
| `code-assist-astra` | development | `presets/code-assist-astra.yml` | `owner`, `qa`, `finalizer` | `build.start` | `LOOP_COMPLETE` | Astra High builds and Neon High signs off, with Astra Medium finalization for full reviews |
| `debug` | workflow | `presets/debug.yml` | `investigator`, `tester`, `fixer`, `verifier` | `debug.start` | `DEBUG_COMPLETE` | Bug investigation, root-cause analysis, and adversarial fix verification |
| `pdd-to-code-assist` | development | `presets/pdd-to-code-assist.yml` | `inquisitor`, `architect`, `design_critic`, `explorer`, `planner`, `task_writer`, `builder`, `critic`, `validator`, `committer` | `design.start` | `LOOP_COMPLETE` | Advanced end-to-end idea-to-code workflow; powerful, slower, and best treated as a fun example |
| `research` | research | `presets/research.yml` | `researcher`, `synthesizer` | `research.start` | `RESEARCH_COMPLETE` | Read-only codebase and architecture exploration with evidence-first synthesis |
| `review` | review | `presets/review.yml` | `reviewer`, `analyzer`, `closer` | `review.start` | `REVIEW_COMPLETE` | Adversarial code review without making modifications |
| `software-factory` | development | `presets/software-factory.yml` | `probe`, `upgrader`, `builder`, `verify_gate`, `verifier` | `factory.start` | `LOOP_COMPLETE` | Lean closed-loop software factory (H1 default): native Rust `ralph factory` gates, `COMPASS.md`, stall detection, no `build_planner` — also accessible via `factory:` YAML sugar |
| `software-factory-invariants` | development | `presets/software-factory-invariants.yml` | `probe`, `upgrader`, `invariant_author`, `invariant_red_gate`, `invariant_dispute_gate`, `builder`, `verify_gate`, `verifier` | `factory.start` | `LOOP_COMPLETE` | Risk-tiered software factory (H2): adds delta-only pre-build black-box invariant verifiers, immutable SHA-256 `.ralph-invariants/_helpers.mjs`, 1-shot dispute gate, and safe lock promotion |
| `software-factory-swarm` | development | `presets/software-factory-swarm.yml` | `probe`, `upgrader`, `build_planner`, `builder` (`concurrency: 2`, `isolation: worktree`), `verify_gate`, `verifier` (`concurrency: 2`, `isolation: read_only`), `verdict` (`veto_on_fail`) | `factory.start` | `LOOP_COMPLETE` | Opt-in bounded swarm software factory with separate `build_planner`, worktree-isolated parallel builder, 2× parallel read-only aspect verifiers, and zero-token `ralph factory verdict` |
| `software-factory-invariants-swarm` | development | `presets/software-factory-invariants-swarm.yml` | `probe`, `upgrader`, `invariant_author`, `invariant_red_gate`, `invariant_dispute_gate`, `builder`, `verify_gate`, `verifier` (`concurrency: 2`, `isolation: read_only`), `verdict` (`veto_on_fail`) | `factory.start` | `LOOP_COMPLETE` | Opt-in high-assurance swarm software factory (H3): combines delta black-box invariants and immutable `.ralph-invariants/_helpers.mjs` with 2× parallel read-only aspect verifiers, live `ralph swarm post`/`read` message board, and zero-token `ralph factory verdict` |

> **Shortcut vs. preset note:** `ralph factory init` writes a concise `factory:` `ralph.yml` with `planning: inline` (matching `software-factory`, `software-factory-invariants`, and `software-factory-invariants-swarm`). Use `-H builtin:software-factory-swarm` directly when you want the preset's separate `build_planner` and worktree-isolated parallel `builder` (`concurrency: 2`).

## Internal Presets

Ralph also keeps a few internal/testing presets available without advertising them in `presets/index.json`:

- `hatless-baseline` (`presets/hatless-baseline.yml`, no hats, `task.start` → `LOOP_COMPLETE`)
- `merge-loop` (`crates/ralph-cli/presets/merge-loop.yml`, `merger`, `resolver`, `tester`, `cleaner`, `failure_handler`, `merge.start` → `MERGE_COMPLETE`)

## Recommended Workflow

- Use `code-assist` for lean everyday implementation tasks with independent read-only review.
- Use `software-factory` (or `ralph factory init`) for closed-loop builds with native deterministic `probe`, `verify`, and `gate` checks; add `--with-invariants` / `--parallel-verify` when higher assurance is warranted.
- Use `debug`, `research`, or `review` when you need a specialized mode.
- Use `pdd-to-code-assist` when you specifically want an end-to-end exploratory workflow and are comfortable paying for extra iterations.

## Why The Builtin Set Is Small

Every builtin preset becomes product surface area:

- It must be documented.
- It must be tested and kept working.
- It must appear coherent in API and CLI listings.

Ralph now prefers a small supported set plus documentation examples for more experimental or niche orchestration patterns.

## Examples Instead Of Builtins

Historical workflow ideas such as spec-driven development, red-team review, mob programming, and fresh-eyes loops are now examples rather than shipped builtins. See:

- [Examples Index](../examples/index.md)
- [Spec-Driven Development Example](../examples/spec-driven.md)
- [Multi-Hat Workflow](../examples/multi-hat.md)

## Usage Examples

```bash
# Default implementation workflow
ralph run -c ralph.yml -H builtin:code-assist -p "Add OAuth login"

# Debugging
ralph run -c ralph.yml -H builtin:debug -p "Investigate why login fails on mobile"

# Research
ralph run -c ralph.yml -H builtin:research -p "Map the authentication architecture"

# Review
ralph run -c ralph.yml -H builtin:review -p "Review the changes in src/api/"

# Advanced/fun workflow
ralph run -c ralph.yml -H builtin:pdd-to-code-assist -p "Build a rate limiter"
```

## Common Workflow Patterns

Ralph built-ins usually follow one of these shapes:

### 1) Linear Pipeline
A fixed sequence of specialist hats.

Examples: `feature`, `bugfix`, `deploy`, `docs`

### 2) Critic / Actor Loop
One hat proposes, another critiques/validates, then iterates.

Examples: `spec-driven`, `review`, `fresh-eyes`

### 3) Multi-Reviewer + Synthesis
Parallel perspectives merged into one result.

Example: `pr-review`

### 4) Scatter-Gather (Waves)
One hat dispatches, parallel workers execute, an aggregator synthesizes.

Example: `wave-review`

See [Agent Waves](../advanced/agent-waves.md) for details.

### 5) Extended End-to-End Orchestration
Large multi-stage pipelines from idea through implementation.

Example: `pdd-to-code-assist`

## Split Config vs Single-File Config

Recommended:
- Keep core/runtime config in `ralph.yml`
- Select workflow via `-H builtin:<name>`

Backward-compatible single-file mode (still supported):

```bash
# Uses one combined preset file as the main config
ralph run -c presets/feature.yml -p "Add OAuth login"
```

## Creating Your Own Hat Collection

Create a hats file with hats-related sections:

```yaml
event_loop:
  starting_event: "build.start"
  completion_promise: "LOOP_COMPLETE"

hats:
  builder:
    name: "Builder"
    triggers: ["build.start"]
    publishes: ["build.done"]
    instructions: |
      Implement the requested change and verify it.

  reviewer:
    name: "Reviewer"
    triggers: ["build.done"]
    publishes: ["LOOP_COMPLETE"]
    instructions: |
      Review the change, request fixes if needed, and close when done.
```

Run it:

```bash
ralph run -c ralph.yml -H .ralph/hats/my-workflow.yml
```

## TOML-Shape Presets (multi-file directory)

Ralph also loads the multi-file TOML preset format originally defined by [`@mobrienv/autoloop`](https://github.com/mikeyobrien/autoloop) — a directory containing `autoloops.toml`, `topology.toml`, `harness.md`, and per-role prompt files under `roles/`. This is treated as a first-class preset format alongside YAML; use `-H <name>` or `-H <path>` identically.

```bash
# Discoverable via the resolver (see "Preset Resolution" below)
ralph run -H autocode -p "Add OAuth login"

# Or point at the directory directly
ralph run -H /path/to/autocode -p "Add OAuth login"
```

**Authoring a TOML preset** — follow the autoloop authoring guide:

- **[Creating presets](https://mikeyobrien.github.io/autoloop/guides/creating-presets)** — directory layout, `autoloops.toml` + `topology.toml` fields, role prompt conventions, harness rules, fail-closed patterns.
- **[Bundled preset examples](https://github.com/mikeyobrien/autoloop/tree/main/packages/presets/presets)** — 15+ reference implementations (autocode, autofix, autoreview, autodebug, autospec, etc.) you can copy as a starting point.

The TOML shape is useful when each role needs its own prompt file, a separate harness, or more structure than a single YAML permits. Both shapes compile to the same internal representation, so nothing about the rest of ralph changes — the backend, CLI, event flow, and completion semantics work identically.

## Preset Resolution

`-H <name>` resolves a bare preset name against these paths in order (first hit wins):

1. `./presets/<name>(.yml|.yaml|/)` — project-local
2. `$XDG_CONFIG_HOME/ralph/presets/<name>/`
3. `$HOME/.config/ralph/presets/<name>/` — user, canonical
4. `$HOME/.config/autoloop/presets/<name>/` — shared with the autoloop CLI
5. `$RALPH_PRESETS_DIR/<name>/` — explicit override
6. `$AUTOLOOP_PRESETS_DIR/<name>/` — back-compat fallback

Run `ralph hats list-presets` to see everything discoverable on your system (both YAML and TOML shapes in one table).

## Source of Truth and Sync

- Canonical preset files: `presets/*.yml`
- Embedded CLI mirror: `crates/ralph-cli/presets/*.yml`
- Sync script: `./scripts/sync-embedded-files.sh`
