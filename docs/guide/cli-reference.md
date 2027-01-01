# CLI Reference

Complete reference for Ralph's command-line interface.

## Global Options

These options are accepted by all commands.

| Option | Description |
|--------|-------------|
| `-c, --config <SOURCE>` | Primary config source (can be specified multiple times). Defaults to `ralph.yml`, or `$RALPH_CONFIG` when set. |
| `-H, --hats <SOURCE>` | Hat collection source (`file`, `builtin:<name>`, or URL). |
| `-v, --verbose` | Verbose output |
| `--color <MODE>` | Color output: `auto`, `always`, `never` |
| `-h, --help` | Show help |
| `-V, --version` | Show version |

### Core Config Sources (`-c`)

The `-c` flag specifies where to load **core** configuration from. If not provided, `ralph` falls back to:

1. `$RALPH_CONFIG` when present
2. `ralph.yml`

**Core source types:**

| Format | Description |
|--------|-------------|
| `ralph.yml` | Local file path |
| `https://example.com/ralph.core.yml` | Remote URL |
| `core.field=value` | Core config override |

> `-c builtin:<name>` is no longer supported. Use `-H builtin:<name>` for hat collections.

The first non-override core source is used as the base config. Later core overrides replace earlier values.

Backward compatibility: a `-c` config file may still contain `hats`/`events` (single-file combined config).

If `-H/--hats` is provided, it takes precedence over hats in `-c`:
- `hats` and `events` from `-H` replace `hats`/`events` from `-c`
- `event_loop` values from `-H` override matching `event_loop` keys from `-c`
- `-c core.*=...` overrides are still applied last

**Supported override fields:**

| Field | Description |
|-------|-------------|
| `core.scratchpad` | Path to scratchpad file (string shorthand for `scratchpad.path`) |
| `core.specs_dir` | Path to specs directory |

Ralph rejects dotted overrides outside `core.*` unless the argument names an existing file. For example, use `ralph run --backend gemini` instead of `ralph run -c cli.backend=gemini`.

### Hat Collection Sources (`-H`)

The `-H` flag specifies where to load hat collections from.

| Format | Description |
|--------|-------------|
| `hats/feature.yml` | Local hats file |
| `builtin:code-assist` | Built-in hat collection |
| `https://example.com/hats.yml` | Remote hats file |

**Examples:**

```bash
# Core only (hatless)
ralph run -c ralph.yml

# Core + built-in hat collection
ralph run -c ralph.yml -H builtin:code-assist

# Core + file hat collection
ralph run -c ralph.yml -H hats/review.yml

# Core override + hats
ralph run -c ralph.yml -c core.specs_dir=./my-specs -H builtin:debug
```

## Commands

### ralph run

Run the orchestration loop.

```bash
ralph run [OPTIONS]
```

**Options:**

| Option | Description |
|--------|-------------|
| `-p, --prompt <TEXT>` | Inline prompt text |
| `-P, --prompt-file <FILE>` | Prompt file path |
| `--max-iterations <N>` | Override max iterations |
| `--completion-promise <TEXT>` | Override completion trigger |
| `--dry-run` | Show what would execute |
| `--no-tui` | Disable TUI mode |
| `--rpc` | Read JSON commands from stdin and write JSON Lines events to stdout |
| `-a, --autonomous` | Force headless mode |
| `--idle-timeout <SECS>` | TUI idle timeout |
| `--exclusive` | Wait for primary loop slot |
| `--no-auto-merge` | Skip automatic merge after worktree loops complete |
| `--skip-preflight` | Skip auto preflight checks (even when `features.preflight.enabled: true`) |
| `--record-session <FILE>` | Record session JSONL |
| `-q, --quiet` | Suppress streaming output |
| `--continue` | Resume from existing state |

In `--rpc` mode, the `loop_terminated` event reports the loop's `reason` and numeric `exit_code`.
Older senders may omit `exit_code`. For `restart_requested`, the code describes the loop outcome
even when the CLI handles the restart itself.

| `exit_code` | `reason` |
|-------------|----------|
| 0 | `completed`, `cancelled` |
| 1 | `consecutive_failures`, `loop_thrashing`, `loop_stale`, `validation_failure`, `stopped`, `workspace_gone` |
| 2 | `max_iterations`, `max_script_runs`, `max_runtime`, `max_cost` |
| 3 | `restart_requested` |
| 130 | `interrupted` |

### ralph init

Initialize `ralph.yml`.

```bash
ralph init [OPTIONS]
```

**Options:**

| Option | Description |
|--------|-------------|
| `--backend <NAME>` | Backend: `claude`, `kiro`, `kiro-acp`, `gemini`, `agy`, `antigravity`, `codex`, `forge`, `amp`, `copilot`, `opencode`, `pi`, `roo`, `omp`, `custom` |
| `--preset <NAME>` | Removed (monolithic presets no longer supported) |
| `--list-presets` | List available built-in hat collections |
| `--force` | Overwrite existing config |

### ralph preflight

Run the preflight check suite.

```bash
ralph preflight [OPTIONS]
```

**Options:**

| Option | Description |
|--------|-------------|
| `--format <human|json>` | Output format |
| `--strict` | Treat warnings as failures |
| `--check <NAME>` | Run one or more checks by name |

Default check names:

- `config`
- `hooks`
- `backend`
- `telegram`
- `git`
- `paths`
- `tools`
- `specs`

Notes:

- `--check` can be repeated (for example: `--check hooks --check config`).
- `--strict` fails when there are warnings (not just failures).
- During `ralph run`, auto-preflight uses `features.preflight.skip` to skip checks by these names.

### ralph hooks

Validate hooks configuration and command wiring without starting loop execution.

```bash
ralph hooks <COMMAND>
```

**Subcommands:**

- `validate [--format human|json]`

`ralph hooks validate` behavior:

- Exit code `0`: validation passed.
- Exit code `1`: one or more diagnostics (or config load/parse failure).
- `--format human` (default): readable report with diagnostics.
- `--format json`: structured report (`pass`, `source`, `hooks_enabled`, `checked_hooks`, `diagnostics`).

Try it against the minimal sample hooks config:

- `ralph hooks validate -c examples/hooks/minimal/ralph.hooks.yml`
- Config: [`examples/hooks/minimal/ralph.hooks.yml`](https://github.com/mikeyobrien/ralph-orchestrator/blob/main/examples/hooks/minimal/ralph.hooks.yml)
- Scripts: [`examples/hooks/scripts/env-guard.sh`](https://github.com/mikeyobrien/ralph-orchestrator/blob/main/examples/hooks/scripts/env-guard.sh), [`examples/hooks/scripts/notify.sh`](https://github.com/mikeyobrien/ralph-orchestrator/blob/main/examples/hooks/scripts/notify.sh)

### ralph doctor

Run environment and first-run diagnostic checks.

```bash
ralph doctor [OPTIONS]
```

### ralph tutorial

Run interactive intro walkthrough.

```bash
ralph tutorial [OPTIONS]
```

### ralph plan

Start an interactive PDD planning session.

```bash
ralph plan [OPTIONS] [IDEA]
```

**Options:**

| Option | Description |
|--------|-------------|
| `<IDEA>` | Optional rough idea |
| `-b, --backend <BACKEND>` | Backend override |
| `--teams` | Enable Claude Code agent teams mode |
| `-- <ARGUMENTS>` | Custom backend arguments |

### ralph code-task

Generate code task files from a description or PDD plan.

```bash
ralph code-task [OPTIONS] [INPUT]
```

### ralph task

Deprecated legacy alias for `ralph code-task`.

```bash
ralph task [OPTIONS] [INPUT]
```

### ralph events

View event history for the current or selected run.

```bash
ralph events [OPTIONS]
```

**Options:**

| Option | Description |
|--------|-------------|
| `--file <PATH>` | Use a specific events file |
| `--clear` | Clear event history |

### ralph emit

Emit an event to the current run's events file.

```bash
ralph emit <TOPIC> [PAYLOAD] [OPTIONS]
```

**Options:**

| Option | Description |
|--------|-------------|
| `<TOPIC>` | Event topic (e.g., `build.done`) |
| `[PAYLOAD]` | Optional payload (string or JSON when `--json` is set) |
| `-j, --json` | Parse payload as JSON object |
| `--ts <TIMESTAMP>` | Override event timestamp |
| `--file <PATH>` | Events file path (`.ralph/events.jsonl`) |

### ralph clean

By default, deletes the whole `.ralph/agent` directory — scratchpad, `memories.md`, and
`tasks.jsonl` included. Use `--diagnostics` or `--events` to target run artifacts instead.

```bash
ralph clean [OPTIONS]
```

**Options:**

| Option | Description |
|--------|-------------|
| `--diagnostics` | Clean `.ralph/diagnostics` instead of the agent directory |
| `--events` | Clean event run history: `.ralph/events.jsonl`, `.ralph/events-*.jsonl`, and the `.ralph/current-events` marker |
| `--dry-run` | Preview deletions |

`--diagnostics` and `--events` are mutually exclusive; run the command twice to clear both.

### ralph loops

Manage parallel loops and worktree loop lifecycle.

```bash
ralph loops [OPTIONS] [COMMAND]
```

**Subcommands:**

- `list [--json] [--all]`
- `logs <loop-id> [--follow]`
- `history <loop-id> [--json]`
- `retry <loop-id>`
- `discard <loop-id> [--yes]`
- `stop [loop-id] [--force]`
- `resume <loop-id>`
- `prune`
- `attach <loop-id>`
- `diff <loop-id> [--stat]`
- `publish-review <loop-id> [--remote <remote>] [--remote-branch <branch>] [--base <ref>] [--summary <path>]`
- `rebase [loop-id] [--base <ref>] [--remote <remote>] [--no-fetch] [--push]`
- `merge <loop-id> [--force]`
- `process`
- `merge-button-state <loop-id>`

`ralph loops resume <loop-id>` writes a resume signal for suspended loops. It is idempotent:
re-running the command reports that resume was already requested (or that the loop is not suspended).

`ralph loops publish-review <loop-id>` pushes `ralph/<loop-id>` to a remote review branch and writes a local `.ralph/reviews/<loop-id>.md` summary. `ralph loops rebase` rebases one loop branch, or all queued/needs-review and non-running `ralph/*` worktree branches, onto the selected base without merging to that base.

### ralph hats

Manage and inspect configured hats.

```bash
ralph hats [OPTIONS] [COMMAND]
```

**Subcommands:**

- `list [--format table|json]`
- `show <name>`
- `validate [-i|--instructions]`
- `graph [--format unicode|ascii|compact|mermaid|ai] [--backend <backend>]`

`graph` renders the hat topology DAG. The `unicode` (default), `ascii`,
`compact`, and `mermaid` formats render locally and deterministically without
invoking a model; `--format ai` calls a model via the configured backend
(`-b`/`--backend` is ignored by local formats).

`validate` checks topology only: starting event has a subscriber, published
events have subscribers, dead ends. `-i/--instructions` adds instruction sanity
checks on top, scanning each hat's `instructions` plus `.ralph/agent/<hat-id>.md`
(when that file exists) and warning about:

- `emit <topic>` sites whose topic is not in that hat's `publishes`
- backticked topics that belong to another hat (copy-paste leftovers)
- hats with no instructions at all

Instruction findings are always warnings, never errors — prose is advisory.
Topics named in prose without backticks are ignored, as are backticked tokens
that aren't topics anywhere in the config.

### ralph web

Run the web dashboard.

```bash
ralph web [OPTIONS]
```

**Options:**

| Option | Description |
|--------|-------------|
| `--backend-port <BACKEND_PORT>` | RPC API port (default: 3000) |
| `--frontend-port <FRONTEND_PORT>` | Frontend port (default: 5173) |
| `--workspace <WORKSPACE>` | Workspace root |
| `--legacy-node-api` | Run deprecated Node tRPC backend instead of Rust RPC API |
| `--no-open` | Do not open browser |

### ralph mcp

Run Ralph as a Model Context Protocol server over `stdio`.

```bash
ralph mcp serve
```

Notes:

- v1 is tools-only and `stdio`-only.
- Launch it from an MCP client configuration, not an interactive terminal workflow.
- The server exposes Ralph control-plane methods as MCP tools, including polling stream tools such as `stream_next`.

### ralph bot

Manage Telegram bot setup and testing.

```bash
ralph bot [OPTIONS] <COMMAND>
```

**Subcommands:**

- `onboard [--token <TOKEN>] [--chat-id <CHAT_ID>] [--timeout <SECONDS>]`
- `status`
- `test [MESSAGE]`
- `token set <TOKEN> [--config <path>]`
- `daemon`

### ralph wave

Dispatch wave events for parallel hat execution.

```bash
ralph wave emit <TOPIC> --payloads <ITEM>...
```

**Options:**

| Option | Description |
|--------|-------------|
| `<TOPIC>` | Event topic targeting a wave-capable hat |
| `--payloads <ITEM>...` | One or more payloads, each becomes a separate event |

Each payload becomes an event tagged with a shared `wave_id`. The loop runner spawns parallel backend instances bounded by the target hat's `concurrency` setting.

Blocked when `RALPH_WAVE_WORKER=1` (prevents nested waves).

See [Agent Waves](../advanced/agent-waves.md) for full details.

### ralph factory

Native Rust subcommands for the Software Factory workflow (`v2.14.0`). See [Software Factory](software-factory.md) for end-to-end architecture and guides.

```bash
ralph factory <COMMAND>
```

**Subcommands and flags:**

| Command | Description |
|---------|-------------|
| `init [--with-invariants] [--parallel-verify] [--force]` | Scaffold `COMPASS.md` and a concise `factory:` `ralph.yml` (`--with-invariants` sets `factory.invariants: true`, `--parallel-verify` sets `factory.parallel_verify: true`, `--force` overwrites existing files) |
| `probe [--invariants]` | Run polyglot workspace readiness, hygiene, security, and optional `COMPASS.md` probe; emits `upgrade.passed` or `upgrade.needed` |
| `verify [--invariants] [--fanout-aspects] [--exit-code]` | Run deterministic pre-review verification (tests, hygiene, security, optional invariants). Emits `checks.green` or `verify.blocked` / `verify.rejected` (or 2 aspect wave events with `--fanout-aspects`). `--exit-code` skips event emission and exits non-zero unless status is `checks.green` |
| `gate [--invariants]` | Run the final `LOOP_COMPLETE` gate (shares verification core with `verify` and promotes invariant locks when `--invariants` is set); exits non-zero on failure without emitting events |
| `verdict` | Deterministic zero-token aggregator for parallel aspect verifier results (`RALPH_TRIGGER_EVENTS_FILE` or `RALPH_TRIGGER_TOPIC` / `RALPH_TRIGGER_PAYLOAD` / `RALPH_TRIGGER_WAVE_*`); fails closed on missing, duplicate, mixed, or rejected wave results and emits `review.passed` + `LOOP_COMPLETE`, `slice.passed`, or `verify.rejected` |
| `invariants red-gate` | Run pre-build red-before-green validation and write `.ralph/invariants.sha256` |
| `invariants dispute-gate` | Run the fail-closed 1-shot `invariants.dispute` escape-hatch gate (max 1 dispute per wave) |
| `invariants helpers` | Materialize or verify read-only `.ralph-invariants/_helpers.mjs` and print its path and SHA-256 JSON |

`--invariants` enforces SHA-256-locked `.ralph-invariants/*.mjs` integrity, execution, and promotion state on `probe`, `verify`, and `gate`.

Optional environment variables read by `ralph factory`: `RALPH_FACTORY_MODE`, `RALPH_FACTORY_VERIFY_SCRIPT`, `RALPH_EVAL_WAVE` (default `1`), `RALPH_TRIGGER_EVENTS_FILE`, `RALPH_TRIGGER_TOPIC`, `RALPH_TRIGGER_PAYLOAD`, `RALPH_TRIGGER_WAVE_ID`, `RALPH_TRIGGER_WAVE_INDEX`, `RALPH_TRIGGER_WAVE_TOTAL`, and `RALPH_EVENTS_FILE`.

### ralph swarm

Zero-LLM-overhead CLI commands for the live swarm message board backed by `flock()`-protected `.ralph/swarm-trails.jsonl`.

```bash
ralph swarm <COMMAND>
```

#### ralph swarm post

Post a concise, TTL-expiring note to the live message board.

```bash
ralph swarm post --kind <KIND> --scope <SCOPE> --summary <TEXT> [OPTIONS]
```

**Options:**

| Option | Description |
|--------|-------------|
| `--kind <finding\|dead-end\|claim\|veto>` | Required note kind (stored and displayed as `dead_end` in `.ralph/swarm-trails.jsonl` and `ralph swarm read`) |
| `--scope <SCOPE>` | Required file path, module seam, or topic scope (non-empty) |
| `--summary <TEXT>` | Required concise note for sibling workers (non-empty) |
| `--ttl <SECS>` | Expiration TTL in seconds (default: `600`, must be `> 0`) |
| `--wave <ID>` | Wave ID tag (defaults to `$RALPH_WAVE_ID`, else `global`) |
| `--worker <INDEX>` | Worker index tag (defaults to `$RALPH_WAVE_INDEX`, else `0`) |

#### ralph swarm read

Read the compact, TTL-filtered, 8-byte SHA-256 deduplicated message board.

```bash
ralph swarm read [OPTIONS]
```

**Options:**

| Option | Description |
|--------|-------------|
| `--wave <ID>` | Optional wave ID filter |
| `--limit <N>` | Maximum number of deduplicated entries to print (default: `20`; `0` prints nothing) |

Expired entries are omitted on read. Identical normalized notes across workers collapse into one line showing `seen_by=<count>[<workers>]`. An empty board prints `(empty board)`.

### ralph tools

Runtime tools for memories, tasks, and skills.

#### ralph tools memory

```bash
ralph tools memory <SUBCOMMAND>
```

**Subcommands:**

| Command | Description |
|---------|-------------|
| `init` | Initialize memory file |
| `add <CONTENT>` | Store a new memory |
| `search <QUERY>` | Search memories |
| `list` | List memories |
| `show <ID>` | Show a memory |
| `delete <ID>` | Delete a memory |
| `prime` | Prime context memory output |

#### ralph tools task

```bash
ralph tools task <SUBCOMMAND>
```

**Subcommands:**

| Command | Description |
|---------|-------------|
| `add <TITLE>` | Create a task |
| `list` | List all tasks |
| `ready` | List unblocked tasks |
| `close <ID>` | Mark task complete |
| `fail <ID>` | Mark task failed |
| `show <ID>` | Show task details |

#### ralph tools skill

```bash
ralph tools skill <SUBCOMMAND>
```

#### ralph tools interact

Interact with human via Telegram progress/proactiveness hooks.

### ralph completions

Generate shell completions.

```bash
ralph completions <SHELL>
```

Supported shells: `bash`, `elvish`, `fish`, `powershell`, `zsh`.

## Exit Codes

| Code | Meaning |
|------|---------|
| 0 | Completion promise reached (`LOOP_COMPLETE`) |
| 1 | Failure or stop condition (failure/cancelled/throttled state) |
| 2 | Runtime limits reached (`max-iterations`, `max-runtime`, or `max-cost`) |
| 3 | Loop requested restart |
| 130 | Interrupted by signal (Ctrl-C / SIGINT) |

## Environment Variables

| Variable | Description |
|----------|-------------|
| `RALPH_DIAGNOSTICS` | Set to `1` to enable diagnostics |
| `RALPH_CONFIG` | Default config file path |
| `NO_COLOR` | Disable color output |
| `RALPH_WAVE_WORKER` | Set to `1` inside wave workers (blocks nested waves) |
| `RALPH_WAVE_ID` | Wave correlation ID (set on wave workers) |
| `RALPH_WAVE_INDEX` | 0-based worker index within the wave |
| `RALPH_EVENTS_FILE` | Per-worker events file path (set on wave workers) |

## Shell Completion

Generate shell completions:

```bash
# Bash
ralph completions bash > ~/.local/share/bash-completion/completions/ralph

# Zsh
ralph completions zsh > ~/.zfunc/_ralph

# Fish
ralph completions fish > ~/.config/fish/completions/ralph.fish
```
