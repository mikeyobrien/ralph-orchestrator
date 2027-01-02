//! Append-only stigmergic blackboard for bounded swarm coordination.
//!
//! Records live in `.ralph/swarm-trails.jsonl` guarded by `flock()` via
//! [`crate::file_lock::FileLock`]. There are no continuous pheromone weights —
//! only typed records, integer `ttl_secs` evaporation, synchronous `release`
//! entries when a worker is pruned/killed, and 8-byte SHA-256 fingerprints for
//! duplicate-finding suppression (*AgentEcho*).

use crate::file_lock::FileLock;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

/// Typed record kind stored in `.ralph/swarm-trails.jsonl`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrailKind {
    /// Active claim/lease held by a running worker on a scope.
    Lease,
    /// Explicit release of an active lease (on completion, stall kill, or cancel).
    Release,
    /// Non-blocking observation or finding emitted by a worker.
    Finding,
    /// Explicitly ruled-out approach or dead end so peers skip duplicating it.
    DeadEnd,
    /// Advisory scope claim posted by a parallel worker to coordinate effort.
    Claim,
    /// Cross-inhibition veto/rejection emitted by a verifier worker.
    Veto,
    /// Deterministic gate verification pass emitted by a worker.
    Verified,
}

impl TrailKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Lease => "lease",
            Self::Release => "release",
            Self::Finding => "finding",
            Self::DeadEnd => "dead_end",
            Self::Claim => "claim",
            Self::Veto => "veto",
            Self::Verified => "verified",
        }
    }
}

impl TrailKind {
    /// Human-readable kind string used on the live message board.
    pub fn label(self) -> &'static str {
        self.as_str()
    }
}

/// One JSONL record in `.ralph/swarm-trails.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrailRecord {
    /// Creation timestamp (UTC).
    pub ts: DateTime<Utc>,
    /// Wave or parallel-batch identifier.
    pub wave: String,
    /// Worker index within the wave or batch.
    pub worker: u32,
    /// Typed trail kind.
    pub kind: TrailKind,
    /// Canonical scope (path, glob, topic, or worktree label).
    pub scope: String,
    /// Integer evaporation TTL in seconds.
    pub ttl_secs: u64,
    /// First 8 bytes (16 lowercase hex chars) of SHA-256 over normalized
    /// `(kind, scope, summary_key)`.
    pub fingerprint: String,
    /// Optional concise summary text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

impl TrailRecord {
    /// Returns true if `now` is past `self.ts + self.ttl_secs`.
    pub fn is_expired(&self, now: DateTime<Utc>) -> bool {
        let ttl = i64::try_from(self.ttl_secs).unwrap_or(i64::MAX);
        let Some(delta) = ChronoDuration::try_seconds(ttl) else {
            return false;
        };
        let Some(expires_at) = self.ts.checked_add_signed(delta) else {
            return false;
        };
        now > expires_at
    }
}

/// Active finding/veto/verified record deduplicated by 8-byte fingerprint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeduplicatedFinding {
    /// Shared 16-hex-char SHA-256 prefix.
    pub fingerprint: String,
    /// Record kind (`finding`, `veto`, or `verified`).
    pub kind: TrailKind,
    /// Canonical scope from the first record with this fingerprint.
    pub scope: String,
    /// Summary from the first record with this fingerprint.
    pub summary: Option<String>,
    /// Sorted, deduplicated worker indices that observed this finding.
    pub seen_by: Vec<u32>,
}

/// Normalize text for deterministic fingerprint generation.
fn normalize_key(input: &str) -> String {
    input
        .trim()
        .to_ascii_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Compute the 8-byte (16 lowercase hex chars) SHA-256 fingerprint for a trail
/// record over normalized `(kind, scope, summary_key)`.
pub fn compute_trail_fingerprint(kind: TrailKind, scope: &str, summary_key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(kind.as_str().as_bytes());
    hasher.update([0u8]);
    hasher.update(normalize_key(scope).as_bytes());
    hasher.update([0u8]);
    hasher.update(normalize_key(summary_key).as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// `flock()`-protected append-only store for `.ralph/swarm-trails.jsonl`.
#[derive(Debug, Clone)]
pub struct SwarmTrailStore {
    path: PathBuf,
}

impl SwarmTrailStore {
    /// Relative path to the swarm trail JSONL file inside a workspace.
    pub const TRAIL_FILE: &'static str = ".ralph/swarm-trails.jsonl";

    /// Create a store rooted at `workspace_root/.ralph/swarm-trails.jsonl`.
    pub fn new(workspace_root: impl AsRef<Path>) -> Self {
        Self {
            path: workspace_root.as_ref().join(Self::TRAIL_FILE),
        }
    }

    /// Create a store pointing at an explicit JSONL file path.
    pub fn at_path(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Path to the backing JSONL file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Construct and append a typed trail record under an exclusive `flock()`.
    pub fn record(
        &self,
        wave: &str,
        worker: u32,
        kind: TrailKind,
        scope: &str,
        ttl_secs: u64,
        summary: Option<&str>,
    ) -> io::Result<TrailRecord> {
        let record = TrailRecord {
            ts: Utc::now(),
            wave: wave.to_string(),
            worker,
            kind,
            scope: scope.to_string(),
            ttl_secs,
            fingerprint: compute_trail_fingerprint(kind, scope, summary.unwrap_or("")),
            summary: summary.map(str::to_string),
        };
        self.append(&record)?;
        Ok(record)
    }

    /// Append a pre-built trail record under an exclusive `flock()`.
    pub fn append(&self, record: &TrailRecord) -> io::Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let lock = FileLock::new(&self.path)?;
        let _guard = lock.exclusive()?;
        Self::append_locked(&self.path, record)
    }

    fn append_locked(path: &Path, record: &TrailRecord) -> io::Result<()> {
        let mut line = serde_json::to_string(record).map_err(io::Error::other)?;
        line.push('\n');
        let mut file = OpenOptions::new().create(true).append(true).open(path)?;
        file.write_all(line.as_bytes())
    }

    fn read_all_locked(path: &Path) -> io::Result<Vec<TrailRecord>> {
        if !path.exists() {
            return Ok(Vec::new());
        }
        let file = fs::File::open(path)?;
        let reader = BufReader::new(file);
        let mut records = Vec::new();
        for line in reader.lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            if let Ok(record) = serde_json::from_str::<TrailRecord>(&line) {
                records.push(record);
            }
        }
        Ok(records)
    }

    /// Read all unexpired records as of `now` under a shared `flock()`.
    pub fn active_records(&self, now: DateTime<Utc>) -> io::Result<Vec<TrailRecord>> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        let lock = FileLock::new(&self.path)?;
        let _guard = lock.shared()?;
        Ok(Self::read_all_locked(&self.path)?
            .into_iter()
            .filter(|r| !r.is_expired(now))
            .collect())
    }

    /// Compute active (unexpired, unreleased) leases as of `now`.
    pub fn active_leases(&self, now: DateTime<Utc>) -> io::Result<Vec<TrailRecord>> {
        let records = self.active_records(now)?;
        Ok(compute_active_leases(&records))
    }

    /// Synchronously append `release` entries for all currently active leases
    /// held by `(wave, worker)`. Returns the number of leases released.
    pub fn release_worker_leases(
        &self,
        wave: &str,
        worker: u32,
        ttl_secs: u64,
    ) -> io::Result<usize> {
        if !self.path.exists() {
            return Ok(0);
        }
        let lock = FileLock::new(&self.path)?;
        let _guard = lock.exclusive()?;
        let now = Utc::now();
        let active: Vec<TrailRecord> = Self::read_all_locked(&self.path)?
            .into_iter()
            .filter(|r| !r.is_expired(now))
            .collect();
        let leases = compute_active_leases(&active);
        let to_release: Vec<TrailRecord> = leases
            .into_iter()
            .filter(|r| r.wave == wave && r.worker == worker)
            .collect();

        let count = to_release.len();
        for lease in to_release {
            let release = TrailRecord {
                ts: now,
                wave: wave.to_string(),
                worker,
                kind: TrailKind::Release,
                scope: lease.scope.clone(),
                ttl_secs,
                fingerprint: lease.fingerprint,
                summary: Some("released".to_string()),
            };
            Self::append_locked(&self.path, &release)?;
        }
        Ok(count)
    }

    /// Return active `finding`, `veto`, and `verified` entries deduplicated by
    /// 8-byte fingerprint, optionally filtered to one wave ID.
    pub fn deduplicated_findings(
        &self,
        wave: Option<&str>,
        now: DateTime<Utc>,
    ) -> io::Result<Vec<DeduplicatedFinding>> {
        let records = self.active_records(now)?;
        Ok(deduplicate_findings(&records, wave))
    }

    /// Format deduplicated active findings as compact markdown for aggregator context.
    pub fn format_deduplicated_context(
        &self,
        wave: Option<&str>,
        now: DateTime<Utc>,
    ) -> io::Result<String> {
        let findings = self.deduplicated_findings(wave, now)?;
        if findings.is_empty() {
            return Ok(String::new());
        }
        let mut out = String::from("## Swarm Trail Findings (Deduplicated)\n");
        for f in findings {
            let seen = f
                .seen_by
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            let summary = f.summary.as_deref().unwrap_or("");
            out.push_str(&format!(
                "- [{}] `{}` ({}) {} (seen_by: [{}])\n",
                f.kind.as_str(),
                f.scope,
                f.fingerprint,
                summary,
                seen
            ));
        }
        Ok(out)
    }
}

fn compute_active_leases(records: &[TrailRecord]) -> Vec<TrailRecord> {
    let mut latest: HashMap<(String, u32, String), (usize, TrailRecord)> = HashMap::new();
    for (idx, record) in records.iter().enumerate() {
        let key = (record.wave.clone(), record.worker, record.scope.clone());
        match record.kind {
            TrailKind::Lease => {
                latest.insert(key, (idx, record.clone()));
            }
            TrailKind::Release => {
                latest.remove(&key);
            }
            TrailKind::Finding
            | TrailKind::DeadEnd
            | TrailKind::Claim
            | TrailKind::Veto
            | TrailKind::Verified => {}
        }
    }
    let mut leases: Vec<(usize, TrailRecord)> = latest.into_values().collect();
    leases.sort_by_key(|(idx, _)| *idx);
    leases.into_iter().map(|(_, r)| r).collect()
}

/// Collapse duplicate `Finding`/`DeadEnd`/`Claim`/`Veto`/`Verified` entries
/// sharing the same 8-byte fingerprint into one entry carrying sorted `seen_by`
/// worker IDs.
pub fn deduplicate_findings(
    records: &[TrailRecord],
    wave: Option<&str>,
) -> Vec<DeduplicatedFinding> {
    let mut order: Vec<String> = Vec::new();
    let mut by_fp: HashMap<String, (DeduplicatedFinding, HashSet<u32>)> = HashMap::new();

    for record in records {
        if !matches!(
            record.kind,
            TrailKind::Finding
                | TrailKind::DeadEnd
                | TrailKind::Claim
                | TrailKind::Veto
                | TrailKind::Verified
        ) {
            continue;
        }
        if let Some(target_wave) = wave
            && record.wave != target_wave
        {
            continue;
        }
        if let Some((_, seen)) = by_fp.get_mut(&record.fingerprint) {
            seen.insert(record.worker);
        } else {
            let mut seen = HashSet::new();
            seen.insert(record.worker);
            order.push(record.fingerprint.clone());
            by_fp.insert(
                record.fingerprint.clone(),
                (
                    DeduplicatedFinding {
                        fingerprint: record.fingerprint.clone(),
                        kind: record.kind,
                        scope: record.scope.clone(),
                        summary: record.summary.clone(),
                        seen_by: Vec::new(),
                    },
                    seen,
                ),
            );
        }
    }

    order
        .into_iter()
        .filter_map(|fp| {
            by_fp.remove(&fp).map(|(mut entry, seen)| {
                let mut workers: Vec<u32> = seen.into_iter().collect();
                workers.sort_unstable();
                entry.seen_by = workers;
                entry
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_fingerprint_is_16_hex_chars_and_normalized() {
        let fp1 = compute_trail_fingerprint(
            TrailKind::Finding,
            "  SRC/Store.MJS:64 ",
            "SQLITE_BUSY  on   write",
        );
        let fp2 = compute_trail_fingerprint(
            TrailKind::Finding,
            "src/store.mjs:64",
            "sqlite_busy on write",
        );
        assert_eq!(fp1.len(), 16);
        assert!(fp1.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(fp1, fp2);

        let fp3 =
            compute_trail_fingerprint(TrailKind::Veto, "src/store.mjs:64", "sqlite_busy on write");
        assert_ne!(fp1, fp3);
    }

    #[test]
    fn test_ttl_evaporation_filters_expired_records() {
        let tmp = TempDir::new().unwrap();
        let store = SwarmTrailStore::new(tmp.path());
        let old_ts = Utc::now() - ChronoDuration::seconds(120);
        let fresh_ts = Utc::now();

        let expired = TrailRecord {
            ts: old_ts,
            wave: "w-1".into(),
            worker: 0,
            kind: TrailKind::Lease,
            scope: "src/a.rs".into(),
            ttl_secs: 60,
            fingerprint: compute_trail_fingerprint(TrailKind::Lease, "src/a.rs", ""),
            summary: None,
        };
        let fresh = TrailRecord {
            ts: fresh_ts,
            wave: "w-1".into(),
            worker: 1,
            kind: TrailKind::Lease,
            scope: "src/b.rs".into(),
            ttl_secs: 600,
            fingerprint: compute_trail_fingerprint(TrailKind::Lease, "src/b.rs", ""),
            summary: None,
        };
        store.append(&expired).unwrap();
        store.append(&fresh).unwrap();

        let active = store.active_leases(Utc::now()).unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].scope, "src/b.rs");
    }

    #[test]
    fn test_release_worker_leases_synchronously() {
        let tmp = TempDir::new().unwrap();
        let store = SwarmTrailStore::new(tmp.path());

        store
            .record("w-1", 0, TrailKind::Lease, "src/a.rs", 600, None)
            .unwrap();
        store
            .record("w-1", 0, TrailKind::Lease, "src/b.rs", 600, None)
            .unwrap();
        store
            .record("w-1", 1, TrailKind::Lease, "src/c.rs", 600, None)
            .unwrap();

        let released = store.release_worker_leases("w-1", 0, 600).unwrap();
        assert_eq!(released, 2);

        let active = store.active_leases(Utc::now()).unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].worker, 1);
        assert_eq!(active[0].scope, "src/c.rs");
    }

    #[test]
    fn test_deduplicated_findings_collapse_echo_with_seen_by() {
        let tmp = TempDir::new().unwrap();
        let store = SwarmTrailStore::new(tmp.path());

        store
            .record(
                "w-2",
                2,
                TrailKind::Finding,
                "src/store.mjs:64",
                600,
                Some("PRAGMA journal_mode before busy_timeout"),
            )
            .unwrap();
        store
            .record(
                "w-2",
                0,
                TrailKind::Finding,
                "SRC/store.mjs:64",
                600,
                Some("pragma   journal_mode before busy_timeout"),
            )
            .unwrap();
        store
            .record(
                "w-2",
                1,
                TrailKind::Veto,
                "src/auth.mjs:12",
                600,
                Some("missing token check"),
            )
            .unwrap();

        let dedup = store
            .deduplicated_findings(Some("w-2"), Utc::now())
            .unwrap();
        assert_eq!(dedup.len(), 2);
        assert_eq!(dedup[0].seen_by, vec![0, 2]);
        assert_eq!(dedup[1].seen_by, vec![1]);
        assert_eq!(dedup[1].kind, TrailKind::Veto);

        let ctx = store
            .format_deduplicated_context(Some("w-2"), Utc::now())
            .unwrap();
        assert!(ctx.contains("(seen_by: [0, 2])"));
        assert!(ctx.contains("(seen_by: [1])"));
    }

    #[test]
    fn test_dead_end_and_claim_kinds_dedup_and_concurrent_flock_safety() {
        let tmp = TempDir::new().unwrap();
        let store = SwarmTrailStore::new(tmp.path());

        let handles: Vec<_> = (0..8u32)
            .map(|worker| {
                let s = store.clone();
                std::thread::spawn(move || {
                    for i in 0..10u32 {
                        s.record(
                            "w-conc",
                            worker,
                            TrailKind::DeadEnd,
                            "src/db.mjs",
                            600,
                            Some("WAL pragma after busy_timeout does not fix lock"),
                        )
                        .unwrap();
                        s.record(
                            "w-conc",
                            worker,
                            TrailKind::Claim,
                            &format!("aspect-{i}"),
                            600,
                            Some("checking"),
                        )
                        .unwrap();
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }

        let active = store.active_records(Utc::now()).unwrap();
        assert_eq!(active.len(), 160);
        let dedup = store
            .deduplicated_findings(Some("w-conc"), Utc::now())
            .unwrap();
        let dead_end = dedup
            .iter()
            .find(|f| f.kind == TrailKind::DeadEnd)
            .expect("dead_end entry present");
        assert_eq!(dead_end.seen_by, vec![0, 1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(
            dedup.iter().filter(|f| f.kind == TrailKind::Claim).count(),
            10
        );
    }
}
