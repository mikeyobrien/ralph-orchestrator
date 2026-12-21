# Ralph Hat Collections

This directory contains the canonical built-in hat collections Ralph still ships and supports.

Built-ins are embedded into the CLI from these files and exposed through `ralph init --list-presets`.

## Supported Builtins

| Collection | Source | Best for |
|---|---|---|
| `autoresearch` | `presets/autoresearch.yml` | Autonomous experiment loop for any measurable improvement |
| `code-assist` | `presets/code-assist.yml` | Default implementation workflow |
| `code-assist-astra` | `presets/code-assist-astra.yml` | Astra milestone delivery with independent Neon QA and signed evidence |
| `code-assist-multimodel` | `presets/code-assist-multimodel.yml` | code-assist with per-role models (Fable 5.2 plans; Opus 5.5 builds, reviews, and gates) |
| `debug` | `presets/debug.yml` | Investigation and fix verification |
| `research` | `presets/research.yml` | Read-only exploration and synthesis |
| `review` | `presets/review.yml` | Adversarial code review |
| `pdd-to-code-assist` | `presets/pdd-to-code-assist.yml` | Advanced end-to-end idea-to-code workflow |

## Code Assist Astra

From the Git repository root, configure one trusted check as a JSON argument
array before launching. Ralph reads it at startup and never takes a command from
a handoff. Use a check that leaves the deliverable unchanged.

```bash
cargo build --bin ralph
export PATH="$PWD/target/debug:$PATH"
export RALPH_ASTRA_CHECK='["cargo","test"]'
ralph run -c ralph.yml -H builtin:code-assist-astra -p "Your request"
```

Use a trusted workspace. The Codex adapter uses `exec --yolo` and AGY runs in
auto mode. Protect the check and its inputs independently in CI. A trusted
command can still execute code from the checkout. Use the built-in name for
runtime verification. Every Astra model turn has a 30-minute limit. Set
`event_loop.max_runtime_seconds` separately for the whole run.

### Routine work

GPT-6.3 Astra High owns the outcome. On `qa.ready`, Ralph runs the configured
check. Gemini 4 Neon High independently exercises the result and signs off.
Ralph checks the active role, baseline and hashes before accepting completion.
It writes a receipt and the review to `.ralph/evidence/astra-*/signoff.md`.
New guidance, rejection or changed files require fresh verification.

The snapshot covers the starting commit, current HEAD, changed tracked paths,
deletions and new nonignored files outside Ralph state. Keep deliverables outside
`.ralph/`. Run from a committed baseline. Restarting loses in-memory approval.
Ralph's normal landing behavior can auto-commit after completion.

### Full review

Ask for a signed HTML evidence packet or final review. On a `full` handoff
Neon signs and GPT-6.3 Astra Medium makes the final decision. Ralph generates
the packet directly from those records, runs the browser and print checks once,
and publishes the evidence directory only on success. The test count measures
project check invocations. The reviewer records qualitative findings separately.

### Preserve behavior across requests

Opt in by committing `ralph.obligations.json` at the project root. Give each
accepted behavior a stable ID. Include all of its relevant source, dependency
and test paths. A trailing slash matches a directory tree. Other paths match
exactly. For example, sorting numeric model names can silently change the
order of a usage export.

```json
[
  {
    "id": "usage-order",
    "behavior": "Keep models in first appearance order, including numeric names",
    "paths": ["report.mjs", "tests/usage/"],
    "check": "Run the frozen-input ordering regression with 10 before 2"
  }
]
```

From the project root, use the commit from **before** work started, even if a
later turn committed changes. Keep review files outside the paths under test.

```sh
ralph tools obligations --base "$BASE" > review.json
# Run the selected tests. Fill each status (pass or fail) and evidence in review.json.
ralph tools obligations --base "$BASE" --results review.json
```

The command compares tracked and nonignored new files with the baseline and
selects affected or new requirements. It fingerprints each check separately.
On repair submit the old results again to identify stale checks. Write output
to a different file. Pass `--previous failed.json` with the earlier failed
review to distinguish a repeated failure on identical inputs.

| Action | Next step |
|---|---|
| `verify` | Exercise missing or stale checks. Keep unaffected passes. |
| `repair` | Send the failed ID and evidence to the owner. |
| `diagnose` | Stop repeating the same repair. Investigate the blocker. |
| `ready` | Proceed with remaining project and signoff checks. |

With `--results`, only `ready` exits successfully. This validates the reviewer's
reported results and input fingerprints. It does not execute commands in the
record or prove a test ran. The QA hat enforces this workflow by instruction.
Coverage depends on the paths you declare. Existing project gates still apply.

For a deliberate change in requirements, replace the old entry with a new ID
and include both `"replaces": "usage-order"` and a nonempty `"reason"`.
QA must verify authorization. Silent removal and edits under the same ID fail.

### Rebuild and verify a packet

The CLI embeds [the template, renderer and browser checks](../crates/ralph-cli/presets/astra/).
Rendering uses Node.js. For `--check`, make `playwright` and `pdfjs-dist` available
to Node from the project root or via `NODE_PATH`. Use Playwright's Chromium
or set `RALPH_CHROME_CHANNEL=chrome` to use an installed Chrome. The live test
used Node 26, Chrome and PDF.js 5. The generated HTML works offline.

Run from the project root with the evidence directory as the argument.

```sh
ralph hats evidence .ralph/specs/my-change/evidence --check
```

The [runtime](../crates/ralph-cli/src/astra.rs) generates `packet.json`. Put that
file, `routing.log`, `report.md` and the referenced redacted logs in the same
directory. Evidence filenames are local basenames. Delivery paths in `files`
are relative to the project root. Use short stage names and concise summaries.
Supply optional positive `stageSeconds` values in stage order for a proportional
timeline. Otherwise the stages share the available width.
Report limitations in `risks`. Keep the full rationale in the linked records.
For incomplete work, set `signed` and `finalized` to false and explain `reason`.

For a signed review, include `signoff.md` with a PASS verdict and
`delivery.sha256` from `shasum -a 256` over all listed files. The renderer
rechecks the file contents. Only the finalizer adds `finalization.md` and
sets `finalized` to true. After any change, rerun the checks. Use only the
output of a successful run whose `checks.json` hash matches `index.html`.

The checker exercises keyboard and touch disclosure, expand/collapse all,
overflow and console errors at 320, 390, 430, 768 and 1440 pixels. It captures
`Desktop.png`, `Mobile.png` and `Proof.png`, then checks `A4.pdf` and `Letter.pdf`
for summary coverage, blank pages, supporting records and restored disclosure
state. Review the screenshots and PDFs for legibility before accepting the run.

## Internal Presets

These remain loadable for Ralph internals or testing, but are intentionally hidden from normal builtin listings:

- `hatless-baseline`
- `merge-loop`

## Product Positioning

- `code-assist` is the recommended default for implementation work.
- `pdd-to-code-assist` is intentionally kept as an advanced, fun example. It is slower, more expensive, and less predictable than `code-assist`.
- Other historical presets are now treated as documentation examples instead of supported builtins.

## Quick Start

```bash
ralph init --backend claude
ralph init --list-presets

ralph run -c ralph.yml -H builtin:autoresearch -p "Improve test coverage in src/core/"
ralph run -c ralph.yml -H builtin:code-assist -p "Add OAuth login"
ralph run -c ralph.yml -H builtin:debug -p "Investigate intermittent timeout"
ralph run -c ralph.yml -H builtin:research -p "Map auth architecture"
ralph run -c ralph.yml -H builtin:review -p "Review changes in src/api/"
ralph run -c ralph.yml -H builtin:pdd-to-code-assist -p "Build a new import pipeline"
```

## Examples Instead of Builtins

Example workflow patterns now live in the docs rather than as shipped preset files. See:

- `docs/examples/`
- `presets/COLLECTION.md`

## Importing External Presets

Ralph loads hat collections in two formats:

- **YAML** — single-file `<name>.yml` (ralph's native shape, same as the builtins in `presets/*.yml`).
- **TOML multi-file** — directory containing `autoloops.toml` + `topology.toml` + `roles/*.md` + optional `harness.md`. Originally the [`@mobrienv/autoloop`](https://github.com/mikeyobrien/autoloop) shape; ralph now treats it as first-class alongside YAML.

For the TOML shape, see the autoloop authoring guide:

- **[Creating presets](https://mikeyobrien.github.io/autoloop/guides/creating-presets)** — directory layout, `autoloops.toml` + `topology.toml` fields, role prompts, harness rules, fail-closed patterns.
- **[Bundled examples](https://github.com/mikeyobrien/autoloop/tree/main/packages/presets/presets)** — 15+ reference presets (autocode, autofix, autodebug, autospec, …) that work unchanged in ralph via `-H <name>`.

**Three ways to target a preset with `-H`:**

```bash
# 1. Bare name — looked up via the resolver (see below)
ralph run -c ralph.yml -H autocode -p "..."

# 2. Explicit path (YAML file or TOML directory, auto-detected)
ralph run -c ralph.yml -H ./path/to/autocode -p "..."
ralph run -c ralph.yml -H ./presets/code-assist.yml -p "..."

# 3. Shipped builtin
ralph run -c ralph.yml -H builtin:code-assist -p "..."
```

**Lookup order for `-H <name>`:**

1. `./presets/<name>(.yml|.yaml|/)` (project-local)
2. `$XDG_CONFIG_HOME/ralph/presets/<name>/`
3. `$HOME/.config/ralph/presets/<name>/`
4. `$HOME/.config/autoloop/presets/<name>/` (shared with autoloop CLI)
5. `$RALPH_PRESETS_DIR/<name>/`
6. `$AUTOLOOP_PRESETS_DIR/<name>/` (deprecated alias for #5)

First match wins. Use `ralph hats list-presets` to see everything discoverable on your system.

**TOML → Ralph mapping** (for TOML-dir presets):

| TOML | Ralph |
|---|---|
| `topology.toml` `[[role]].id` | `hats.<id>` |
| `role.prompt_file` contents | `hat.instructions` |
| `role.emits` | `hat.publishes` |
| `[handoff]` entries (inverted) | `hat.triggers` |
| `topology.completion` / `event_loop.completion_event` | `event_loop.completion_promise` |
| `event_loop.max_iterations` | `event_loop.max_iterations` |
| `event_loop.required_events` | `event_loop.required_events` |
| `handoff["loop.start"]` route | `event_loop.starting_event = "loop.start"` |
| `harness.md` (whole file) | prepended to every hat's `instructions` |

Ralph fields TOML presets don't populate (`cli.backend`, `core.specs_dir`, `core.guardrails`, etc.) still come from your `ralph.yml`, same as with a builtin hat collection.

The importer is extensible — see `crates/ralph-core/src/preset_source.rs` for the `PresetSource` trait; new preset shapes plug in by implementing `detect` + `load`.

## Source Of Truth

- Canonical builtins: `presets/*.yml`
- Builtin index: `presets/index.json`
- Embedded CLI mirror: `crates/ralph-cli/presets/*.yml`
- Sync script: `./scripts/sync-embedded-files.sh`
