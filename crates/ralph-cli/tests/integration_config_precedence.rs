//! Integration tests for config source precedence semantics.
//!
//! Covers:
//! - A single combined `-c ralph.yml` that embeds hats works in dry-run
//! - When combined `-c` has hats and `-H hats.yml` is provided, `-H` hats win
//! - `event_loop.completion_promise` in the hats source overrides combined `-c`
//! - `core.specs_dir=...` CLI override takes final precedence alongside `-H`
//! - `-H builtin:<name>` beats hats embedded in combined `-c`

mod common;

use std::fs;
use tempfile::TempDir;

// ─────────────────────────────────────────────────────────────────────────────
// Helpers
// ─────────────────────────────────────────────────────────────────────────────

/// Build a combined config YAML string (core + embedded hats).
fn combined_config(hat_name: &str, completion_promise: &str, specs_dir: &str) -> String {
    format!(
        r#"cli:
  backend: claude
event_loop:
  max_iterations: 10
  completion_promise: "{completion_promise}"
  prompt: "placeholder"
core:
  specs_dir: "{specs_dir}"
hats:
  {hat_name}:
    name: "{hat_name}"
    description: "A hat inside the combined config"
    triggers: ["{hat_name}.start"]
    publishes: ["{hat_name}.done"]
    default_publishes: "{hat_name}.done"
    instructions: |
      Do the thing for {hat_name}.
"#,
        hat_name = hat_name,
        completion_promise = completion_promise,
        specs_dir = specs_dir,
    )
}

/// Build a hats-only YAML (the kind used with `-H`).
fn hats_only_config(hat_name: &str, completion_promise: Option<&str>) -> String {
    let event_loop_block = match completion_promise {
        Some(promise) => format!(
            r#"event_loop:
  completion_promise: "{}"
"#,
            promise
        ),
        None => String::new(),
    };
    format!(
        r#"{event_loop_block}hats:
  {hat_name}:
    name: "{hat_name}"
    description: "A hat from the dedicated hats file"
    triggers: ["{hat_name}.start"]
    publishes: ["{hat_name}.done"]
    default_publishes: "{hat_name}.done"
    instructions: |
      Do the thing for {hat_name}.
"#,
        event_loop_block = event_loop_block,
        hat_name = hat_name,
    )
}

fn run_config(
    combined: &str,
    extra_flags: &[&str],
    hats: Option<&str>,
    args: &[&str],
) -> std::process::Output {
    let dir = TempDir::new().expect("temp dir");
    let config_path = dir.path().join("ralph.yml");
    fs::write(&config_path, combined).expect("write combined config");
    let mut cmd = common::ralph_command();
    cmd.args(["--color", "never", "--config"])
        .arg(config_path)
        .args(extra_flags);
    if let Some(hats) = hats {
        let hats_path = dir.path().join("hats.yml");
        fs::write(&hats_path, hats).expect("write hats file");
        cmd.arg("--hats").arg(hats_path);
    }
    cmd.args(args)
        .current_dir(dir.path())
        .env("NO_COLOR", "1")
        .output()
        .expect("execute ralph")
}

fn dry_run(prompt: &str) -> [&str; 8] {
    [
        "run",
        "--dry-run",
        "--skip-preflight",
        "--prompt",
        prompt,
        "--backend",
        "claude",
        "--no-tui",
    ]
}

fn parse_hats(stdout: &str) -> serde_json::Value {
    serde_json::from_str(stdout).expect("expected valid JSON from 'hats list --format json'")
}

fn hats_without_config(dir: &TempDir) -> std::process::Command {
    let mut cmd = common::ralph_command();
    cmd.current_dir(dir.path())
        .env_remove("RALPH_CONFIG")
        .env_remove("RALPH_WORKSPACE_ROOT")
        .env_remove("NO_COLOR")
        .env("HOME", dir.path())
        .env("USERPROFILE", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .env("APPDATA", dir.path())
        .env("RUST_LOG", "warn")
        .args(["hats", "list", "--format", "json"]);
    cmd
}

fn run_hats_without_config(flags: &[&str], stderr: std::process::Stdio) -> std::process::Output {
    let dir = TempDir::new().expect("temp dir");
    let out = hats_without_config(&dir)
        .args(flags)
        .stderr(stderr)
        .output()
        .expect("execute ralph");
    assert!(
        out.status.success(),
        "expected success; stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice::<Vec<serde_json::Value>>(&out.stdout)
        .expect("expected only a JSON array on stdout");
    out
}

// ─────────────────────────────────────────────────────────────────────────────
// Tests
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn test_logging_keeps_piped_stdout_valid_json() {
    run_hats_without_config(&[], std::process::Stdio::null());
}

#[cfg(unix)]
#[test]
fn test_logging_auto_color_ignores_terminal_stdout_when_stderr_is_piped() {
    let dir = TempDir::new().unwrap();
    let pty = nix::pty::openpty(None, None).unwrap();
    let out = hats_without_config(&dir)
        .stdout(pty.slave)
        .output()
        .expect("execute ralph");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(stderr.contains("not found, using defaults"), "{stderr}");
    assert!(!out.stderr.contains(&0x1b), "ANSI escape on piped stderr");
}

#[test]
fn test_logging_color_never_warns_only_on_stderr_without_ansi() {
    let out = run_hats_without_config(&["--color", "never"], std::process::Stdio::piped());
    let warning = "not found, using defaults";
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("ralph.yml") && stderr.contains(warning),
        "missing warning; stderr: {stderr}"
    );
    assert!(!String::from_utf8_lossy(&out.stdout).contains(warning));
    assert!(!out.stdout.contains(&0x1b), "ANSI escape on stdout");
    assert!(!out.stderr.contains(&0x1b), "ANSI escape on stderr");
}

/// A combined `-c ralph.yml` that embeds hats must succeed in dry-run without
/// errors.  This verifies the single-file combined config path is healthy.
#[test]
fn test_combined_config_dry_run_succeeds() {
    let out = run_config(
        &combined_config("mybuilder", "LOOP_COMPLETE", "./specs/"),
        &[],
        None,
        &dry_run("hello combined"),
    );

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "expected success; stderr: {stderr}\nstdout: {stdout}"
    );
    assert!(
        stdout.contains("Dry run mode"),
        "expected 'Dry run mode' in stdout; got: {stdout}"
    );
}

/// When `-c combined.yml` contains hats and `-H hats.yml` is also supplied,
/// the hats from `-H` must be the effective hat set (the combined config's
/// embedded hats are replaced).
#[test]
fn test_hats_file_overrides_combined_config_hats() {
    let out = run_config(
        &combined_config("mybuilder", "LOOP_COMPLETE", "./specs/"),
        &[],
        Some(&hats_only_config("myreviewer", None)),
        &["hats", "list", "--format", "json"],
    );

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "expected success; stderr: {stderr}\nstdout: {stdout}"
    );

    // Parse the JSON array
    let hats = parse_hats(&stdout);
    let names: Vec<&str> = hats
        .as_array()
        .expect("hats JSON should be an array")
        .iter()
        .filter_map(|h| h["name"].as_str())
        .collect();

    assert!(
        names.contains(&"myreviewer"),
        "expected 'myreviewer' from hats file; got: {names:?}"
    );
    assert!(
        !names.contains(&"mybuilder"),
        "expected 'mybuilder' to be absent (replaced by hats file); got: {names:?}"
    );
}

/// When `-H hats.yml` provides an `event_loop.completion_promise`, that value
/// takes precedence over the one embedded in the combined `-c`.
#[test]
fn test_hats_file_event_loop_completion_promise_overrides_combined_config() {
    let out = run_config(
        &combined_config("mybuilder", "COMBINED_DONE", "./specs/"),
        &[],
        Some(&hats_only_config("myreviewer", Some("HATS_DONE"))),
        &dry_run("test promise override"),
    );

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "expected success; stderr: {stderr}\nstdout: {stdout}"
    );
    assert!(
        stdout.contains("Completion promise: HATS_DONE"),
        "expected 'Completion promise: HATS_DONE'; got stdout: {stdout}"
    );
    assert!(
        !stdout.contains("COMBINED_DONE"),
        "expected COMBINED_DONE to be absent (overridden by hats file); got: {stdout}"
    );
}

/// Runtime limits (`max_iterations`, `max_runtime_seconds`) should come from
/// core config (`-c`) and not be overridden by hats source (`-H`). Hats may
/// override workflow keys like completion promise, but not runtime caps.
#[test]
fn test_hats_file_does_not_override_runtime_limits_from_combined_config() {
    let out = run_config(
        r#"cli:
  backend: claude
event_loop:
  max_iterations: 10
  max_runtime_seconds: 28800
  completion_promise: "CORE_DONE"
  prompt: "placeholder"
core:
  specs_dir: "./specs/"
hats:
  from_core:
    name: "from_core"
    description: "core hat"
    triggers: ["design.start"]
    publishes: ["CORE_DONE"]
    default_publishes: "CORE_DONE"
    instructions: |
      Core hat
"#,
        &[],
        Some(
            r#"event_loop:
  starting_event: "design.start"
  completion_promise: "HATS_DONE"
  max_iterations: 150
  max_runtime_seconds: 14400
hats:
  from_hats:
    name: "from_hats"
    description: "hats override"
    triggers: ["design.start"]
    publishes: ["HATS_DONE"]
    default_publishes: "HATS_DONE"
    instructions: |
      Hats hat
"#,
        ),
        &dry_run("test runtime precedence"),
    );

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "expected success; stderr: {stderr}\nstdout: {stdout}"
    );
    assert!(
        stdout.contains("Completion promise: HATS_DONE"),
        "expected completion promise from hats; got stdout: {stdout}"
    );
    assert!(
        stdout.contains("Max iterations: 10"),
        "expected max_iterations from core config; got stdout: {stdout}"
    );
    assert!(
        stdout.contains("Max runtime: 28800s"),
        "expected max_runtime_seconds from core config; got stdout: {stdout}"
    );
}

/// A `core.specs_dir=...` CLI override must be applied last (after both `-c`
/// and `-H` are merged), overriding whatever value was in the combined config.
#[test]
fn test_core_specs_dir_cli_override_applies_last() {
    let out = run_config(
        &combined_config("mybuilder", "LOOP_COMPLETE", "./original-specs/"),
        &["--config", "core.specs_dir=./custom-specs/"],
        Some(&hats_only_config("myreviewer", None)),
        &dry_run("test specs_dir override"),
    );

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "expected success; stderr: {stderr}\nstdout: {stdout}"
    );
    assert!(
        stdout.contains("Specs dir: ./custom-specs/"),
        "expected 'Specs dir: ./custom-specs/'; got stdout: {stdout}"
    );
    assert!(
        !stdout.contains("./original-specs/"),
        "expected original specs_dir to be absent; got: {stdout}"
    );
}

/// `-H builtin:<name>` must replace the hats embedded in a combined `-c`, just
/// like a file-based hats source does.
#[test]
fn test_builtin_hats_source_overrides_combined_config_hats() {
    let out = run_config(
        &combined_config("myplanner", "LOOP_COMPLETE", "./specs/"),
        &["--hats", "builtin:code-assist"],
        None,
        &["hats", "list", "--format", "json"],
    );

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "expected success; stderr: {stderr}\nstdout: {stdout}"
    );

    let hats = parse_hats(&stdout);
    let names: Vec<&str> = hats
        .as_array()
        .expect("hats JSON should be an array")
        .iter()
        .filter_map(|h| h["name"].as_str())
        .collect();

    // builtin:code-assist defines builder and reviewer hats with display names
    assert!(
        names.iter().any(|name| name.contains("Builder")),
        "expected builder hat from builtin:code-assist; got: {names:?}"
    );
    assert!(
        names.iter().any(|name| name.contains("Reviewer")),
        "expected reviewer hat from builtin:code-assist; got: {names:?}"
    );

    // The combined config's "myplanner" hat must have been replaced
    assert!(
        !names.contains(&"myplanner"),
        "expected 'myplanner' to be absent (replaced by builtin:code-assist); got: {names:?}"
    );
}
