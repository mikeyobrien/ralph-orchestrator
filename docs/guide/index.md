# User Guide

Practical guides for using Ralph Orchestrator effectively.

## In This Section

| Guide | Description |
|-------|-------------|
| [Software Factory](software-factory.md) | 3-step closed-loop workflow with `factory:` config, invariants, and parallel verifiers |
| [Configuration](configuration.md) | Full core config reference |
| [Presets](presets.md) | Built-in hat collections |
| [CLI Reference](cli-reference.md) | Command-line interface |
| [Backends](backends.md) | Supported AI backends |
| [Writing Prompts](prompts.md) | Prompt engineering tips |
| [Cost Management](cost-management.md) | Controlling API costs |
| [Telegram Integration](telegram.md) | Human-in-the-loop via Telegram |

## Quick Links

### Getting Started

- Scaffold Software Factory: `ralph factory init`
- Validate and run: `ralph preflight -c ralph.yml && ralph run -P PROMPT.md`
- Initialize core config: `ralph init --backend claude`
- List built-in hat collections: `ralph init --list-presets`
- Run with hats: `ralph run -c ralph.yml -H builtin:code-assist`

### Running Ralph

- Basic run (core only): `ralph run -c ralph.yml`
- With hats: `ralph run -c ralph.yml -H builtin:debug`
- With inline prompt: `ralph run -c ralph.yml -H builtin:code-assist -p "Implement feature X"`
- Headless mode: `ralph run --no-tui`
- Resume session: `ralph run --continue`

### Monitoring

- View event history: `ralph events`
- Check memories: `ralph tools memory list`
- Check tasks: `ralph tools task list`

## Choosing a Workflow

| Your Situation | Recommended Approach |
|----------------|---------------------|
| Closed-loop feature build | `ralph factory init` ([Software Factory](software-factory.md)) |
| Simple task | Core only (no hats) |
| Implementation work | `-H builtin:code-assist` |
| Bug investigation | `-H builtin:debug` |
| Code review | `-H builtin:review` |
| Exploration and architecture mapping | `-H builtin:research` |

## Common Tasks

### Start a Software Factory Loop

```bash
ralph factory init
# Write PROMPT.md (edit cli.backend in ralph.yml if not using claude)
ralph preflight -c ralph.yml
ralph run -P PROMPT.md
```

### Start a New Feature

```bash
ralph init --backend claude
ralph run -c ralph.yml -H builtin:code-assist -p "Add OAuth login"
```

### Debug an Issue

```bash
ralph run -c ralph.yml -H builtin:debug -p "Investigate why user authentication fails on mobile"
```

### Review Code

```bash
ralph run -c ralph.yml -H builtin:review -p "Review the changes in src/api/"
```

## Next Steps

Start with [Configuration](configuration.md) to understand all options.
