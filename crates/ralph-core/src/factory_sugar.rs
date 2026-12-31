//! High-level `factory:` configuration sugar expansion.
//!
//! Expands a ~12–16 line user-authored `factory:` block deterministically into
//! ordinary, inspectable `event_loop`, `core`, `hooks`, `gates`, and `hats`
//! fields while preserving explicit user overrides (`cli:`, `core.guardrails`,
//! `event_loop.*`, custom `gates`, and explicit `hats`).

use crate::config::{ConfigError, RalphConfig};
use serde::{Deserialize, Serialize};
use serde_yaml::{Mapping, Value};
use std::collections::HashSet;

/// Canonical guardrails for Software Factory workflows.
pub const FACTORY_GUARDRAILS: &[&str] = &[
    "Make the workspace verifiable first (baseline checks/security/hygiene, or `/tmp/factory-verify.sh` in container mode).",
    "Fix root causes; never weaken tests, add skips/suppressions, hardcode secrets, or leave stray files.",
    "If an external secret or unavailable service blocks verification, emit `loop.cancel` with the blocker.",
];

/// Planning mode selected under `factory.planning`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FactoryPlanningMode {
    /// No separate `build_planner` hat; `builder` does an inline 3-bullet plan (H1 default).
    #[default]
    Inline,
    /// Legacy separate read-only `build_planner` hat before build/invariant authoring.
    Separate,
}

/// Top-level `factory:` sugar configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FactorySugarConfig {
    /// `false` (default) -> H1 lean closed-loop; `true` -> H2/H3 locked black-box invariants.
    pub invariants: bool,

    /// `false` (default) -> single fresh-context verifier; `true` -> 2x parallel aspect verifiers
    /// with Live Board (`ralph swarm post/read`) and strict `veto_on_fail` verdict aggregator (H3).
    pub parallel_verify: bool,

    /// `inline` (default, no `build_planner`) or `separate` (legacy `build_planner`).
    pub planning: FactoryPlanningMode,

    /// Global Tier 1 `event_loop.swarm.max_parallel_workers` when `parallel_verify: true`
    /// or when explicitly specified.
    pub max_workers: Option<u32>,
}

impl Default for FactorySugarConfig {
    fn default() -> Self {
        Self {
            invariants: false,
            parallel_verify: false,
            planning: FactoryPlanningMode::Inline,
            max_workers: None,
        }
    }
}

/// Validates a parsed [`FactorySugarConfig`].
pub(crate) fn validate_factory_sugar(cfg: &FactorySugarConfig) -> Result<(), ConfigError> {
    if cfg.max_workers == Some(0) {
        return Err(ConfigError::InvalidSwarmConfig {
            field: "factory.max_workers".to_string(),
            message: "must be >= 1".to_string(),
        });
    }
    Ok(())
}

/// Expands a top-level `factory:` block inside a raw YAML mapping before core
/// defaults are merged underneath.
///
/// Idempotent: sets `_factory_applied: true` so subsequent calls (or
/// `RalphConfig::normalize()` after serialization) are clean no-ops.
pub fn expand_factory_yaml_value(value: &mut Value) -> Result<(), ConfigError> {
    let Some(root) = value.as_mapping_mut() else {
        return Ok(());
    };

    let already_applied = map_get(root, "_factory_applied")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if already_applied {
        return Ok(());
    }

    let Some(factory_raw) = map_get(root, "factory").cloned() else {
        return Ok(());
    };
    if factory_raw.is_null() {
        return Ok(());
    }

    let factory_cfg: FactorySugarConfig = serde_yaml::from_value(factory_raw)?;
    validate_factory_sugar(&factory_cfg)?;

    let defaults = build_factory_defaults_value(&factory_cfg)?;
    let Some(defaults_map) = defaults.as_mapping() else {
        return Ok(());
    };

    // Deep-merge event_loop so every explicit user key wins.
    if let Some(default_el) = map_get(defaults_map, "event_loop") {
        let merged = match map_remove(root, "event_loop") {
            Some(user_el) if !user_el.is_null() => merge_defaults(default_el.clone(), user_el),
            _ => default_el.clone(),
        };
        map_insert(root, "event_loop", merged);
    }

    // Deep-merge core, preserving every explicit user guardrail verbatim and
    // appending any missing factory guardrail.
    if let Some(default_core) = map_get(defaults_map, "core") {
        let merged = match map_remove(root, "core") {
            Some(user_core) if !user_core.is_null() => {
                merge_core_with_guardrails(default_core.clone(), user_core)
            }
            _ => default_core.clone(),
        };
        map_insert(root, "core", merged);
    }

    // Deep-merge hooks defaults without overriding user hooks.
    if let Some(default_hooks) = map_get(defaults_map, "hooks") {
        let merged = match map_remove(root, "hooks") {
            Some(user_hooks) if !user_hooks.is_null() => {
                merge_defaults(default_hooks.clone(), user_hooks)
            }
            _ => default_hooks.clone(),
        };
        map_insert(root, "hooks", merged);
    }

    // Merge top-level gates without clobbering any explicit user gate for the same event.
    if let Some(Value::Sequence(default_gates)) = map_get(defaults_map, "gates") {
        let mut merged = match map_remove(root, "gates") {
            Some(Value::Sequence(user_gates)) => user_gates,
            Some(other) if !other.is_null() => vec![other],
            _ => Vec::new(),
        };
        let existing_events: HashSet<String> = merged
            .iter()
            .filter_map(|entry| {
                entry
                    .as_mapping()
                    .and_then(|m| map_get(m, "event"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .collect();
        for gate in default_gates {
            let gate_event = gate
                .as_mapping()
                .and_then(|m| map_get(m, "event"))
                .and_then(Value::as_str);
            if let Some(ev) = gate_event
                && existing_events.contains(ev)
            {
                continue;
            }
            merged.push(gate.clone());
        }
        map_insert(root, "gates", Value::Sequence(merged));
    }

    // Populate missing compiled hats (user-supplied hats take precedence).
    if let Some(Value::Mapping(default_hats)) = map_get(defaults_map, "hats") {
        let mut merged_hats = match map_remove(root, "hats") {
            Some(Value::Mapping(user_hats)) => user_hats,
            _ => Mapping::new(),
        };
        for (hat_key, hat_val) in default_hats {
            if !merged_hats.contains_key(hat_key) {
                merged_hats.insert(hat_key.clone(), hat_val.clone());
            }
        }
        map_insert(root, "hats", Value::Mapping(merged_hats));
    }

    map_insert(root, "_factory_applied", Value::Bool(true));
    Ok(())
}

/// Fallback expansion when a [`RalphConfig`] is constructed programmatically in
/// Rust with `factory: Some(...)` and passed to `normalize()`.
pub(crate) fn apply_factory_sugar_to_config(config: &mut RalphConfig) {
    if config.factory_applied {
        return;
    }
    let Some(factory_cfg) = config.factory.clone() else {
        return;
    };
    if validate_factory_sugar(&factory_cfg).is_err() {
        return;
    }
    let Ok(mut value) = serde_yaml::to_value(&*config) else {
        return;
    };
    // Avoid duplicating default core guardrails when called on a default struct.
    if let Ok(()) = expand_factory_yaml_value(&mut value)
        && let Ok(expanded) = serde_yaml::from_value::<RalphConfig>(value)
    {
        let workspace_root = config.core.workspace_root.clone();
        *config = expanded;
        config.core.workspace_root = workspace_root;
    }
}

fn build_factory_defaults_value(cfg: &FactorySugarConfig) -> Result<Value, ConfigError> {
    let yaml = render_factory_defaults_yaml(cfg);
    let value: Value = serde_yaml::from_str(&yaml)?;
    Ok(value)
}

fn render_factory_defaults_yaml(cfg: &FactorySugarConfig) -> String {
    let separate_plan = cfg.planning == FactoryPlanningMode::Separate;
    let inv = cfg.invariants;
    let par = cfg.parallel_verify;

    let max_iterations = match (inv, par, separate_plan) {
        (false, false, false) => 14,
        (false, false, true) => 16,
        (false, true, false) => 16,
        (false, true, true) => 18,
        (true, false, false) => 22,
        (true, false, true) => 24,
        (true, true, false) => 24,
        (true, true, true) => 26,
    };
    let max_script_runs = if inv { 36 } else { 30 };
    let max_runtime_seconds = if inv { 3600 } else { 1800 };

    let swarm_block = if par {
        let workers = cfg.max_workers.unwrap_or(2);
        format!("  swarm:\n    max_parallel_workers: {workers}\n    trail_ttl_secs: 600\n")
    } else if let Some(workers) = cfg.max_workers {
        format!("  swarm:\n    max_parallel_workers: {workers}\n")
    } else {
        String::new()
    };

    let probe_cmd = if inv {
        r#"["ralph", "factory", "probe", "--invariants"]"#
    } else {
        r#"["ralph", "factory", "probe"]"#
    };
    let gate_cmd = if inv {
        r#"["ralph", "factory", "gate", "--invariants"]"#
    } else {
        r#"["ralph", "factory", "gate"]"#
    };

    let mut verify_argv = vec!["\"ralph\"", "\"factory\"", "\"verify\""];
    if inv {
        verify_argv.push("\"--invariants\"");
    }
    if par {
        verify_argv.push("\"--fanout-aspects\"");
    }
    let verify_cmd = format!("[{}]", verify_argv.join(", "));
    let verify_publishes = if inv {
        "[checks.green, verify.blocked, verify.rejected]"
    } else {
        "[checks.green, verify.blocked]"
    };
    let verify_max_activations = if inv { 14 } else { 12 };
    let builder_max_activations = if inv { 10 } else { 8 };

    let planner_hat = if separate_plan {
        "  build_planner:
    name: Build Planner
    description: Read-only architecture, optional COMPASS.md alignment, and milestone slicing.
    triggers: [upgrade.passed, build_planner.timeout, build_planner.scope_violation]
    publishes: [plan.build, loop.cancel]
    default_publishes: plan.build
    max_activations: 2
    timeout: 240
    scratchpad: { enabled: false }
    disallowed_tools: [Edit, Write]
    instructions: |
      Read-only planning — do NOT edit files. Read `PROMPT.md`, `AGENTS.md` (if present), and `COMPASS.md` only if present.
      In container mode or recovery, emit a brief 3-6 bullet plan immediately; otherwise <=25 bullets covering files/contracts, slices, edge/security/persistence checks, and focused tests.
      When `COMPASS.md` exists: honor `## Protected Seams`, `## Architectural Principles`, and every numeric/LOC cap or forbidden flag/subsystem/export in `## Anti-YAGNI Boundary` / `## Non-Goals Today`.
      Emit `ralph emit \"plan.build\" \"<plan>\"` (or `ralph emit \"loop.cancel\" \"<blocker>\"`).\n"
    } else {
        ""
    };

    let invariant_hats = if inv {
        let mut author_triggers = vec![
            if separate_plan {
                "plan.build"
            } else {
                "upgrade.passed"
            },
            "upgrade.skip",
            "upgrader.timeout",
            "upgrader.exhausted",
            "probe.timeout",
            "probe.exhausted",
        ];
        if separate_plan {
            author_triggers.push("build_planner.exhausted");
        }
        author_triggers.extend([
            "invariants.invalid",
            "invariants.dispute.accepted",
            "invariant_author.timeout",
            "invariant_author.scope_violation",
            "invariant_red_gate.timeout",
            "invariant_red_gate.failed",
            "invariant_red_gate.exhausted",
            "invariant_red_gate.scope_violation",
            "invariant_dispute_gate.timeout",
            "invariant_dispute_gate.failed",
            "invariant_dispute_gate.exhausted",
            "invariant_dispute_gate.scope_violation",
        ]);
        format!(
            "  invariant_author:
    name: Delta Invariant Author
    description: Authors <=180 LOC W1 contracts and 50-90 LOC delta-only W2+ verifiers using immutable _helpers.mjs.
    triggers: [{triggers}]
    publishes: [invariants.written, loop.cancel]
    default_publishes: invariants.written
    max_activations: 3
    timeout: 300
    scratchpad: {{ enabled: false }}
    instructions: |
      Do NOT edit app code (`src/`, `bin/`, `test/`, `package.json`, `AGENTS.md`, `COMPASS.md`, `PROMPT.md`), prior `.ralph-invariants/wave*.mjs`, or immutable `.ralph-invariants/_helpers.mjs`.
      Write ONE Node ES module at `.ralph-invariants/verify_invariants.mjs` (hard ceiling `250` LOC).
      When `.ralph-invariants/_helpers.mjs` exists, import its helpers instead of rewriting boilerplate: `import {{ withTempDir, runCli, withHttpServer, withSqliteDb, countNonTestLoc }} from './_helpers.mjs';`.
      On Wave 1 (no prior `.ralph-invariants/wave*.mjs`), author a concise `<=180` LOC behavioral contract. On Wave 2+ (prior locked `wave*.mjs` run automatically), author a **delta-only** verifier targeting **50-90 LOC** covering ONLY new requirements, changed contracts, and cross-wave interactions — do NOT duplicate checks already covered by prior waves!
      Zero mocks/stubs/fakes (`sinon`, `nock`, `msw`, `jest`, `vitest`, `node:test` `mock`, `globalThis.fetch` monkey-patches). Drive the real server/CLI/DB/module and clean up in `finally` (<30s).
      Superset/capability export checks ONLY (e.g. `assert.equal(typeof mod.fn, \"function\")`); never assert closed exact-export equality (`Object.keys(mod).sort()`, `Reflect.ownKeys(mod)`, `Object.getOwnPropertyNames(mod)`, exact export length).
      Must exit non-zero on the pre-build tree (proving RED-before-GREEN) and exit 0 once `PROMPT.md` is built.
      On `invariants.dispute.accepted`: read `.ralph/invariant-dispute.json`; fix only genuinely self-contradictory assertions while keeping valid invariants intact. On `invariants.invalid` / `invariant_red_gate.*`, fix the exact defect in `.ralph/invariant-red-proof.json`. On `invariant_dispute_gate.*`, fail closed and emit `loop.cancel`.
      Emit `ralph emit \"invariants.written\" \"<concise invariant list>\"` (or `loop.cancel`).
  invariant_red_gate:
    name: Invariant Red Gate
    description: Validates red-before-green, <=250 LOC, zero mocks, superset exports, _helpers.mjs integrity, then SHA-256 locks.
    triggers: [invariants.written, invariant_author.exhausted]
    publishes: [invariants.locked, invariants.invalid, loop.cancel]
    max_activations: 5
    timeout: 120
    run: [\"ralph\", \"factory\", \"invariants\", \"red-gate\"]
  invariant_dispute_gate:
    name: Invariant Dispute Gate
    description: Fail-closed max-1 dispute gate guarding `.ralph/invariant-dispute-count` and SHA-256 locks.
    triggers: [invariants.dispute]
    publishes: [invariants.dispute.accepted, loop.cancel]
    max_activations: 3
    timeout: 60
    run: [\"ralph\", \"factory\", \"invariants\", \"dispute-gate\"]\n",
            triggers = author_triggers.join(", ")
        )
    } else {
        String::new()
    };

    let mut builder_triggers = Vec::new();
    if inv {
        builder_triggers.push("invariants.locked");
    } else if separate_plan {
        builder_triggers.extend([
            "plan.build",
            "upgrade.skip",
            "build_planner.exhausted",
            "upgrader.timeout",
            "upgrader.exhausted",
            "probe.timeout",
            "probe.exhausted",
        ]);
    } else {
        builder_triggers.extend([
            "upgrade.passed",
            "upgrade.skip",
            "upgrader.timeout",
            "upgrader.exhausted",
            "probe.timeout",
            "probe.exhausted",
        ]);
    }
    builder_triggers.extend([
        "slice.passed",
        "verify.blocked",
        "verify.rejected",
        "builder.timeout",
        "builder.scope_violation",
        "verify_gate.timeout",
        "verify_gate.failed",
        "verify_gate.exhausted",
        "verify_gate.scope_violation",
        "verifier.timeout",
        "verifier.exhausted",
        "verifier.scope_violation",
    ]);
    if par {
        builder_triggers.extend([
            "verdict.timeout",
            "verdict.failed",
            "verdict.exhausted",
            "verdict.scope_violation",
        ]);
    }
    let builder_publishes = if inv {
        "[verify.ready, invariants.dispute, loop.cancel]"
    } else {
        "[verify.ready, loop.cancel]"
    };
    let builder_plan_line = if separate_plan {
        "      Phase 2 — implement `PROMPT.md` cleanly using `plan.build` (one complete milestone slice at a time if multi-milestone). Read `COMPASS.md` only if present.\n"
    } else {
        "      Before editing, list a brief 3-bullet plan in your head/response covering files, seams, and COMPASS limits.\n      Phase 2 — implement `PROMPT.md` cleanly (one complete milestone slice at a time if multi-milestone). Read `COMPASS.md` only if present.\n"
    };
    let builder_inv_lines = if inv {
        "      IMMUTABILITY FENCE: NEVER modify `.ralph-invariants/` (including `_helpers.mjs`), `.ralph/invariants.sha256`, `.ralph/prior-invariants.sha256`, `.ralph/invariant-dispute-count`, or `.ralph/invariant-promotion.json`.\n      1-shot dispute: ONLY if a current-wave assertion is mathematically self-contradictory against `PROMPT.md` (never for ordinary failures or prior `wave*.mjs`), emit `ralph emit \"invariants.dispute\" \"<file:line + repro>\"` once (2nd dispute cancels).\n"
    } else {
        ""
    };
    let builder_desc = match (separate_plan, inv) {
        (true, true) => "Implements PROMPT.md from plan.build without touching locked invariants.",
        (true, false) => "Implements PROMPT.md from plan.build with focused tests.",
        (false, true) => {
            "Implements PROMPT.md directly with inline 3-bullet plan without touching locked invariants."
        }
        (false, false) => "Implements PROMPT.md directly with inline 3-bullet plan and tests.",
    };

    let verifier_and_verdict = if par {
        let inv_note = if inv {
            " (preserving `Compass:` / `Invariants:` summaries)"
        } else {
            " (preserving `Compass:` summary)"
        };
        format!(
            "  verifier:
    name: Parallel Aspect Verifier (Live Board)
    description: Fresh-context read-only aspect verifier sharing findings via ralph swarm post/read.
    triggers: [checks.green, builder.exhausted]
    publishes: [aspect.passed, aspect.slice_passed, aspect.rejected]
    default_publishes: aspect.rejected
    max_activations: 4
    timeout: 240
    concurrency: 2
    token_budget: 300000
    wall_budget_secs: 300
    isolation: read_only
    disallowed_tools: [Edit, Write]
    scratchpad: {{ enabled: false }}
    instructions: |
      Read-only — do NOT edit files or re-run full suites already passed by `verify_gate`.
      Start by running `ralph swarm read` to inspect sibling notes without duplicating probes.
      Follow your assigned `\"aspect\"` and `\"focus\"` (`contract-edge` or `security-compass`). Post discoveries, dead ends, or vetoes with `ralph swarm post --kind <finding|dead_end|veto> --scope <path> --summary \"<concise note>\"`.
      Run 1-2 fast (<30s) read-only probes in scope and clean up temp files/processes.
      Emit `aspect.rejected` (`<command, file:line, repro>`), `aspect.slice_passed`, or `aspect.passed`{inv_note}.
  verdict:
    name: Verifier Aggregator
    description: Zero-token deterministic strict wave-join veto_on_fail aggregator.
    triggers: [aspect.passed, aspect.slice_passed, aspect.rejected]
    publishes: [review.passed, slice.passed, verify.rejected, LOOP_COMPLETE]
    default_publishes: verify.rejected
    max_activations: 6
    timeout: 30
    aggregate:
      mode: veto_on_fail
      cancel_remaining: true
      timeout: 300
    run: [\"ralph\", \"factory\", \"verdict\"]\n"
        )
    } else if inv {
        "  verifier:
    name: Empirical Verifier
    description: Fresh-context read-only verifier running targeted probes and red->green audit.
    triggers: [checks.green, builder.exhausted]
    publishes: [review.passed, slice.passed, verify.rejected, LOOP_COMPLETE]
    default_publishes: verify.rejected
    max_activations: 4
    timeout: 300
    scratchpad: { enabled: false }
    disallowed_tools: [Edit, Write]
    instructions: |
      Read-only — do NOT edit files or re-run full suites already passed by `verify_gate`.
      Inspect `git diff` + untracked files (or `/tmp/factory-verify.sh` in container mode) against `PROMPT.md`. Run 1-2 fast (<30s) live edge/security/persistence probes if runnable; clean up temp files and processes.
      Audit `COMPASS.md` (only if present) for `## Protected Seams`, `## Anti-YAGNI Boundary` / `## Non-Goals Today`, and `## Architectural Principles`: empirically measure every explicit numeric/LOC limit (`wc -l`) and forbidden subsystem/flag/export listed in `COMPASS.md`, and reject via `verify.rejected` if any cap or boundary is exceeded.
      Audit `.ralph/invariant-red-proof.json` (`RED_VERIFIED` or post-dispute `DISPUTE_REVERIFIED_GREEN` with `prior_red_status: \"RED_VERIFIED\"`), SHA-256 match with `.ralph/invariants.sha256`, `.ralph/invariant-promotion.json` (`checks_green: true`, `promotable: false` until gate passes), and real black-box behavior.
      Include the measured figures in `Compass: <pass|reject summary>` (else `Compass: n/a (no COMPASS.md)`) and `Invariants: <sha256/probe summary>` in your emit payload.
      Blocking defect: `ralph emit \"verify.rejected\" \"<command, file:line, repro>\"`.
      More milestones remaining: `ralph emit \"slice.passed\" \"<verified slice + remaining>\"`.
      All complete: emit in exact order — `ralph emit \"review.passed\" \"<summary>\"` then `ralph emit \"LOOP_COMPLETE\" \"<summary>\"`.\n"
            .to_string()
    } else {
        "  verifier:
    name: Empirical Verifier
    description: Fresh-context read-only verifier running targeted end-to-end/security probes.
    triggers: [checks.green, builder.exhausted]
    publishes: [review.passed, slice.passed, verify.rejected, LOOP_COMPLETE]
    default_publishes: verify.rejected
    max_activations: 4
    timeout: 300
    scratchpad: { enabled: false }
    disallowed_tools: [Edit, Write]
    instructions: |
      Read-only — do NOT edit files or re-run full suites already passed by `verify_gate`.
      Inspect `git diff` + untracked files (or `/tmp/factory-verify.sh` in container mode) against `PROMPT.md`. Run 1-2 fast (<30s) live edge/security/persistence probes if runnable; clean up temp files and processes.
      When `COMPASS.md` exists, audit `## Protected Seams`, `## Anti-YAGNI Boundary` / `## Non-Goals Today`, and `## Architectural Principles`: empirically measure every explicit numeric/LOC limit (`wc -l`) and forbidden subsystem/flag/export listed in `COMPASS.md`, reject via `verify.rejected` if any cap or boundary is exceeded, and include the measured figures in `Compass: <pass|reject summary>` (else `Compass: n/a (no COMPASS.md)`).
      Block only on reproducible defects (missed contract, bug, security hole, seam/YAGNI violation, vacuous check, stray file): `ralph emit \"verify.rejected\" \"<command, file:line, repro>\"`.
      More milestones remaining: `ralph emit \"slice.passed\" \"<verified slice + remaining>\"`.
      All complete: emit in exact order — `ralph emit \"review.passed\" \"<summary>\"` then `ralph emit \"LOOP_COMPLETE\" \"<summary>\"`.\n"
            .to_string()
    };

    let guardrails_yaml = FACTORY_GUARDRAILS
        .iter()
        .map(|g| format!("    - \"{g}\""))
        .collect::<Vec<_>>()
        .join("\n");

    format!(
        "\
event_loop:
  prompt_file: PROMPT.md
  starting_event: factory.start
  completion_promise: LOOP_COMPLETE
  cancellation_promise: loop.cancel
  required_events: [review.passed]
  enforce_hat_scope: true
  max_iterations: {max_iterations}
  max_script_runs: {max_script_runs}
  max_runtime_seconds: {max_runtime_seconds}
  max_consecutive_failures: 4
  stall_detection: {{ enabled: true, max_identical_reads: 2, max_no_progress_tool_calls: 8, no_progress_timeout_secs: 120, max_stalls: 2 }}
{swarm_block}core:
  specs_dir: .ralph/specs/
  scratchpad: {{ enabled: false }}
  guardrails:
{guardrails_yaml}
hooks:
  enabled: false
  defaults: {{ max_output_bytes: 65536 }}
gates:
  - event: LOOP_COMPLETE
    blocked: verify.blocked
    requires:
      - command: {gate_cmd}
        timeout: 180
hats:
  probe:
    name: Empirical Probe
    description: Polyglot readiness, hygiene, security, and optional COMPASS.md probe.
    triggers: [factory.start, upgrade.ready]
    publishes: [upgrade.passed, upgrade.needed]
    max_activations: 5
    timeout: 120
    run: {probe_cmd}
  upgrader:
    name: Factory Upgrader
    description: Repairs baseline hygiene, security, and testability before building features.
    triggers: [upgrade.needed, upgrade.rejected, probe.failed, probe.scope_violation, upgrader.scope_violation]
    publishes: [upgrade.ready, upgrade.skip, loop.cancel]
    default_publishes: upgrade.ready
    max_activations: 3
    timeout: 300
    scratchpad: {{ enabled: false }}
    instructions: |
      Phase 1 — fix ONLY the `\"failures\"` listed in the probe JSON payload; stay shallow (no full-repo scans).
      If `COMPASS.md` exists (`\"compass_present\": true`), read it once and keep it untouched; never require or create it.
      On `probe.failed` (or an unrunnable optional probe tool), emit `ralph emit \"upgrade.skip\" \"<reason>\"`.
      In container mode: keep `/app` clean, write executable `/tmp/factory-verify.sh` (>=2 executable lines, non-empty output, exit 0), then emit `upgrade.ready`.
      In codebase mode: fix failing tests at root cause, remove hardcoded secrets/SQLi/unescaped HTML and stray artifacts, ensure `.gitignore` and `<=40`-line `AGENTS.md` (preserve mature tracked `AGENTS.md` >50 lines warned by probe), ensure a real passing test suite (minimal scaffold if greenfield), then emit `ralph emit \"upgrade.ready\" \"<summary>\"`.
      If externally blocked, emit `ralph emit \"loop.cancel\" \"<blocker>\"`.
{planner_hat}{invariant_hats}  builder:
    name: Builder
    description: {builder_desc}
    triggers: [{builder_triggers}]
    publishes: {builder_publishes}
    default_publishes: verify.ready
    max_activations: {builder_max_activations}
    timeout: 720
    scratchpad: {{ enabled: false }}
    instructions: |
{builder_plan_line}      When `COMPASS.md` exists: honor `## Architectural Principles`, preserve `## Protected Seams`, and obey `## Anti-YAGNI Boundary` / `## Non-Goals Today`; empirically check every explicit `COMPASS.md` limit (e.g. `wc -l` for LOC caps, exports/flags check) and trim bloat before emitting `verify.ready`.
{builder_inv_lines}      Recovery: on `builder.timeout`, inspect disk/git and finish remaining gaps without restarting; on `probe`/`upgrader` recovery, inspect workspace directly and build `PROMPT.md`; on `verify_gate`/`verifier` recovery, keep checks fast (<60s); on `*.scope_violation`, clean stray edits and re-emit `verify.ready`.
      Codebase mode: add focused tests (happy path, validation, security/auth, persistence), no skips/suppressions, no secrets, no dynamic SQL interpolation (static `?` params; constant `SELECT ${{UPPER_CONST}}` only), no unescaped HTML. Container mode: keep `/app` spotless and maintain executable `/tmp/factory-verify.sh`.
      Fix every listed defect on `verify.blocked`/`verify.rejected`, verify exit 0, then emit `ralph emit \"verify.ready\" \"<summary + test result>\"` (or `loop.cancel`).
  verify_gate:
    name: Verify Gate
    description: Deterministic readiness, test, hygiene, static-security{inv_gate_desc} gate.
    triggers: [verify.ready]
    publishes: {verify_publishes}
    max_activations: {verify_max_activations}
    timeout: 180
    run: {verify_cmd}
{verifier_and_verdict}",
        builder_triggers = builder_triggers.join(", "),
        inv_gate_desc = if inv { ", and locked-invariant" } else { "" },
    )
}

fn merge_core_with_guardrails(default_core: Value, user_core: Value) -> Value {
    match (default_core, user_core) {
        (Value::Mapping(mut base), Value::Mapping(mut overlay)) => {
            let user_guardrails = map_remove(&mut overlay, "guardrails");
            let default_guardrails = map_remove(&mut base, "guardrails");

            for (k, v) in overlay {
                let merged = if let Some(b) = base.remove(&k) {
                    merge_defaults(b, v)
                } else {
                    v
                };
                base.insert(k, merged);
            }

            let final_guardrails = match (default_guardrails, user_guardrails) {
                (Some(Value::Sequence(defaults)), Some(Value::Sequence(mut user))) => {
                    let existing: HashSet<String> = user
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect();
                    for item in defaults {
                        if let Some(s) = item.as_str()
                            && !existing.contains(s)
                        {
                            user.push(item);
                        }
                    }
                    Some(Value::Sequence(user))
                }
                (_, Some(user)) if !user.is_null() => Some(user),
                (Some(defaults), _) => Some(defaults),
                (None, _) => None,
            };

            if let Some(guardrails) = final_guardrails {
                map_insert(&mut base, "guardrails", guardrails);
            }
            Value::Mapping(base)
        }
        (_, other) => other,
    }
}

fn merge_defaults(base: Value, overlay: Value) -> Value {
    match (base, overlay) {
        (Value::Mapping(mut base_map), Value::Mapping(overlay_map)) => {
            for (key, overlay_value) in overlay_map {
                let merged_value = if let Some(base_value) = base_map.remove(&key) {
                    merge_defaults(base_value, overlay_value)
                } else {
                    overlay_value
                };
                base_map.insert(key, merged_value);
            }
            Value::Mapping(base_map)
        }
        (_, overlay) => overlay,
    }
}

fn map_get<'a>(map: &'a Mapping, key: &str) -> Option<&'a Value> {
    map.get(Value::String(key.to_string()))
}

fn map_remove(map: &mut Mapping, key: &str) -> Option<Value> {
    map.remove(Value::String(key.to_string()))
}

fn map_insert(map: &mut Mapping, key: &str, value: Value) {
    map.insert(Value::String(key.to_string()), value);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::HatRegistry;

    #[test]
    fn expands_all_factory_combinations_with_zero_warnings_and_full_routing() {
        let cases = [
            (false, false, "inline", 5),
            (true, false, "inline", 8),
            (false, true, "inline", 6),
            (true, true, "inline", 9),
            (false, false, "separate", 6),
            (true, false, "separate", 9),
            (false, true, "separate", 7),
            (true, true, "separate", 10),
        ];

        for (inv, par, planning, expected_hats) in cases {
            let yaml = format!(
                "\
factory:
  invariants: {inv}
  parallel_verify: {par}
  planning: {planning}
cli:
  backend: agy
  prompt_mode: arg
  args: [--disable-slash-commands, --model, gemini-4-neon-high]
"
            );
            let mut config = RalphConfig::parse_yaml(&yaml).expect("parse sugar YAML");
            config.normalize();
            let warnings = config.validate().expect("validate expanded YAML");
            assert!(
                warnings.is_empty(),
                "expected 0 warnings for ({inv}, {par}, {planning}), got {warnings:?}"
            );
            assert_eq!(
                config.hats.len(),
                expected_hats,
                "({inv}, {par}, {planning})"
            );
            assert_eq!(config.gates.len(), 1);
            assert_eq!(config.gates[0].event, "LOOP_COMPLETE");
            assert_eq!(config.cli.backend, "agy");
            assert_eq!(
                config.cli.args,
                vec!["--disable-slash-commands", "--model", "gemini-4-neon-high"]
            );
            assert!(!config.core.scratchpad.enabled);
            assert_eq!(config.core.guardrails.len(), FACTORY_GUARDRAILS.len());
            assert_eq!(
                config.hats.contains_key("build_planner"),
                planning == "separate"
            );
            assert_eq!(config.hats.contains_key("invariant_author"), inv);
            assert_eq!(config.hats.contains_key("verdict"), par);

            let registry = HatRegistry::from_config(&config);
            for (hat_id, hat) in &config.hats {
                for trig in &hat.triggers {
                    assert!(
                        !trig.contains('*'),
                        "hat {hat_id} has catch-all trigger {trig} for ({inv}, {par}, {planning})"
                    );
                }
                for suffix in ["timeout", "exhausted", "scope_violation"] {
                    let topic = format!("{hat_id}.{suffix}");
                    let target = registry.find_by_trigger(&topic).map(|id| id.as_str());
                    assert!(
                        target.is_some() && target != Some("ralph"),
                        "unrouted synthetic {topic} for ({inv}, {par}, {planning}): {target:?}"
                    );
                }
                if hat.run.is_some() {
                    let topic = format!("{hat_id}.failed");
                    let target = registry.find_by_trigger(&topic).map(|id| id.as_str());
                    assert!(
                        target.is_some() && target != Some("ralph"),
                        "unrouted script failure {topic} for ({inv}, {par}, {planning}): {target:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn preserves_user_cli_guardrails_event_loop_and_custom_gates() {
        let yaml = r#"
factory:
  invariants: true
  parallel_verify: false
  planning: inline
  max_workers: 4
cli:
  backend: agy
  prompt_mode: arg
  args: [--disable-slash-commands, --model, gemini-4-neon-high]
event_loop:
  prompt_file: CUSTOM.md
  max_iterations: 42
core:
  guardrails:
    - "Never drop production tables."
    - "Fix root causes; never weaken tests, add skips/suppressions, hardcode secrets, or leave stray files."
gates:
  - event: LOOP_COMPLETE
    blocked: custom.blocked
    requires:
      - command: ["true"]
        timeout: 10
"#;
        let mut config = RalphConfig::parse_yaml(yaml).expect("parse");
        config.normalize();
        config.validate().expect("validate");

        assert_eq!(config.cli.backend, "agy");
        assert_eq!(config.event_loop.prompt_file, "CUSTOM.md");
        assert_eq!(config.event_loop.max_iterations, 42);
        assert_eq!(config.event_loop.swarm.max_parallel_workers, 4);
        assert_eq!(config.core.guardrails[0], "Never drop production tables.");
        assert_eq!(
            config.core.guardrails[1],
            "Fix root causes; never weaken tests, add skips/suppressions, hardcode secrets, or leave stray files."
        );
        // Missing factory guardrails appended cleanly without duplicating existing one.
        assert_eq!(config.core.guardrails.len(), 4);
        assert_eq!(config.gates.len(), 1);
        assert_eq!(config.gates[0].blocked.as_deref(), Some("custom.blocked"));
    }

    #[test]
    fn rejects_zero_max_workers_and_unknown_factory_fields() {
        let zero = "factory:\n  max_workers: 0\n";
        assert!(RalphConfig::parse_yaml(zero).is_err());

        let unknown = "factory:\n  bogus: true\n";
        assert!(RalphConfig::parse_yaml(unknown).is_err());
    }
}
