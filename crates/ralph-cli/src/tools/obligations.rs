//! Reconcile reviewed behaviors across requests. Check descriptions are data,
//! never shell commands. A result is an attestation, not proof of execution.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const RECORD: &str = "ralph.obligations.json";

#[derive(clap::Args, Debug)]
pub struct Args {
    /// Commit at the start of this request. Run at the repository root.
    #[arg(long, default_value = "HEAD")]
    base: String,
    /// A plan with status and evidence filled in by the reviewer.
    #[arg(long)]
    results: Option<PathBuf>,
    /// Last failed review, for detecting an unchanged failure after repair.
    #[arg(long, requires = "results")]
    previous: Option<PathBuf>,
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Requirement {
    id: String,
    behavior: String,
    paths: Vec<String>,
    check: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    replaces: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

#[derive(Deserialize, Serialize, PartialEq, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum Status {
    Pass,
    Fail,
    Unverified,
}

#[derive(Deserialize, Serialize)]
struct Review {
    id: String,
    fingerprint: String,
    status: Status,
    evidence: String,
}

fn git(args: &[&str]) -> Result<String> {
    let out = Command::new("git").args(args).output()?;
    ensure!(
        out.status.success(),
        "git failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

fn requirements(data: &str) -> Result<BTreeMap<String, Requirement>> {
    let mut map = BTreeMap::new();
    for item in serde_json::from_str::<Vec<Requirement>>(data).context(RECORD)? {
        ensure!(
            !item.id.trim().is_empty()
                && !item.behavior.trim().is_empty()
                && !item.check.trim().is_empty()
                && !item.paths.is_empty(),
            "incomplete obligation {}",
            item.id
        );
        for path in &item.paths {
            ensure!(
                !path.starts_with('/')
                    && !path.contains("//")
                    && !path.contains(['*', '?', '\\', '\0'])
                    && path
                        .trim_end_matches('/')
                        .split('/')
                        .all(|s| !matches!(s, "" | "." | ".." | ".git")),
                "expected a relative file or directory prefix: {path}"
            );
        }
        ensure!(
            map.insert(item.id.clone(), item).is_none(),
            "duplicate obligation ID"
        );
    }
    Ok(map)
}

fn reviews(file: Option<&Path>) -> Result<BTreeMap<String, Review>> {
    #[derive(Deserialize)]
    struct Plan {
        checks: Vec<Review>,
    }
    let mut map = BTreeMap::new();
    if let Some(file) = file {
        let plan: Plan = serde_json::from_slice(&fs::read(file)?)?;
        for row in plan.checks {
            ensure!(
                map.insert(row.id.clone(), row).is_none(),
                "duplicate result ID"
            );
        }
    }
    Ok(map)
}

fn matches(req: &Requirement, file: &str) -> bool {
    req.paths
        .iter()
        .any(|p| file == p || (p.ends_with('/') && file.starts_with(p)))
}

// The baseline binds unchanged files. Include the current bytes of changed
// inputs only, so a repair elsewhere cannot discard a valid reviewed result.
fn fingerprint(base: &str, req: &Requirement, changed: &BTreeSet<&str>) -> Result<String> {
    let mut hash = Sha256::new();
    hash.update(base);
    hash.update(serde_json::to_vec(req)?);
    for file in changed.iter().filter(|f| matches(req, f)) {
        hash.update(file.as_bytes());
        hash.update([0]);
        let path = Path::new(file);
        match path.symlink_metadata() {
            Ok(meta) => {
                ensure!(
                    meta.is_file() && path.canonicalize()?.starts_with(std::env::current_dir()?),
                    "unsupported input {file}"
                );
                hash.update([1]);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    hash.update(meta.permissions().mode().to_le_bytes());
                }
                hash.update(meta.len().to_le_bytes());
                std::io::copy(&mut fs::File::open(path)?, &mut hash)?;
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => hash.update([0]),
            Err(err) => return Err(err.into()),
        }
    }
    Ok(format!("{:x}", hash.finalize()))
}

pub fn execute(args: Args) -> Result<()> {
    ensure!(
        git(&["rev-parse", "--show-prefix"])?.trim().is_empty(),
        "run from repository root"
    );
    let base = git(&[
        "rev-parse",
        "--verify",
        "--end-of-options",
        &format!("{}^{{commit}}", args.base),
    ])?;
    let base = base.trim();
    let old = if git(&["ls-tree", "--name-only", base, "--", RECORD])?.is_empty() {
        BTreeMap::new()
    } else {
        requirements(&git(&["show", &format!("{base}:{RECORD}")])?)?
    };
    let current = if Path::new(RECORD).try_exists()? {
        ensure!(
            fs::symlink_metadata(RECORD)?.is_file(),
            "expected regular {RECORD}"
        );
        requirements(&fs::read_to_string(RECORD)?)?
    } else {
        BTreeMap::new()
    };
    validate_revisions(&old, &current)?;
    run_review(args, base, &old, &current)
}

type Requirements = BTreeMap<String, Requirement>;

fn validate_revisions(old: &Requirements, current: &Requirements) -> Result<()> {
    let mut replaced = BTreeSet::new();
    for (id, req) in current {
        if let Some(original) = old.get(id) {
            ensure!(
                original == req,
                "{id} changed in place, use a new ID with replaces and reason"
            );
        } else if let Some(prior) = &req.replaces {
            ensure!(
                old.contains_key(prior)
                    && !current.contains_key(prior)
                    && replaced.insert(prior)
                    && req.reason.as_ref().is_some_and(|s| !s.trim().is_empty()),
                "invalid replacement for {prior}, name one removed ID and explain why"
            );
        }
    }
    for id in old.keys() {
        ensure!(
            current.contains_key(id) || replaced.contains(id),
            "missing obligation {id}, use an explicit replacement"
        );
    }
    Ok(())
}

fn run_review(args: Args, base: &str, old: &Requirements, current: &Requirements) -> Result<()> {
    let mut results = reviews(args.results.as_deref())?;
    let previous = reviews(args.previous.as_deref())?;
    let diff = git(&[
        "diff",
        "--name-only",
        "--no-renames",
        "--no-ext-diff",
        "-z",
        base,
        "--",
    ])?;
    let new = git(&["ls-files", "--others", "--exclude-standard", "-z"])?;
    let changed: BTreeSet<_> = diff
        .split_terminator('\0')
        .chain(new.split_terminator('\0'))
        .collect();
    let mut checks = Vec::new();
    let mut passed = 0;
    let mut failed = 0;
    let mut action = "ready";
    for (id, req) in current {
        if old.contains_key(id) && !changed.iter().any(|f| matches(req, f)) {
            continue;
        }
        let fingerprint = fingerprint(base, req, &changed)?;
        let row = results
            .remove(id)
            .filter(|r| r.fingerprint == fingerprint && !r.evidence.trim().is_empty())
            .unwrap_or_else(|| Review {
                id: id.clone(),
                fingerprint,
                status: Status::Unverified,
                evidence: String::new(),
            });
        let repeated = previous
            .get(id)
            .is_some_and(|r| r.fingerprint == row.fingerprint && r.status == Status::Fail);
        match row.status {
            Status::Pass => passed += 1,
            Status::Fail => failed += 1,
            Status::Unverified => {}
        }
        match row.status {
            Status::Fail if repeated => action = "diagnose",
            Status::Fail if action != "diagnose" => action = "repair",
            Status::Unverified if action == "ready" => action = "verify",
            _ => {}
        }
        let mut check = serde_json::to_value(req)?;
        check["fingerprint"] = row.fingerprint.into();
        check["status"] = serde_json::to_value(row.status)?;
        check["evidence"] = row.evidence.into();
        checks.push(check);
    }
    ensure!(
        results.is_empty(),
        "unexpected results, regenerate the scoped plan: {:?}",
        results.keys()
    );
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "base":base, "total":current.len(), "action":action,
            "passed":passed, "failed":failed, "unverified":checks.len()-passed-failed,
            "checks":checks
        }))?
    );
    ensure!(
        args.results.is_none() || action == "ready",
        "obligations require {action}"
    );
    Ok(())
}
