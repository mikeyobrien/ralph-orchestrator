//! Exercise routing at the real pipe, PTY and ACP process launch boundaries.
#![cfg(unix)]

use ralph_adapters::{
    AcpExecutor, CliBackend, CliExecutor, PromptMode, PtyConfig, PtyExecutor, QuietStreamHandler,
};
use std::{fs, path::Path, process::Command, time::Duration};

#[test]
fn launch_context_overrides_stale_inherited_environment() {
    // Isolate the inherited environment in a subprocess, not unsafe global set_var.
    let result = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child_launch_context_probe", "--nocapture"])
        .env("RALPH_LAUNCH_CONTEXT_PROBE", "1")
        .env("RALPH_WORKSPACE_ROOT", "/stale/parent/workspace")
        .env("RALPH_EVENTS_FILE", "/stale/parent/events.jsonl")
        .env("PWD", "/stale/parent/pwd")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}

fn backend(workspace: &Path, journal: &Path) -> CliBackend {
    let mut backend = CliBackend::claude();
    backend.command = "python3".into();
    backend.args = vec![
        "-c".into(),
        r"
import os, pathlib
p = pathlib.Path
capture = [os.getcwd(), os.environ['RALPH_WORKSPACE_ROOT'], os.environ['RALPH_EVENTS_FILE'], os.environ['PRESERVED_CONFIG'], os.environ['PWD']]
p('capture').write_text('\n'.join(capture) + '\n' + p('.ralph/agent/memories.md').read_text())
with p(os.environ['RALPH_EVENTS_FILE']).open('a') as f: f.write('owned-event\n')
with p('.ralph/agent/tasks.jsonl').open('a') as f: f.write('owned-task\n')
"
        .into(),
    ];
    backend.prompt_mode = PromptMode::NoPrompt;
    backend.env_vars = vec![
        ("PWD".into(), "/stale/config/pwd".into()),
        ("PRESERVED_CONFIG".into(), "kept".into()),
        ("RALPH_EVENTS_FILE".into(), "/stale/config/events".into()),
        (
            "RALPH_WORKSPACE_ROOT".into(),
            "/stale/config/workspace".into(),
        ),
    ];
    backend.set_launch_context(workspace, journal);
    backend
}

#[tokio::test]
async fn child_launch_context_probe() {
    if std::env::var("RALPH_LAUNCH_CONTEXT_PROBE").is_err() {
        return;
    }
    let original_cwd = std::env::current_dir().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let shared_memory = temp.path().join("shared-memory");
    fs::write(&shared_memory, "shared-memory\n").unwrap();
    let mut jobs = Vec::new();
    // Two distinct workspaces per transport; all run concurrently in one host.
    for mode in ["cli", "pty", "acp"] {
        for index in 0..2 {
            let workspace = temp.path().join(format!("{mode}-{index}"));
            fs::create_dir_all(workspace.join(".ralph/agent")).unwrap();
            std::os::unix::fs::symlink(&shared_memory, workspace.join(".ralph/agent/memories.md"))
                .unwrap();
            // The exact journal deliberately differs from the mutable marker.
            fs::write(
                workspace.join(".ralph/current-events"),
                ".ralph/wrong.jsonl",
            )
            .unwrap();
            let journal = temp.path().join(format!("{mode}-{index}-resume.jsonl"));
            let backend = backend(&workspace, &journal);
            jobs.push(tokio::spawn(async move {
                match mode {
                    "cli" => {
                        assert!(
                            CliExecutor::new(backend)
                                .execute("", std::io::sink(), Some(Duration::from_secs(5)), false)
                                .await
                                .unwrap()
                                .success
                        );
                    }
                    "pty" => {
                        let (_tx, rx) = tokio::sync::watch::channel(false);
                        let executor = PtyExecutor::new(
                            backend,
                            PtyConfig {
                                workspace_root: Path::new("/stale/pty/config").into(),
                                ..PtyConfig::default()
                            },
                        );
                        assert!(executor.run_observe("", rx).await.unwrap().success);
                    }
                    "acp" => {
                        // This probe exits after capture rather than implementing ACP.
                        // A handshake error is expected, but the actual child must run.
                        let executor =
                            AcpExecutor::new(backend, Path::new("/stale/acp/config").into());
                        assert!(
                            !executor
                                .execute("", &mut QuietStreamHandler)
                                .await
                                .unwrap()
                                .success
                        );
                    }
                    _ => unreachable!(),
                }
                let capture = fs::read_to_string(workspace.join("capture")).unwrap();
                let lines: Vec<_> = capture.lines().collect();
                assert_eq!(Path::new(lines[0]), workspace.canonicalize().unwrap());
                assert_eq!(Path::new(lines[1]), workspace);
                assert_eq!(Path::new(lines[2]), journal);
                assert_eq!(lines[3], "kept");
                assert_eq!(Path::new(lines[4]), workspace);
                assert_eq!(lines[5], "shared-memory");
                assert_eq!(fs::read_to_string(&journal).unwrap(), "owned-event\n");
                assert_eq!(
                    fs::read_to_string(workspace.join(".ralph/agent/tasks.jsonl")).unwrap(),
                    "owned-task\n"
                );
                assert!(!workspace.join(".ralph/wrong.jsonl").exists());
            }));
        }
    }
    for job in jobs {
        tokio::time::timeout(Duration::from_secs(10), job)
            .await
            .unwrap()
            .unwrap();
    }
    assert_eq!(std::env::current_dir().unwrap(), original_cwd);
    assert_eq!(std::env::var("PWD").unwrap(), "/stale/parent/pwd");
    assert_eq!(
        std::env::var("RALPH_EVENTS_FILE").unwrap(),
        "/stale/parent/events.jsonl"
    );
    assert_eq!(
        std::env::var("RALPH_WORKSPACE_ROOT").unwrap(),
        "/stale/parent/workspace"
    );
    assert_eq!(
        fs::read_to_string(shared_memory).unwrap(),
        "shared-memory\n"
    );
}
