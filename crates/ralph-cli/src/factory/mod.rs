//! Native Rust implementation of the Software Factory v2.5 CLI subcommands.
//!
//! Moves all deterministic probe, verify, final gate, red-gate, dispute-gate,
//! and scaffolding logic out of inline YAML bash/Python heredocs into compiled,
//! unit-tested Rust with zero Python dependency for non-Python repositories.

mod checks;
mod detect;
mod init;
mod invariants;
#[cfg(test)]
mod tests;
mod verdict;

use crate::ColorMode;
use crate::EmitArgs;
use crate::WaveEventMeta;
use crate::emit_command_with_root;
use crate::emit_event_with_wave;
use anyhow::Result;
use clap::{Args, Subcommand};
use std::path::{Path, PathBuf};

/// Arguments for `ralph factory`.
#[derive(Args, Debug)]
pub(crate) struct FactoryArgs {
    #[command(subcommand)]
    pub(crate) command: FactoryCommand,
}

/// Subcommands under `ralph factory`.
#[derive(Subcommand, Debug)]
pub(crate) enum FactoryCommand {
    /// Run polyglot workspace readiness, hygiene, security, and optional COMPASS.md probe.
    Probe(InvariantsFlagArgs),

    /// Run deterministic pre-review verification (tests, hygiene, security, optional invariants).
    Verify(VerifyArgs),

    /// Run final LOOP_COMPLETE gate (shares verification core with `verify`; promotes invariant lock).
    Gate(InvariantsFlagArgs),

    /// Deterministic zero-token aggregator for parallel aspect verifier results.
    Verdict,

    /// Manage pre-build black-box invariant verifier gates.
    Invariants(InvariantsArgs),

    /// Scaffold a concise COMPASS.md (<=30 lines) and clean ralph.yml.
    Init(FactoryInitArgs),
}

/// Flags for `ralph factory verify`.
#[derive(Args, Debug, Default)]
pub(crate) struct VerifyArgs {
    /// Enforce SHA-256-locked `.ralph-invariants/*.mjs` integrity, execution, and promotion state.
    #[arg(long)]
    pub(crate) invariants: bool,

    /// On green checks, emit 2 parallel aspect wave events (`contract-edge` and `security-compass`).
    #[arg(long)]
    pub(crate) fanout_aspects: bool,

    /// Side-effect-free check mode: skip event emission and exit non-zero unless checks are green.
    #[arg(long)]
    pub(crate) exit_code: bool,
}

/// Shared `--invariants` flag for `verify` and `gate`.
#[derive(Args, Debug, Default)]
pub(crate) struct InvariantsFlagArgs {
    /// Enforce SHA-256-locked `.ralph-invariants/*.mjs` integrity, execution, and promotion state.
    #[arg(long)]
    pub(crate) invariants: bool,
}

/// Arguments for `ralph factory invariants`.
#[derive(Args, Debug)]
pub(crate) struct InvariantsArgs {
    #[command(subcommand)]
    pub(crate) command: InvariantsCommand,
}

/// Subcommands under `ralph factory invariants`.
#[derive(Subcommand, Debug)]
pub(crate) enum InvariantsCommand {
    /// Run pre-build red-before-green validation and write `.ralph/invariants.sha256`.
    RedGate,

    /// Run 1-shot `invariants.dispute` escape-hatch gate (max 1 dispute per wave).
    DisputeGate,

    /// Materialize or verify read-only `.ralph-invariants/_helpers.mjs`.
    Helpers,
}

/// Arguments for `ralph factory init`.
#[derive(Args, Debug, Default)]
pub(crate) struct FactoryInitArgs {
    /// Enable pre-build black-box invariant verifier gates (`factory.invariants: true`).
    #[arg(long)]
    pub(crate) with_invariants: bool,

    /// Enable 2x parallel read-only aspect verifiers + Live Board + veto_on_fail (`factory.parallel_verify: true`).
    #[arg(long)]
    pub(crate) parallel_verify: bool,

    /// Overwrite existing `COMPASS.md` and `ralph.yml`.
    #[arg(long)]
    pub(crate) force: bool,
}

/// Dispatches `ralph factory ...` subcommands.
pub(crate) fn execute(args: FactoryArgs, color_mode: ColorMode) -> Result<()> {
    let cwd = std::env::current_dir()?;
    let mode_override = std::env::var("RALPH_FACTORY_MODE").ok();
    let verify_script_override = std::env::var("RALPH_FACTORY_VERIFY_SCRIPT").ok();
    let trigger_payload = std::env::var("RALPH_TRIGGER_PAYLOAD").unwrap_or_default();
    let eval_wave = std::env::var("RALPH_EVAL_WAVE")
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(1);

    match args.command {
        FactoryCommand::Probe(flags) => {
            let result = checks::run_probe(
                &cwd,
                mode_override.as_deref(),
                verify_script_override.as_deref(),
                flags.invariants,
            );
            let json = serde_json::to_string(&result.report)?;
            println!("{json}");
            emit_event(color_mode, &cwd, result.event_topic, &json)?;
            Ok(())
        }
        FactoryCommand::Verify(flags) => {
            let result = checks::run_verify(
                &cwd,
                mode_override.as_deref(),
                verify_script_override.as_deref(),
                flags.invariants,
            );
            let json = serde_json::to_string(&result.report)?;
            println!("{json}");
            if flags.exit_code {
                if result.event_topic != "checks.green" {
                    anyhow::bail!(
                        "verify failed ({}: {})",
                        result.event_topic,
                        result.report.status
                    );
                }
                return Ok(());
            }
            if flags.fanout_aspects && result.event_topic == "checks.green" {
                let payloads =
                    verdict::build_aspect_wave_payloads(&result.report, flags.invariants);
                let wave_total = payloads.len() as u32;
                let wave_id = format!(
                    "w-verify-{}-{}",
                    chrono::Utc::now().timestamp_millis(),
                    std::process::id()
                );
                for (idx, (_aspect, payload)) in payloads.into_iter().enumerate() {
                    let meta = WaveEventMeta {
                        id: wave_id.clone(),
                        index: idx as u32,
                        total: wave_total,
                    };
                    emit_wave_event(color_mode, &cwd, result.event_topic, &payload, &meta)?;
                }
            } else {
                emit_event(color_mode, &cwd, result.event_topic, &json)?;
            }
            Ok(())
        }
        FactoryCommand::Verdict => {
            let triggers = verdict::load_triggers_from_env();
            let decision = verdict::evaluate_verdict(&triggers);
            let summary = serde_json::json!({
                "status": decision.status,
                "triggers": triggers.len(),
                "emitted": decision.events.iter().map(|(t, _)| *t).collect::<Vec<_>>(),
            });
            println!("{summary}");
            for (topic, payload) in decision.events {
                emit_event(color_mode, &cwd, topic, &payload)?;
            }
            Ok(())
        }
        FactoryCommand::Gate(flags) => {
            let outcome = checks::run_gate(
                &cwd,
                mode_override.as_deref(),
                verify_script_override.as_deref(),
                flags.invariants,
            );
            match outcome {
                Ok(summary) => {
                    for warning in &summary.warnings {
                        eprintln!("GATE WARN: {warning}");
                    }
                    println!("{}", summary.message);
                    Ok(())
                }
                Err(err) => {
                    eprintln!("GATE FAIL ({} issue(s)):", err.failures.len());
                    for failure in &err.failures {
                        eprintln!(" - {failure}");
                    }
                    anyhow::bail!("{}", err.summary)
                }
            }
        }
        FactoryCommand::Invariants(inv) => match inv.command {
            InvariantsCommand::RedGate => {
                let result = invariants::run_red_gate(&cwd, eval_wave);
                let json = serde_json::to_string(&result.payload)?;
                println!("{json}");
                emit_event(color_mode, &cwd, result.event_topic, &json)?;
                Ok(())
            }
            InvariantsCommand::DisputeGate => {
                let result = invariants::run_dispute_gate(&cwd, &trigger_payload);
                let json = serde_json::to_string(&result.payload)?;
                println!("{json}");
                emit_event(color_mode, &cwd, result.event_topic, &json)?;
                Ok(())
            }
            InvariantsCommand::Helpers => {
                let sha256 = invariants::ensure_node_helpers(&cwd).map_err(anyhow::Error::msg)?;
                let json = serde_json::json!({
                    "path": invariants::INV_HELPERS_REL,
                    "sha256": sha256,
                });
                println!("{json}");
                Ok(())
            }
        },
        FactoryCommand::Init(init_args) => {
            let outcome = init::scaffold_factory(
                &cwd,
                init_args.with_invariants,
                init_args.parallel_verify,
                init_args.force,
            )?;
            let use_colors = color_mode.should_use_colors();
            crate::print_success(
                use_colors,
                format_args!(
                    "Scaffolded COMPASS.md ({} lines) and ralph.yml ({} lines, {})",
                    outcome.compass_lines, outcome.config_lines, outcome.preset_name
                ),
            );
            println!("Next: edit COMPASS.md and PROMPT.md, then run:");
            println!("  ralph run -c ralph.yml");
            println!(
                "Inspect compiled hats: ralph hats list -c ralph.yml && ralph hats validate -i -c ralph.yml"
            );
            Ok(())
        }
    }
}

fn emit_event(color_mode: ColorMode, root: &Path, topic: &str, payload: &str) -> Result<()> {
    let events_override = std::env::var("RALPH_EVENTS_FILE")
        .ok()
        .filter(|p| !p.is_empty())
        .map(PathBuf::from);
    let root_buf = root.to_path_buf();
    let args = EmitArgs {
        topic: topic.to_string(),
        payload: payload.to_string(),
        json: false,
        ts: None,
        file: PathBuf::from(".ralph/events.jsonl"),
    };
    emit_command_with_root(color_mode, args, Some(&root_buf), events_override)
}

fn emit_wave_event(
    color_mode: ColorMode,
    root: &Path,
    topic: &str,
    payload: &str,
    wave_meta: &WaveEventMeta,
) -> Result<()> {
    let events_override = std::env::var("RALPH_EVENTS_FILE")
        .ok()
        .filter(|p| !p.is_empty())
        .map(PathBuf::from);
    let root_buf = root.to_path_buf();
    let args = EmitArgs {
        topic: topic.to_string(),
        payload: payload.to_string(),
        json: false,
        ts: None,
        file: PathBuf::from(".ralph/events.jsonl"),
    };
    emit_event_with_wave(
        color_mode,
        args,
        Some(&root_buf),
        events_override,
        Some(wave_meta),
    )
}
