//! Letta-inspired live message board backed by `flock()`-protected `.ralph/swarm-trails.jsonl`.
//!
//! Zero-LLM-overhead CLI commands (`ralph swarm post` and `ralph swarm read`)
//! so parallel workers can share concise, TTL-expiring, 8-byte SHA-256
//! deduplicated discoveries, dead ends, claims, and vetoes mid-run.

use anyhow::Result;
use chrono::{DateTime, Utc};
use clap::{Args, Subcommand, ValueEnum};
use ralph_core::{DeduplicatedFinding, SwarmTrailStore, TrailKind};
use std::path::Path;

const DEFAULT_TTL_SECS: u64 = 600;
const DEFAULT_READ_LIMIT: usize = 20;

/// Arguments for `ralph swarm`.
#[derive(Args, Debug)]
pub(crate) struct SwarmArgs {
    #[command(subcommand)]
    pub(crate) command: SwarmCommand,
}

/// Subcommands under `ralph swarm`.
#[derive(Subcommand, Debug)]
pub(crate) enum SwarmCommand {
    /// Post a concise TTL-expiring note to the live swarm message board.
    Post(SwarmPostArgs),

    /// Read the compact, TTL-filtered, SHA-256 deduplicated swarm message board.
    Read(SwarmReadArgs),
}

/// Message board entry kinds exposed to CLI callers and parallel workers.
#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BoardKind {
    Finding,
    DeadEnd,
    Claim,
    Veto,
}

impl From<BoardKind> for TrailKind {
    fn from(value: BoardKind) -> Self {
        match value {
            BoardKind::Finding => TrailKind::Finding,
            BoardKind::DeadEnd => TrailKind::DeadEnd,
            BoardKind::Claim => TrailKind::Claim,
            BoardKind::Veto => TrailKind::Veto,
        }
    }
}

/// Arguments for `ralph swarm post`.
#[derive(Args, Debug)]
pub(crate) struct SwarmPostArgs {
    /// Kind of note (`finding`, `dead_end`, `claim`, `veto`).
    #[arg(long, value_enum)]
    pub(crate) kind: BoardKind,

    /// File path, module seam, or topic scope (e.g. `src/store.mjs:42`).
    #[arg(long)]
    pub(crate) scope: String,

    /// Concise summary note for sibling workers.
    #[arg(long)]
    pub(crate) summary: String,

    /// Expiration TTL in seconds (default: 600).
    #[arg(long, default_value_t = DEFAULT_TTL_SECS)]
    pub(crate) ttl: u64,

    /// Wave ID tag (defaults to `$RALPH_WAVE_ID`, else `global`).
    #[arg(long)]
    pub(crate) wave: Option<String>,

    /// Worker index tag (defaults to `$RALPH_WAVE_INDEX`, else `0`).
    #[arg(long)]
    pub(crate) worker: Option<u32>,
}

/// Arguments for `ralph swarm read`.
#[derive(Args, Debug)]
pub(crate) struct SwarmReadArgs {
    /// Optional wave ID filter.
    #[arg(long)]
    pub(crate) wave: Option<String>,

    /// Maximum number of deduplicated entries to print (default: 20).
    #[arg(long, default_value_t = DEFAULT_READ_LIMIT)]
    pub(crate) limit: usize,
}

pub(crate) fn execute(args: SwarmArgs) -> Result<()> {
    let cwd = std::env::current_dir()?;
    execute_at(&cwd, args)
}

pub(crate) fn execute_at(workspace_root: &Path, args: SwarmArgs) -> Result<()> {
    let store = SwarmTrailStore::new(workspace_root);
    match args.command {
        SwarmCommand::Post(post) => {
            let wave = post
                .wave
                .or_else(|| {
                    std::env::var("RALPH_WAVE_ID")
                        .ok()
                        .filter(|s| !s.trim().is_empty())
                })
                .unwrap_or_else(|| "global".to_string());
            let worker = post.worker.unwrap_or_else(|| {
                std::env::var("RALPH_WAVE_INDEX")
                    .ok()
                    .and_then(|s| s.trim().parse::<u32>().ok())
                    .unwrap_or(0)
            });
            let rec = post_note(
                &store,
                &wave,
                worker,
                post.kind.into(),
                &post.scope,
                &post.summary,
                post.ttl,
            )?;
            println!(
                "posted [{}] {} ({}) wave={} worker={} ttl={}s",
                rec.kind.label(),
                rec.scope,
                rec.fingerprint,
                rec.wave,
                rec.worker,
                rec.ttl_secs
            );
            Ok(())
        }
        SwarmCommand::Read(read) => {
            let output = format_board(&store, read.wave.as_deref(), read.limit, Utc::now())?;
            print!("{output}");
            Ok(())
        }
    }
}

pub(crate) fn post_note(
    store: &SwarmTrailStore,
    wave: &str,
    worker: u32,
    kind: TrailKind,
    scope: &str,
    summary: &str,
    ttl_secs: u64,
) -> Result<ralph_core::TrailRecord> {
    let scope = scope.trim();
    let summary = summary.trim();
    anyhow::ensure!(!scope.is_empty(), "--scope must not be empty");
    anyhow::ensure!(!summary.is_empty(), "--summary must not be empty");
    anyhow::ensure!(ttl_secs > 0, "--ttl must be greater than 0");
    Ok(store.record(wave, worker, kind, scope, ttl_secs, Some(summary))?)
}

pub(crate) fn format_board(
    store: &SwarmTrailStore,
    wave: Option<&str>,
    limit: usize,
    now: DateTime<Utc>,
) -> Result<String> {
    if limit == 0 {
        return Ok(String::new());
    }
    let mut entries: Vec<DeduplicatedFinding> = store.deduplicated_findings(wave, now)?;
    if entries.is_empty() {
        return Ok("(empty board)\n".to_string());
    }
    if entries.len() > limit {
        let drop_count = entries.len() - limit;
        entries.drain(0..drop_count);
    }
    let mut out = String::new();
    for entry in entries {
        let workers = entry
            .seen_by
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let summary = entry.summary.as_deref().unwrap_or("");
        out.push_str(&format!(
            "[{}] {} ({}) seen_by={}[{}] {}\n",
            entry.kind.label(),
            entry.scope,
            entry.fingerprint,
            entry.seen_by.len(),
            workers,
            summary
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration as ChronoDuration;
    use ralph_core::{TrailRecord, compute_trail_fingerprint};
    use tempfile::TempDir;

    #[test]
    fn post_and_read_dedup_across_workers_and_filter_ttl() {
        let tmp = TempDir::new().unwrap();
        let store = SwarmTrailStore::new(tmp.path());

        let old = TrailRecord {
            ts: Utc::now() - ChronoDuration::seconds(120),
            wave: "w-1".into(),
            worker: 0,
            kind: TrailKind::Finding,
            scope: "old.mjs".into(),
            ttl_secs: 30,
            fingerprint: compute_trail_fingerprint(TrailKind::Finding, "old.mjs", "stale"),
            summary: Some("stale".into()),
        };
        store.append(&old).unwrap();

        post_note(
            &store,
            "w-1",
            0,
            TrailKind::DeadEnd,
            "src/store.mjs:40",
            "Repro with empty db returned ok",
            600,
        )
        .unwrap();
        post_note(
            &store,
            "w-1",
            1,
            TrailKind::DeadEnd,
            "SRC/store.mjs:40",
            "repro  with empty db returned ok",
            600,
        )
        .unwrap();
        post_note(
            &store,
            "w-1",
            1,
            TrailKind::Veto,
            "COMPASS.md",
            "src LOC 362 > 350 cap",
            600,
        )
        .unwrap();
        post_note(
            &store,
            "w-other",
            0,
            TrailKind::Claim,
            "other.mjs",
            "checking other wave",
            600,
        )
        .unwrap();

        let board = format_board(&store, Some("w-1"), 20, Utc::now()).unwrap();
        assert!(!board.contains("old.mjs"), "expired entry must evaporate");
        assert!(
            !board.contains("other.mjs"),
            "wave filter must exclude w-other"
        );
        assert!(board.contains("[dead_end] src/store.mjs:40"));
        assert!(board.contains("seen_by=2[0,1]"));
        assert!(board.contains("[veto] COMPASS.md"));

        let limited = format_board(&store, Some("w-1"), 1, Utc::now()).unwrap();
        assert_eq!(limited.lines().count(), 1);
        assert!(limited.contains("[veto] COMPASS.md"));
    }

    #[test]
    fn empty_board_and_validation() {
        let tmp = TempDir::new().unwrap();
        let store = SwarmTrailStore::new(tmp.path());
        assert_eq!(
            format_board(&store, None, 10, Utc::now()).unwrap(),
            "(empty board)\n"
        );
        assert!(post_note(&store, "w-1", 0, TrailKind::Finding, "", "note", 60).is_err());
        assert!(post_note(&store, "w-1", 0, TrailKind::Finding, "a.rs", "", 60).is_err());
        assert!(post_note(&store, "w-1", 0, TrailKind::Finding, "a.rs", "note", 0).is_err());
    }
}
