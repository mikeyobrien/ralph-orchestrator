# Advanced Topics

Deep dives into Ralph Orchestrator (`v2.14.0`) internals and advanced usage patterns.

## In This Section

| Topic | Description |
|-------|-------------|
| [Architecture](architecture.md) | System design and crate structure |
| [Creating Custom Hats](custom-hats.md) | Design and implement custom hats |
| [Event System Design](event-system.md) | `gates:` / `gate_event()` routing, `default_publishes` gating, scope enforcement, and `64 KiB` script caps |
| [Loop Detection](loop-detection.md) | Native `ProgressWatchdog` stall detection, 1-strike recovery, `TerminationReason` limits, and `core.guardrails` |
| [Memory System](memory-system.md) | Persistent learning mechanics |
| [Task System](task-system.md) | Runtime work tracking |
| [Testing & Validation](testing.md) | Smoke tests, E2E tests, TUI validation |
| [Diagnostics](diagnostics.md) | Debug with full visibility |
| [Parallel Loops](parallel-loops.md) | Run multiple loops concurrently with worktrees |
| [Agent Waves & Bounded Swarms](agent-waves.md) | 3-tier caps, `quorum`/`first_verified`/`veto_on_fail`, isolation modes, `.ralph/swarm-trails.jsonl`, `ralph swarm`, `allow_parallel_hats`, and `ralph factory verdict` |
| [Software Factory Guide](../guide/software-factory.md) | End-to-end sequential and swarm factory pipelines |

## When to Read This

These guides are for you if:

- You're building complex multi-hat or bounded-swarm workflows
- You want to understand how `ProgressWatchdog`, `gates:`, and `default_publishes` enforce reliability in `v2.14.0`
- You're contributing to Ralph development
- You need to debug tricky orchestration or stall issues
- You're extending Ralph with custom backends

## Key Concepts

### Crate Architecture

Ralph is organized as a Cargo workspace:

```
ralph-orchestrator/
├── crates/
│   ├── ralph-proto/     # Protocol types
│   ├── ralph-core/      # Orchestration engine
│   ├── ralph-adapters/  # CLI backends
│   ├── ralph-telegram/  # Telegram bot for human-in-the-loop
│   ├── ralph-tui/       # Terminal UI
│   ├── ralph-cli/       # Binary entry point
│   ├── ralph-e2e/       # End-to-end testing
│   └── ralph-bench/     # Benchmarking
```

### Event Flow

Events are the nervous system of hat-based Ralph:

```mermaid
flowchart LR
    A[starting_event] --> B[EventBus]
    B --> C[Hat Selection]
    C --> D[Hat Execution]
    D --> E["Event Emission / default_publishes"]
    E --> F["Scope Enforcement & gate_event()"]
    F --> B
```

### State Management

Ralph uses files for all persistent state:

| File | Purpose |
|------|---------|
| `.agent/memories.md` | Cross-session learning |
| `.agent/tasks.jsonl` | Runtime work tracking |
| `.agent/event_history.jsonl` | Event audit log |
| `.agent/scratchpad.md` | Iteration state (per-hat scratchpads may also exist) |
| `.ralph/events.jsonl` | Live event queue consumed each iteration |
| `.ralph/swarm-trails.jsonl` | `flock()`-protected bounded swarm blackboard (TTL + 8-byte SHA-256 dedup) |

## Quick Reference

### Enable Diagnostics

```bash
RALPH_DIAGNOSTICS=1 ralph run
```

### Run E2E Tests

```bash
cargo run -p ralph-e2e -- claude
```

### Record a Session

```bash
ralph run --record-session debug.jsonl -p "your prompt"
```

### Validate TUI

```bash
# See TUI Validation in Testing guide
/tui-validate file:output.txt criteria:ralph-header
```

## Next Steps

Start with [Architecture](architecture.md) for the big picture, or jump straight to [Agent Waves & Bounded Swarms](agent-waves.md), [Loop Detection](loop-detection.md), [Event System Design](event-system.md), or the [Software Factory Guide](../guide/software-factory.md).
