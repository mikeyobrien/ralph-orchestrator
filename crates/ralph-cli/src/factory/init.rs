//! Scaffolding for `ralph factory init [--with-invariants] [--force]`.

use anyhow::{Context, Result, bail};
use std::fs;
use std::path::Path;

const COMPASS_TEMPLATE: &str = "\
# COMPASS.md

## Goals
- Deliver every requirement in `PROMPT.md` with minimal, idiomatic code.
- Keep verification fast, deterministic, and green before completion.

## 1-Year North Star
- Extend this project additively through clean boundaries without rewriting core files.

## Architectural Principles
1. Prefer small, single-responsibility modules with explicit contracts.
2. Fail closed on invalid input, missing credentials, and integrity errors.
3. Verify behavior at the real interface (CLI, HTTP, DB, or public API) with zero mocks.

## Protected Seams
- Keep domain logic separate from transport/CLI/UI wiring.
- Keep storage/persistence behind a thin, testable boundary.
- Preserve existing public contracts across waves; add rather than break.

## Anti-YAGNI Boundary
- Build only what `PROMPT.md` requests today.
- Do not add speculative routes, CLI flags, config knobs, tables, or dead exports.
";

/// Outcome returned after writing `COMPASS.md` and `ralph.yml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ScaffoldOutcome {
    pub(crate) preset_name: &'static str,
    pub(crate) compass_lines: usize,
}

/// Scaffolds `COMPASS.md` (<=30 lines) and `ralph.yml`, refusing to clobber unless `force`.
pub(crate) fn scaffold_factory(
    root: &Path,
    with_invariants: bool,
    force: bool,
) -> Result<ScaffoldOutcome> {
    let compass_path = root.join("COMPASS.md");
    let config_path = root.join("ralph.yml");

    if !force {
        let mut existing = Vec::new();
        if compass_path.exists() {
            existing.push("COMPASS.md");
        }
        if config_path.exists() {
            existing.push("ralph.yml");
        }
        if !existing.is_empty() {
            bail!(
                "{} already exists. Re-run with --force to overwrite.",
                existing.join(" and ")
            );
        }
    }

    let (preset_name, max_iterations, max_script_runs, max_runtime_seconds, gate_command) =
        if with_invariants {
            (
                "software-factory-invariants",
                24,
                36,
                3600,
                r#"["ralph", "factory", "gate", "--invariants"]"#,
            )
        } else {
            (
                "software-factory",
                16,
                30,
                1800,
                r#"["ralph", "factory", "gate"]"#,
            )
        };

    let config_content = format!(
        "# Software Factory v2.5 configuration\n\
         # Run: ralph run -c ralph.yml -H builtin:{preset_name}\n\
         \n\
         cli:\n\
         \x20\x20backend: \"claude\"\n\
         \x20\x20prompt_mode: \"arg\"\n\
         \n\
         event_loop:\n\
         \x20\x20prompt_file: \"PROMPT.md\"\n\
         \x20\x20starting_event: \"factory.start\"\n\
         \x20\x20completion_promise: \"LOOP_COMPLETE\"\n\
         \x20\x20cancellation_promise: \"loop.cancel\"\n\
         \x20\x20required_events: [\"review.passed\"]\n\
         \x20\x20enforce_hat_scope: true\n\
         \x20\x20max_iterations: {max_iterations}\n\
         \x20\x20max_script_runs: {max_script_runs}\n\
         \x20\x20max_runtime_seconds: {max_runtime_seconds}\n\
         \x20\x20max_consecutive_failures: 4\n\
         \n\
         core:\n\
         \x20\x20specs_dir: \".ralph/specs/\"\n\
         \x20\x20scratchpad:\n\
         \x20\x20\x20\x20enabled: false\n\
         \x20\x20guardrails:\n\
         \x20\x20\x20\x20- \"Fix root causes; never weaken tests, add skips/suppressions, hardcode secrets, or leave stray files.\"\n\
         \n\
         gates:\n\
         \x20\x20- event: \"LOOP_COMPLETE\"\n\
         \x20\x20\x20\x20blocked: \"verify.blocked\"\n\
         \x20\x20\x20\x20requires:\n\
         \x20\x20\x20\x20\x20\x20- command: {gate_command}\n\
         \x20\x20\x20\x20\x20\x20\x20\x20timeout: 180\n"
    );

    fs::write(&compass_path, COMPASS_TEMPLATE)
        .with_context(|| format!("Failed to write {}", compass_path.display()))?;
    fs::write(&config_path, config_content)
        .with_context(|| format!("Failed to write {}", config_path.display()))?;

    Ok(ScaffoldOutcome {
        preset_name,
        compass_lines: COMPASS_TEMPLATE.lines().count(),
    })
}
