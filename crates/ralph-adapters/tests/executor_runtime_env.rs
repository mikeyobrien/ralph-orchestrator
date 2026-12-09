//! Cross-executor contract tests for Ralph runtime environment propagation.
//!
//! Regression guard for #308 (`780f49f`) and #294 (`240ad50`): every backend
//! executor (`CliExecutor`, `PtyExecutor`, `AcpExecutor`) must propagate
//! `RALPH_BIN`, `RALPH_WORKSPACE_ROOT`, `RALPH_EVENTS_FILE`, and
//! `CliBackend::env_vars` to its spawned child process.

#![cfg(unix)]

use ralph_adapters::{
    AcpExecutor, CliBackend, CliExecutor, OutputFormat, PromptMode, PtyConfig, PtyExecutor,
    QuietStreamHandler,
};
use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use tokio::sync::watch;

fn setup_workspace_with_marker() -> (TempDir, PathBuf) {
    let dir = TempDir::new().expect("temp workspace");
    let ralph_dir = dir.path().join(".ralph");
    std::fs::create_dir_all(&ralph_dir).expect("create .ralph");
    let rel = ".ralph/events-contract.jsonl";
    std::fs::write(ralph_dir.join("current-events"), format!("{rel}\n"))
        .expect("write current-events");
    let expected_events = dir.path().join(rel);
    (dir, expected_events)
}

fn write_env_dump_script(dir: &Path, dump_file: &Path) -> PathBuf {
    let script = dir.join("dump-env.sh");
    let body = format!(
        "#!/bin/sh\n\
         printf 'RALPH_BIN=%s\\n' \"$RALPH_BIN\" > \"{}\"\n\
         printf 'RALPH_WORKSPACE_ROOT=%s\\n' \"$RALPH_WORKSPACE_ROOT\" >> \"{}\"\n\
         printf 'RALPH_EVENTS_FILE=%s\\n' \"$RALPH_EVENTS_FILE\" >> \"{}\"\n\
         printf 'BACKEND_CUSTOM_ENV=%s\\n' \"$BACKEND_CUSTOM_ENV\" >> \"{}\"\n\
         exit 0\n",
        dump_file.display(),
        dump_file.display(),
        dump_file.display(),
        dump_file.display(),
    );
    std::fs::write(&script, body).expect("write script");
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).expect("chmod script");
    script
}

fn read_dumped_env(dump_file: &Path) -> HashMap<String, String> {
    let content = std::fs::read_to_string(dump_file)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", dump_file.display()));
    content
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn assert_runtime_env_propagated(
    executor_name: &str,
    dumped: &HashMap<String, String>,
    expected_workspace: &Path,
    expected_events: &Path,
) {
    assert!(
        !dumped
            .get("RALPH_BIN")
            .map(String::as_str)
            .unwrap_or("")
            .is_empty(),
        "{executor_name}: RALPH_BIN must be set"
    );
    assert_eq!(
        dumped.get("RALPH_WORKSPACE_ROOT").map(PathBuf::from),
        Some(expected_workspace.to_path_buf()),
        "{executor_name}: RALPH_WORKSPACE_ROOT mismatch"
    );
    assert_eq!(
        dumped.get("RALPH_EVENTS_FILE").map(PathBuf::from),
        Some(expected_events.to_path_buf()),
        "{executor_name}: RALPH_EVENTS_FILE mismatch"
    );
    assert_eq!(
        dumped.get("BACKEND_CUSTOM_ENV").map(String::as_str),
        Some("from-backend"),
        "{executor_name}: backend.env_vars must be propagated"
    );
}

fn make_backend(script: &Path) -> CliBackend {
    CliBackend {
        command: script.to_string_lossy().into_owned(),
        args: vec![],
        prompt_mode: PromptMode::NoPrompt,
        prompt_flag: None,
        output_format: OutputFormat::Text,
        env_vars: vec![("BACKEND_CUSTOM_ENV".to_string(), "from-backend".to_string())],
    }
}

#[tokio::test]
async fn pty_executor_propagates_runtime_and_backend_env() {
    let (workspace, expected_events) = setup_workspace_with_marker();
    let dump_file = workspace.path().join("pty-env.txt");
    let script = write_env_dump_script(workspace.path(), &dump_file);

    let config = PtyConfig {
        interactive: false,
        workspace_root: workspace.path().to_path_buf(),
        ..PtyConfig::default()
    };
    let executor = PtyExecutor::new(make_backend(&script), config);
    let (_tx, rx) = watch::channel(false);
    let mut handler = QuietStreamHandler;

    executor
        .run_observe_streaming("ignored", rx, &mut handler)
        .await
        .expect("pty execution should complete");

    let dumped = read_dumped_env(&dump_file);
    assert_runtime_env_propagated("PtyExecutor", &dumped, workspace.path(), &expected_events);
}

#[tokio::test]
async fn cli_executor_propagates_runtime_and_backend_env() {
    let (workspace, expected_events) = setup_workspace_with_marker();
    let dump_file = workspace.path().join("cli-env.txt");
    let script = write_env_dump_script(workspace.path(), &dump_file);

    // CliExecutor resolves workspace_root from current_dir(); set it explicitly
    // for the duration of this test binary (no other test in this file mutates cwd).
    let original_cwd = std::env::current_dir().expect("original cwd");
    std::env::set_current_dir(workspace.path()).expect("set cwd");

    let executor = CliExecutor::new(make_backend(&script));
    let mut output = Vec::new();
    let result = executor.execute("ignored", &mut output, None, false).await;

    let _ = std::env::set_current_dir(&original_cwd);
    result.expect("cli execution should complete");

    let dumped = read_dumped_env(&dump_file);
    let expected_workspace =
        std::fs::canonicalize(workspace.path()).unwrap_or_else(|_| workspace.path().to_path_buf());
    let expected_events_canon = expected_workspace.join(".ralph/events-contract.jsonl");
    assert_runtime_env_propagated(
        "CliExecutor",
        &dumped,
        &expected_workspace,
        &expected_events_canon,
    );
    let _ = expected_events;
}

#[tokio::test]
async fn acp_executor_propagates_runtime_and_backend_env() {
    let (workspace, expected_events) = setup_workspace_with_marker();
    let dump_file = workspace.path().join("acp-env.txt");
    let script = write_env_dump_script(workspace.path(), &dump_file);

    let executor = AcpExecutor::new(make_backend(&script), workspace.path().to_path_buf());
    let mut handler = QuietStreamHandler;

    // The stub dumps env and exits immediately (failing ACP initialize); we
    // only care that the spawned process received the runtime and backend env.
    let _ = executor.execute("ignored", &mut handler).await;

    let dumped = read_dumped_env(&dump_file);
    assert_runtime_env_propagated("AcpExecutor", &dumped, workspace.path(), &expected_events);
}
