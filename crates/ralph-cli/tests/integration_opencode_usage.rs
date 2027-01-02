//! Integration test verifying the OpenCode backend invokes `opencode run --format json`
//! and records real token usage, cache tokens, context utilization, turn count, and cost
//! in `iteration.summary` events (issue #441).

#![cfg(unix)]

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;

use serde_json::Value;
use tempfile::TempDir;

fn write_executable(path: &std::path::Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    let mut perms = fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).unwrap();
}

#[test]
fn test_opencode_records_token_usage_context_and_cost_in_iteration_summary() {
    let dir = TempDir::new().unwrap();
    let bin_dir = dir.path().join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let args_log = dir.path().join("opencode-args.txt");
    let fake_opencode = bin_dir.join("opencode");

    // Emit the real step_finish payload reported in issue #441 (plus step_start,
    // text, and tool_use events matching `opencode run --format json`).
    write_executable(
        &fake_opencode,
        &format!(
            r#"set -eu
printf '%s\n' "$@" > "{args_log}"
cat <<'JSONL'
{{"type":"step_start","timestamp":1767036059338,"sessionID":"ses_1","part":{{"type":"step-start"}}}}
{{"type":"tool_use","timestamp":1767036061199,"sessionID":"ses_1","part":{{"type":"tool","callID":"call_1","tool":"bash","state":{{"status":"completed","input":{{"command":"echo ok"}},"output":"ok\n"}}}}}}
{{"type":"text","timestamp":1767036064268,"sessionID":"ses_1","part":{{"type":"text","text":"OK\nLOOP_COMPLETE\n"}}}}
{{"type":"step_finish","timestamp":1767036065000,"sessionID":"ses_1","part":{{"type":"step-finish","reason":"stop","cost":0.089453019,"tokens":{{"input":4465,"output":2,"reasoning":0,"cache":{{"read":384,"write":0}}}}}}}}
JSONL
"#,
            args_log = args_log.display()
        ),
    );

    let config = r#"
cli:
  backend: "opencode"

event_loop:
  completion_promise: "LOOP_COMPLETE"
  max_iterations: 2
  context_window_tokens: 1048576

memories:
  enabled: false
tasks:
  enabled: false
"#;
    fs::write(dir.path().join("ralph.yml"), config).unwrap();

    let path_env = format!(
        "{}:{}",
        bin_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let output = common::ralph_command()
        .current_dir(dir.path())
        .env("PATH", path_env)
        .args(["run", "--no-tui", "-p", "Reply with one word: OK"])
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "expected success\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );

    let recorded_args = fs::read_to_string(&args_log).unwrap();
    let args: Vec<&str> = recorded_args.lines().collect();
    assert!(
        args.windows(2).any(|w| w == ["--format", "json"]),
        "opencode must be invoked with --format json, got args: {args:?}"
    );

    let events_out = common::ralph_command()
        .current_dir(dir.path())
        .args(["events", "--format", "json"])
        .output()
        .unwrap();
    let events_text = String::from_utf8_lossy(&events_out.stdout);
    let events: Vec<Value> = serde_json::from_str(&events_text).unwrap();
    let summary = events
        .iter()
        .find(|e| e["topic"] == "iteration.summary")
        .expect("iteration.summary event must exist");
    let payload_str = summary["payload"].as_str().expect("payload string");
    let payload: Value = serde_json::from_str(payload_str).expect("payload JSON");

    assert_eq!(payload["backend"], "opencode");
    assert_eq!(payload["input_tokens"], 4849);
    assert_eq!(payload["output_tokens"], 2);
    assert_eq!(payload["cache_read_tokens"], 384);
    assert_eq!(payload["cache_write_tokens"], 0);
    assert_eq!(payload["context_window"], 1_048_576);
    assert_eq!(payload["context_tokens"], 4849);
    assert_eq!(payload["num_turns"], 1);
    let cost = payload["cost_usd"].as_f64().unwrap();
    assert!(
        (cost - 0.089_453_019).abs() < 1e-9,
        "unexpected cost_usd: {cost}"
    );
}
