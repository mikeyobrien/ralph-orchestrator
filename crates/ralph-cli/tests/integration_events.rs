//! Integration tests for `ralph events` output.
//!
//! `--format json` must always print JSON, including when there is no event
//! history yet or when the filters leave nothing to show.

mod common;

use anyhow::Result;
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::Output;
use tempfile::TempDir;

fn run_events(workspace: &Path, args: &[&str]) -> Result<Output> {
    Ok(common::ralph_command()
        .arg("events")
        .args(args)
        .env("RALPH_WORKSPACE_ROOT", workspace)
        .current_dir(workspace)
        .output()?)
}

fn stdout_json(output: &Output) -> Result<Value> {
    assert!(
        output.status.success(),
        "ralph events failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn write_events(workspace: &Path, contents: &str) -> Result<()> {
    fs::create_dir_all(workspace.join(".ralph"))?;
    fs::write(workspace.join(".ralph/events.jsonl"), contents)?;
    Ok(())
}

const ONE_EVENT: &str = r#"{"ts":"2026-01-01T00:00:00Z","iteration":1,"hat":"loop","topic":"build.done","triggered":null,"payload":"ok"}
"#;

#[test]
fn test_events_json_without_history_prints_empty_array() -> Result<()> {
    let temp_dir = TempDir::new()?;

    let output = run_events(temp_dir.path(), &["--format", "json"])?;

    assert_eq!(stdout_json(&output)?, Value::Array(vec![]));
    Ok(())
}

#[test]
fn test_events_table_without_history_keeps_message() -> Result<()> {
    let temp_dir = TempDir::new()?;

    let output = run_events(temp_dir.path(), &[])?;

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout)?;
    assert!(
        stdout.contains("No event history found."),
        "unexpected output: {stdout}"
    );
    Ok(())
}

#[test]
fn test_events_json_with_empty_history_file_prints_empty_array() -> Result<()> {
    let temp_dir = TempDir::new()?;
    write_events(temp_dir.path(), "")?;

    let output = run_events(temp_dir.path(), &["--format", "json"])?;

    assert_eq!(stdout_json(&output)?, Value::Array(vec![]));
    Ok(())
}

#[test]
fn test_events_json_with_no_matching_events_prints_empty_array() -> Result<()> {
    let temp_dir = TempDir::new()?;
    write_events(temp_dir.path(), ONE_EVENT)?;

    let output = run_events(temp_dir.path(), &["--format", "json", "--topic", "nope"])?;

    assert_eq!(stdout_json(&output)?, Value::Array(vec![]));
    Ok(())
}

#[test]
fn test_events_json_lists_matching_events() -> Result<()> {
    let temp_dir = TempDir::new()?;
    write_events(temp_dir.path(), ONE_EVENT)?;

    let output = run_events(temp_dir.path(), &["--format", "json"])?;

    let events = stdout_json(&output)?;
    let events = events.as_array().expect("JSON array");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["topic"], "build.done");
    Ok(())
}

#[test]
fn test_events_table_with_no_matching_events_keeps_message() -> Result<()> {
    let temp_dir = TempDir::new()?;
    write_events(temp_dir.path(), ONE_EVENT)?;

    let output = run_events(temp_dir.path(), &["--topic", "nope"])?;

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout)?;
    assert!(
        stdout.contains("No matching events found."),
        "unexpected output: {stdout}"
    );
    Ok(())
}
