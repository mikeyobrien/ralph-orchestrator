//! An acknowledged guidance handoff must return the real CLI to useful work.
#![cfg(unix)]
mod common;

use std::{fs, path::Path, process::Command};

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

#[test]
fn cli_returns_to_work_after_guidance_acknowledgment() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    git(root, &["init", "-q"]);
    fs::write(root.join(".gitignore"), ".ralph/\n.worktrees/\n").unwrap();
    fs::write(
        root.join("PROMPT.md"),
        "Finish one implementation task after applying human guidance.",
    )
    .unwrap();
    fs::write(
        root.join("backend.py"),
        r"
import json, os, pathlib, sys
root = pathlib.Path('.ralph')
step_file = root / 'probe-step'
step = int(step_file.read_text()) if step_file.exists() else 0
prompt = sys.stdin.read()
(root / ('prompt-' + str(step) + '.txt')).write_text(prompt)
if step == 0:
    topic, payload = 'human.guidance', 'Keep questions concise'
elif step == 1:
    assert '## ROBOT GUIDANCE' in prompt, 'guidance was not delivered'
    topic, payload = 'human.guidance.ack', 'Applied concise questions'
elif step == 2:
    assert '## ROBOT GUIDANCE' not in prompt, 'acknowledged guidance is still active'
    assert 'Event: human.guidance.ack' not in prompt, 'acknowledgment routed as a request'
    assert 'Finish one implementation task' in prompt, 'objective was lost'
    assert 'Keep questions concise' in prompt, 'durable guidance context was lost'
    (root / 'work-completed').write_text('implementation continued')
    topic, payload = 'LOOP_COMPLETE', 'Work completed after guidance'
else:
    raise AssertionError('unexpected repeated acknowledgment iteration')
step_file.write_text(str(step + 1))
with open(os.environ['RALPH_EVENTS_FILE'], 'a') as journal:
    journal.write(json.dumps(dict(topic=topic, payload=payload, ts='2026-12-09T00:00:00Z')) + '\n')
",
    )
    .unwrap();
    fs::write(
        root.join("ralph.yml"),
        r"
cli:
  backend: custom
  command: python3
  args: [backend.py]
  prompt_mode: stdin
event_loop:
  max_iterations: 5
  checkpoint_interval: 0
memories:
  enabled: false
tasks:
  enabled: false
features:
  parallel: false
  auto_merge: false
RObot:
  enabled: false
",
    )
    .unwrap();
    git(
        root,
        &["add", ".gitignore", "PROMPT.md", "backend.py", "ralph.yml"],
    );
    git(
        root,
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
    let output = common::ralph_command()
        .args(["run", "--no-tui", "--no-auto-merge", "--skip-preflight"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read_to_string(root.join(".ralph/probe-step")).unwrap(),
        "3"
    );
    assert_eq!(
        fs::read_to_string(root.join(".ralph/work-completed")).unwrap(),
        "implementation continued"
    );
}
