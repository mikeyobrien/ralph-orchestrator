//! Named resume must select the old worktree before loading config or locking.
#![cfg(unix)]
mod common;

use ralph_core::{LoopContext, LoopLock, WorktreeConfig, create_worktree};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    ctx: LoopContext,
}

fn git(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn fixture() -> Fixture {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    git(&root, &["init", "-q"]);
    fs::write(
        root.join(".gitignore"),
        ".ralph/\n.worktrees/\ncapture.json\n",
    )
    .unwrap();
    fs::write(root.join("PROMPT.md"), "WORKTREE_PROMPT").unwrap();
    fs::write(root.join("backend.py"), r"
import os, pathlib, json, sys
p = pathlib.Path
capture = dict(cwd=os.getcwd(), pwd=os.environ.get('PWD'), workspace=os.environ['RALPH_WORKSPACE_ROOT'], journal=os.environ['RALPH_EVENTS_FILE'], prompt=sys.stdin.read())
p('capture.json').write_text(json.dumps(capture))
with p(capture['journal']).open('a') as f:
    f.write(json.dumps(dict(topic='LOOP_COMPLETE', payload='named-resume', ts='2026-12-09T00:00:00Z')) + '\n')
").unwrap();
    fs::write(
        root.join("ralph.yml"),
        r"
cli:
  backend: custom
  command: python3
  args: [backend.py]
  prompt_mode: stdin
event_loop:
  max_iterations: 1
  prompt_file: PROMPT.md
core:
  scratchpad: .ralph/custom/scratch.md
features:
  auto_merge: false
RObot:
  enabled: false
",
    )
    .unwrap();
    git(&root, &["add", "."]);
    git(
        &root,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.com",
            "commit",
            "-qm",
            "fixture",
        ],
    );
    let wt = create_worktree(&root, "smooth-rose", &WorktreeConfig::default()).unwrap();
    let ctx = LoopContext::worktree("smooth-rose", wt.path, root.clone());
    ctx.ensure_directories().unwrap();
    fs::write(ctx.current_events_marker(), ".ralph/original.jsonl").unwrap();
    fs::write(ctx.workspace().join(".ralph/original.jsonl"), "").unwrap();
    fs::write(ctx.ralph_dir().join("current-loop-id"), "smooth-rose").unwrap();
    fs::create_dir_all(root.join(".ralph")).unwrap();
    fs::write(root.join(".ralph/current-events"), ".ralph/primary.jsonl").unwrap();
    fs::write(root.join(".ralph/primary.jsonl"), "primary untouched\n").unwrap();
    // The caller's checkout must not supply either the backend or prompt.
    fs::write(
        root.join("ralph.yml"),
        "cli:\n  backend: custom\n  command: must-not-run-primary-backend\n",
    )
    .unwrap();
    fs::write(root.join("PROMPT.md"), "PRIMARY_PROMPT").unwrap();
    Fixture {
        _temp: temp,
        root,
        ctx,
    }
}

fn resume(f: &Fixture, skip_preflight: bool) -> std::process::Output {
    let mut command = common::ralph_command();
    command
        .args([
            "run",
            "--continue",
            "--loop-id",
            "smooth-rose",
            "--no-tui",
            "--no-auto-merge",
        ])
        .current_dir(&f.root)
        .env("PWD", "/stale/parent/pwd");
    if skip_preflight {
        command.arg("--skip-preflight");
    }
    command.output().unwrap()
}

#[test]
fn named_resume_uses_worktree_config_prompt_and_journal_with_or_without_primary_lock() {
    for primary_busy in [false, true] {
        let f = fixture();
        let _primary = primary_busy
            .then(|| LoopLock::try_acquire(&f.root, "primary remains running").unwrap());
        assert!(!f.ctx.workspace().join(".ralph/custom/scratch.md").exists());
        let output = resume(&f, true);
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let capture: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(f.ctx.workspace().join("capture.json")).unwrap(),
        )
        .unwrap();
        let workspace = f.ctx.workspace().display().to_string();
        assert_eq!(capture["cwd"], workspace);
        assert_eq!(capture["pwd"], workspace);
        assert_eq!(capture["workspace"], workspace);
        assert_eq!(
            capture["journal"],
            f.ctx
                .workspace()
                .join(".ralph/original.jsonl")
                .display()
                .to_string()
        );
        assert!(
            capture["prompt"]
                .as_str()
                .unwrap()
                .contains("WORKTREE_PROMPT")
        );
        assert!(
            !capture["prompt"]
                .as_str()
                .unwrap()
                .contains("PRIMARY_PROMPT")
        );
        assert_eq!(
            fs::read_to_string(f.ctx.current_events_marker()).unwrap(),
            ".ralph/original.jsonl"
        );
        assert_eq!(
            fs::read_to_string(f.root.join(".ralph/primary.jsonl")).unwrap(),
            "primary untouched\n"
        );
        assert_eq!(ralph_core::list_ralph_worktrees(&f.root).unwrap().len(), 1);
        assert!(
            f.ctx.workspace().join(".ralph/custom").is_dir(),
            "keep configured scratchpad path"
        );
    }
}

#[test]
fn named_resume_rejects_locked_target_without_spawning_a_new_worktree() {
    let f = fixture();
    let _target = LoopLock::try_acquire(f.ctx.workspace(), "still running").unwrap();
    let output = resume(&f, true);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("selected loop workspace is already locked")
    );
    assert!(!f.ctx.workspace().join("capture.json").exists());
    assert_eq!(ralph_core::list_ralph_worktrees(&f.root).unwrap().len(), 1);
}

#[test]
fn unknown_named_resume_fails_closed() {
    let f = fixture();
    let output = common::ralph_command()
        .args(["run", "--continue", "--loop-id", "unknown-loop", "--no-tui"])
        .current_dir(&f.root)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("no matching workspace"));
    assert_eq!(
        fs::read_to_string(f.root.join(".ralph/primary.jsonl")).unwrap(),
        "primary untouched\n"
    );
}

#[test]
fn failed_resume_preflight_preserves_existing_worktree() {
    let f = fixture();
    fs::write(f.ctx.workspace().join("ralph.yml"), "cli:\n  backend: custom\n  command: missing-resume-backend-12345\nfeatures:\n  preflight:\n    enabled: true\n").unwrap();
    let output = resume(&f, false);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Preflight checks failed"),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(f.ctx.current_events_marker().is_file());
    assert_eq!(ralph_core::list_ralph_worktrees(&f.root).unwrap().len(), 1);
}
