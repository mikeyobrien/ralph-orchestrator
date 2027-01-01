//! Integration tests for `ralph tools task` CLI commands.

mod common;

use ralph_core::{Task, TaskStatus};
use tempfile::TempDir;

fn ralph_task(temp_path: &std::path::Path, args: &[&str]) -> std::process::Output {
    common::ralph_command()
        .arg("tools")
        .arg("task")
        .args(args)
        .arg("--root")
        .arg(temp_path)
        .current_dir(temp_path)
        .output()
        .expect("Failed to execute ralph tools task command")
}

fn ralph_task_ok(temp_path: &std::path::Path, args: &[&str]) -> String {
    let output = ralph_task(temp_path, args);
    assert!(
        output.status.success(),
        "Command 'ralph tools task {}' failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).to_string()
}

fn list_tasks(temp_path: &std::path::Path, extra_args: &[&str]) -> Vec<Task> {
    let mut args = vec!["list", "--format", "json"];
    args.extend_from_slice(extra_args);
    let stdout = ralph_task_ok(temp_path, &args);
    serde_json::from_str(&stdout).expect("Failed to parse task list JSON")
}

#[test]
fn test_task_add_and_list_json() {
    let temp_dir = TempDir::new().expect("temp dir");
    let temp_path = temp_dir.path();

    ralph_task_ok(
        temp_path,
        &["add", "First task", "-p", "2", "-d", "Test description"],
    );

    let tasks = list_tasks(temp_path, &["--all"]);
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].title, "First task");
    assert_eq!(tasks[0].priority, 2);
    assert_eq!(tasks[0].description.as_deref(), Some("Test description"));
}

#[test]
fn test_task_add_quiet_outputs_id() {
    let temp_dir = TempDir::new().expect("temp dir");
    let temp_path = temp_dir.path();

    let stdout = ralph_task_ok(temp_path, &["add", "Quiet task", "--format", "quiet"]);
    let id = stdout.trim();
    assert!(id.starts_with("task-"), "Expected task id, got: {}", id);

    let tasks = list_tasks(temp_path, &["--all"]);
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].id, id);
}

#[test]
fn test_task_ready_filters_by_loop_id() {
    let temp_dir = TempDir::new().expect("temp dir");
    let temp_path = temp_dir.path();

    let ralph_dir = temp_path.join(".ralph");
    std::fs::create_dir_all(&ralph_dir).expect("create .ralph");

    std::fs::write(ralph_dir.join("current-loop-id"), "loop-a").expect("write loop a");
    ralph_task_ok(temp_path, &["add", "Task A"]);

    std::fs::write(ralph_dir.join("current-loop-id"), "loop-b").expect("write loop b");
    ralph_task_ok(temp_path, &["add", "Task B"]);

    let stdout = ralph_task_ok(temp_path, &["ready", "--format", "json"]);
    let tasks: Vec<Task> = serde_json::from_str(&stdout).expect("parse ready JSON");

    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].title, "Task B");
    assert_eq!(tasks[0].loop_id.as_deref(), Some("loop-b"));
}

#[test]
fn test_task_ready_respects_blockers() {
    let temp_dir = TempDir::new().expect("temp dir");
    let temp_path = temp_dir.path();

    ralph_task_ok(temp_path, &["add", "Blocker"]);
    let tasks = list_tasks(temp_path, &["--all"]);
    let blocker_id = tasks[0].id.clone();

    ralph_task_ok(temp_path, &["add", "Blocked", "--blocked-by", &blocker_id]);

    let stdout = ralph_task_ok(temp_path, &["ready", "--format", "json"]);
    let ready: Vec<Task> = serde_json::from_str(&stdout).expect("parse ready JSON");
    assert_eq!(ready.len(), 1);
    assert_eq!(ready[0].title, "Blocker");

    ralph_task_ok(temp_path, &["close", &blocker_id]);

    let stdout = ralph_task_ok(temp_path, &["ready", "--format", "json"]);
    let ready: Vec<Task> = serde_json::from_str(&stdout).expect("parse ready JSON");
    assert_eq!(ready.len(), 1);
    assert_eq!(ready[0].title, "Blocked");
}

#[test]
fn test_task_close_and_fail_update_status() {
    let temp_dir = TempDir::new().expect("temp dir");
    let temp_path = temp_dir.path();

    ralph_task_ok(temp_path, &["add", "Close me"]);
    ralph_task_ok(temp_path, &["add", "Fail me"]);

    let tasks = list_tasks(temp_path, &["--all"]);
    let close_id = tasks[0].id.clone();
    let fail_id = tasks[1].id.clone();

    ralph_task_ok(temp_path, &["close", &close_id]);
    ralph_task_ok(temp_path, &["fail", &fail_id]);

    let tasks = list_tasks(temp_path, &["--all"]);
    let status_by_id: std::collections::HashMap<String, TaskStatus> =
        tasks.into_iter().map(|t| (t.id, t.status)).collect();

    assert_eq!(status_by_id.get(&close_id), Some(&TaskStatus::Closed));
    assert_eq!(status_by_id.get(&fail_id), Some(&TaskStatus::Failed));
}

#[test]
fn test_task_ready_all_shows_tasks_from_all_loops() {
    let temp_dir = TempDir::new().expect("temp dir");
    let temp_path = temp_dir.path();

    let ralph_dir = temp_path.join(".ralph");
    std::fs::create_dir_all(&ralph_dir).expect("create .ralph");

    // Create tasks under different loop IDs (simulating sequential runs)
    std::fs::write(ralph_dir.join("current-loop-id"), "primary-run-1").expect("write run 1");
    ralph_task_ok(temp_path, &["add", "Task from run 1"]);

    std::fs::write(ralph_dir.join("current-loop-id"), "primary-run-2").expect("write run 2");
    ralph_task_ok(temp_path, &["add", "Task from run 2"]);

    // Without --all, only run-2 tasks are visible
    let stdout = ralph_task_ok(temp_path, &["ready", "--format", "json"]);
    let filtered: Vec<Task> = serde_json::from_str(&stdout).expect("parse");
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].title, "Task from run 2");

    // With --all, both tasks are visible
    let stdout = ralph_task_ok(temp_path, &["ready", "--all", "--format", "json"]);
    let all: Vec<Task> = serde_json::from_str(&stdout).expect("parse");
    assert_eq!(all.len(), 2);
}

#[test]
fn test_task_show_json() {
    let temp_dir = TempDir::new().expect("temp dir");
    let temp_path = temp_dir.path();

    ralph_task_ok(temp_path, &["add", "Show me"]);
    let tasks = list_tasks(temp_path, &["--all"]);
    let task_id = tasks[0].id.clone();

    let stdout = ralph_task_ok(temp_path, &["show", &task_id, "--format", "json"]);
    let task: Task = serde_json::from_str(&stdout).expect("parse task JSON");
    assert_eq!(task.id, task_id);
    assert_eq!(task.title, "Show me");
}

#[test]
fn test_task_ensure_deduplicates_by_key_and_updates_metadata() {
    let temp_dir = TempDir::new().expect("temp dir");
    let temp_path = temp_dir.path();

    let first_id = ralph_task_ok(
        temp_path,
        &[
            "ensure",
            "Initial title",
            "--key",
            "impl:task-01",
            "-p",
            "2",
            "--format",
            "quiet",
        ],
    )
    .trim()
    .to_string();

    let second_id = ralph_task_ok(
        temp_path,
        &[
            "ensure",
            "Updated title",
            "--key",
            "impl:task-01",
            "-p",
            "1",
            "--format",
            "quiet",
        ],
    )
    .trim()
    .to_string();

    assert_eq!(first_id, second_id);

    let tasks = list_tasks(temp_path, &["--all"]);
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].id, first_id);
    assert_eq!(tasks[0].title, "Updated title");
    assert_eq!(tasks[0].priority, 1);
    assert_eq!(tasks[0].key.as_deref(), Some("impl:task-01"));
}

#[test]
fn test_task_start_and_reopen_update_lifecycle_fields() {
    let temp_dir = TempDir::new().expect("temp dir");
    let temp_path = temp_dir.path();

    let task_id = ralph_task_ok(temp_path, &["add", "Lifecycle task", "--format", "quiet"])
        .trim()
        .to_string();

    ralph_task_ok(temp_path, &["start", &task_id]);
    let stdout = ralph_task_ok(temp_path, &["show", &task_id, "--format", "json"]);
    let task: Task = serde_json::from_str(&stdout).expect("parse started task");
    assert_eq!(task.status, TaskStatus::InProgress);
    assert!(task.started.is_some());

    ralph_task_ok(temp_path, &["close", &task_id]);
    ralph_task_ok(temp_path, &["reopen", &task_id]);

    let stdout = ralph_task_ok(temp_path, &["show", &task_id, "--format", "json"]);
    let task: Task = serde_json::from_str(&stdout).expect("parse reopened task");
    assert_eq!(task.status, TaskStatus::Open);
    assert!(task.started.is_some());
    assert!(task.closed.is_none());
}

#[cfg(unix)]
#[test]
fn test_rpc_get_state_matches_task_list() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::process::Stdio;

    let temp_dir = TempDir::new().expect("temp dir");
    let temp_path = temp_dir.path();

    let closed_id = ralph_task_ok(temp_path, &["add", "Closed task", "--format", "quiet"])
        .trim()
        .to_string();
    let active_id = ralph_task_ok(temp_path, &["add", "Active task", "--format", "quiet"])
        .trim()
        .to_string();
    let failed_id = ralph_task_ok(temp_path, &["add", "Failed task", "--format", "quiet"])
        .trim()
        .to_string();
    ralph_task_ok(temp_path, &["add", "Open task"]);
    ralph_task_ok(temp_path, &["close", &closed_id]);
    ralph_task_ok(temp_path, &["fail", &failed_id]);
    ralph_task_ok(temp_path, &["start", &active_id]);

    let tasks = list_tasks(temp_path, &["--all"]);
    let ready: Vec<Task> = serde_json::from_str(&ralph_task_ok(
        temp_path,
        &["ready", "--all", "--format", "json"],
    ))
    .expect("parse ready JSON");
    let active = tasks
        .iter()
        .find(|t| t.status == TaskStatus::InProgress)
        .expect("in-progress task");

    let backend_script = temp_path.join("idle-backend.sh");
    std::fs::write(&backend_script, "#!/bin/sh\ncat >/dev/null\nsleep 10\n")
        .expect("write backend script");
    let mut permissions = std::fs::metadata(&backend_script)
        .expect("metadata")
        .permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&backend_script, permissions).expect("set executable permissions");
    std::fs::write(
        temp_path.join("ralph.yml"),
        r#"
cli:
  backend: custom
  command: "./idle-backend.sh"
  prompt_mode: stdin
event_loop:
  completion_promise: "LOOP_COMPLETE"
  max_iterations: 1
  max_runtime_seconds: 15
"#,
    )
    .expect("write config");

    let mut child = common::ralph_command()
        .args([
            "run",
            "--rpc",
            "--skip-preflight",
            "--prompt",
            "rpc state test",
        ])
        .current_dir(temp_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn ralph run --rpc");

    let mut stdin = child.stdin.take().expect("stdin");
    writeln!(stdin, r#"{{"type":"get_state","id":"state-1"}}"#).expect("send get_state");
    stdin.flush().expect("flush stdin");

    let stdout = BufReader::new(child.stdout.take().expect("stdout"));
    let state = stdout
        .lines()
        .map_while(Result::ok)
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(&line).ok())
        .find(|v| v["type"] == "response" && v["id"] == "state-1")
        .expect("get_state response");
    let _ = child.kill();
    let _ = child.wait();
    drop(stdin);

    let counts = &state["data"]["task_counts"];
    assert_eq!(counts["total"], tasks.len());
    assert_eq!(
        counts["closed"],
        tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Closed)
            .count()
    );
    assert_eq!(
        counts["open"],
        tasks.iter().filter(|t| !t.status.is_terminal()).count()
    );
    assert_eq!(
        counts["failed"],
        tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Failed)
            .count()
    );
    assert_eq!(counts["failed"], 1);
    assert_eq!(counts["ready"], ready.len());
    assert_eq!(state["data"]["active_task"]["id"], active.id.as_str());
    assert_eq!(state["data"]["active_task"]["title"], active.title.as_str());
    assert_eq!(state["data"]["active_task"]["status"], "in_progress");
}
