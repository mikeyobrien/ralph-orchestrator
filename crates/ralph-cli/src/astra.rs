//! Runtime-owned verification for the built-in Astra preset.
use anyhow::{Context, Result, ensure};
use ralph_core::{HookExecutor, HookExecutorContract, HookRunRequest, ReviewGate};
use ralph_proto::Event;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, fs, path::Path, process::Command};

#[derive(PartialEq)]
struct Snapshot {
    head: String,
    manifest: Vec<String>,
    modes: Vec<u32>,
    deleted: Vec<String>,
}

fn git(args: &[&str]) -> Result<String> {
    let output = Command::new("git").args(args).output()?;
    ensure!(
        output.status.success(),
        "git failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

fn head() -> Result<String> {
    Ok(git(&["rev-parse", "--verify", "HEAD"])?.trim().to_owned())
}

fn snapshot(base: &str) -> Result<Snapshot> {
    let changed = git(&[
        "diff",
        "--no-ext-diff",
        "--no-renames",
        "--name-only",
        "-z",
        base,
        "--",
    ])?;
    let new = git(&["ls-files", "--others", "--exclude-standard", "-z"])?;
    let files: BTreeSet<_> = changed
        .split_terminator('\0')
        .chain(new.split_terminator('\0'))
        .collect();
    let mut snap = Snapshot {
        head: head()?,
        manifest: vec![],
        modes: vec![],
        deleted: vec![],
    };
    for file in files {
        if file.starts_with(".ralph/") {
            continue;
        }
        ensure!(!file.contains(['\n', '\r']), "unsupported filename");
        let path = Path::new(file);
        if !path.try_exists()? {
            ensure!(!path.is_symlink(), "unsupported symlink {file}");
            snap.deleted.push(file.to_owned());
            continue;
        }
        ensure!(
            path.symlink_metadata()?.is_file()
                && path.canonicalize()?.starts_with(std::env::current_dir()?),
            "unsupported delivery path {file}"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            snap.modes.push(path.metadata()?.permissions().mode());
        }
        let mut digest = Sha256::new();
        std::io::copy(&mut fs::File::open(path)?, &mut digest)?;
        snap.manifest
            .push(format!("{:x}  {file}", digest.finalize()));
    }
    Ok(snap)
}

struct Checked {
    snapshot: Snapshot,
    scope: String,
    receipt: String,
    verdict: Option<String>,
}

pub(crate) struct Review {
    base: String,
    command: Vec<String>,
    checked: Option<Checked>,
    full: bool,
    decision: Option<String>,
}

impl Review {
    pub(crate) fn new() -> Result<Self> {
        let command: Vec<String> =
            serde_json::from_str(&std::env::var("RALPH_ASTRA_CHECK").context(
                "Set RALPH_ASTRA_CHECK to trusted project check argv, e.g. '[\"cargo\",\"test\"]'",
            )?)?;
        ensure!(
            command.first().is_some_and(|s| !s.trim().is_empty()),
            "missing project check executable"
        );
        ensure!(
            git(&["rev-parse", "--show-prefix"])?.trim().is_empty(),
            "run from repository root"
        );
        Ok(Self {
            base: head()?,
            command,
            checked: None,
            full: false,
            decision: None,
        })
    }

    fn check(&mut self, scope: &str) -> Result<()> {
        self.checked = None;
        self.decision = None;
        self.full |= scope.split_whitespace().next() == Some("full");
        let before = snapshot(&self.base)?;
        let result = HookExecutor::new().run(HookRunRequest {
            phase_event: "qa.ready".into(),
            hook_name: "project-check".into(),
            command: self.command.clone(),
            workspace_root: std::env::current_dir()?,
            cwd: None,
            env: std::collections::HashMap::new(),
            timeout_seconds: 1800,
            max_output_bytes: 4096,
            stdin_payload: json!({}),
            own_process_group: true,
        })?;
        ensure!(
            !result.timed_out && result.exit_code == Some(0),
            "Project check failed ({:?}, timeout={}). {} {}",
            result.exit_code,
            result.timed_out,
            result.stderr.content,
            result.stdout.content
        );
        ensure!(
            snapshot(&self.base)? == before,
            "project check changed delivery files"
        );
        let receipt = format!(
            "{} · exit 0 · {} ms · {}",
            serde_json::to_string(&self.command)?,
            result.duration_ms,
            result.ended_at
        );
        self.checked = Some(Checked {
            snapshot: before,
            scope: scope.into(),
            receipt,
            verdict: None,
        });
        Ok(())
    }

    fn current(&self) -> Result<&Checked> {
        let check = self.checked.as_ref().context("no passing project check")?;
        ensure!(
            snapshot(&self.base)? == check.snapshot,
            "files changed after the project check"
        );
        Ok(check)
    }

    fn record(&self, hat: &str) -> Result<()> {
        let checked = self.current()?;
        let verdict = checked.verdict.as_ref().context("no independent verdict")?;
        ensure!(
            if self.full {
                hat == "finalizer"
            } else {
                hat == "qa"
            },
            "wrong completion hat"
        );
        let snap = &checked.snapshot;
        let root = Path::new(".ralph/evidence");
        fs::create_dir_all(root)?;
        ensure!(
            root.canonicalize()?.starts_with(std::env::current_dir()?),
            "external evidence directory"
        );
        let temp = tempfile::Builder::new().prefix("astra-").tempdir_in(root)?;
        let dir = temp.path();
        let manifest = snap.manifest.join("\n");
        let signoff = format!(
            "# PASS · Neon QA\n\n{verdict}\n\n{}\n\nBaseline {} · HEAD {}\n\n{}\n\nDeleted files {:?}\n",
            checked.receipt, self.base, snap.head, manifest, snap.deleted
        );
        fs::write(dir.join("signoff.md"), signoff)?;
        if self.full {
            fs::write(dir.join("delivery.sha256"), format!("{manifest}\n"))?;
            fs::write(dir.join("check.log"), &checked.receipt)?;
            fs::write(
                dir.join("report.md"),
                format!(
                    "Independent review\n{verdict}\n\nDeleted files {:?}",
                    snap.deleted
                ),
            )?;
            fs::write(
                dir.join("routing.log"),
                "Astra High → project check → Neon High → Astra Medium",
            )?;
            fs::write(
                dir.join("finalization.md"),
                self.decision
                    .as_ref()
                    .context("missing finalizer decision")?,
            )?;
            let files: Vec<_> = snap.manifest.iter().map(|line| &line[66..]).collect();
            let packet = json!({
                "title":"Delivery review","meta":format!("{} · {}",chrono::Utc::now().date_naive(),snap.head),
                "scope":checked.scope,"openTasks":0,"signed":true,"finalized":true,
                "files":files,"tests":{"passed":1,"total":1},"stages":["Build","Check","QA","Accept"],
                "risks":["Counts represent project check invocations. See the independent review for coverage and limitations."],
                "criteria":[{"title":"Project verification","status":"PASS","summary":"The reviewed files passed the configured project check.",
                "task":"Delivery","command":serde_json::to_string(&self.command)?,"expected":"Exit 0","observed":checked.receipt,"exit":0,"logs":["check.log"]}]
            });
            fs::write(dir.join("packet.json"), serde_json::to_vec_pretty(&packet)?)?;
            crate::hats::render_evidence(dir, true)?;
        }
        self.current()?;
        eprintln!("Verified evidence: {}", temp.keep().display());
        Ok(())
    }
}

fn reject(error: impl std::fmt::Display) -> Box<Event> {
    Box::new(Event::new(
        "qa.rejected",
        format!("Verification blocked: {error}"),
    ))
}

impl ReviewGate for Review {
    fn observe(&mut self, hat: &str, topic: &str, payload: &str) -> Result<(), Box<Event>> {
        match topic {
            "build.start" | "qa.rejected" | "human.guidance" => self.checked = None,
            "LOOP_COMPLETE" if hat == "finalizer" && !payload.trim().is_empty() => {
                self.decision = Some(payload.into())
            }
            "qa.ready" if hat == "owner" && !payload.trim().is_empty() => {
                self.check(payload).map_err(reject)?
            }
            "qa.signed" if hat == "qa" && !payload.trim().is_empty() => {
                self.current().map_err(reject)?;
                if let Some(c) = &mut self.checked {
                    c.verdict = Some(payload.into());
                }
            }
            "qa.ready" | "qa.signed" => {
                self.checked = None;
                return Err(reject("wrong role or empty review"));
            }
            _ => {}
        }
        Ok(())
    }
    fn finish(&mut self, hat: &str) -> Result<(), Box<Event>> {
        self.record(hat).map_err(reject)
    }
}
