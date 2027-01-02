//! Integration tests for `ralph preflight` CLI command.

mod common;

use std::fs;
use tempfile::TempDir;

fn ralph_preflight(temp_path: &std::path::Path, args: &[&str]) -> std::process::Output {
    common::ralph_command()
        .args(args)
        .current_dir(temp_path)
        .output()
        .expect("Failed to execute ralph preflight command")
}

#[test]
fn test_preflight_check_config_json() {
    let temp_dir = TempDir::new().expect("temp dir");
    let temp_path = temp_dir.path();

    let output = ralph_preflight(
        temp_path,
        &["preflight", "--check", "config", "--format", "json"],
    );

    assert!(
        output.status.success(),
        "preflight failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let warning = "not found, using defaults";
    assert!(
        stderr.contains(warning) || stdout.contains(warning),
        "{stderr}\n{stdout}"
    );
    let json_start = stdout.find('{').expect("no json start");
    let json_end = stdout.rfind('}').expect("no json end");
    let json = &stdout[json_start..=json_end];
    let report: serde_json::Value = serde_json::from_str(json).expect("parse report");
    assert_eq!(report["passed"], true);
    assert_eq!(report["failures"], 0);
    let checks = report["checks"].as_array().expect("checks array");
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0]["name"], "config");
}

#[test]
fn test_preflight_rejects_missing_explicit_config_before_checks() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("good.yml"), "hats: {}\n").unwrap();
    let output = ralph_preflight(
        dir.path(),
        &[
            "preflight",
            "--check",
            "config",
            "--format",
            "json",
            "--config",
            "./missing.yml",
            "-H",
            "good.yml",
        ],
    );

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("./missing.yml"), "{stderr}");
    assert!(!String::from_utf8_lossy(&output.stdout).contains("\"checks\""));
}

#[test]
fn test_preflight_ignores_missing_secondary_config() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("first.yml"), "{}\n").unwrap();
    let output = ralph_preflight(
        dir.path(),
        &[
            "preflight",
            "--check",
            "config",
            "-c",
            "first.yml",
            "-c",
            "missing.yml",
        ],
    );
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn test_preflight_unknown_check_fails() {
    let temp_dir = TempDir::new().expect("temp dir");
    let temp_path = temp_dir.path();

    let output = ralph_preflight(
        temp_path,
        &["preflight", "--check", "nope", "--format", "json"],
    );

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Unknown check"), "stderr: {}", stderr);
}

#[test]
fn test_preflight_config_resolves_hat_import_from_file() {
    let temp_dir = TempDir::new().expect("temp dir");
    let temp_path = temp_dir.path();
    let config_dir = temp_path.join("workflow");
    let shared_dir = temp_path.join("shared-hats");
    fs::create_dir_all(&config_dir).expect("create config dir");
    fs::create_dir_all(&shared_dir).expect("create shared hats dir");

    fs::write(
        shared_dir.join("builder.yml"),
        r#"
name: Imported Builder
description: Imported by preflight integration test
triggers: ["build.start"]
publishes: ["build.done"]
default_publishes: "build.done"
instructions: |
  Build the requested change.
"#,
    )
    .expect("write imported hat");

    let config_path = config_dir.join("ralph.yml");
    fs::write(
        &config_path,
        r"
cli:
  backend: claude
event_loop:
  completion_promise: LOOP_COMPLETE
hats:
  builder:
    import: ../shared-hats/builder.yml
",
    )
    .expect("write config");

    let output = ralph_preflight(
        temp_path,
        &[
            "--config",
            config_path.to_str().expect("utf8 config path"),
            "preflight",
            "--check",
            "config",
            "--format",
            "json",
        ],
    );

    assert!(
        output.status.success(),
        "preflight failed: stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    let json_start = stdout.find('{').expect("no json start");
    let json_end = stdout.rfind('}').expect("no json end");
    let json = &stdout[json_start..=json_end];
    let report: serde_json::Value = serde_json::from_str(json).expect("parse report");
    assert_eq!(report["passed"], true);
    assert_eq!(report["failures"], 0);
}
