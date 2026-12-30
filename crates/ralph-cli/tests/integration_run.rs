mod common;

use std::path::Path;
use std::process::Output;
use tempfile::TempDir;

fn run_ralph(temp_path: &Path, args: &[&str]) -> Output {
    common::ralph_command()
        .args(args)
        .current_dir(temp_path)
        .output()
        .expect("execute ralph")
}

fn run_ralph_with_home(temp_path: &Path, home_path: &Path, args: &[&str]) -> Output {
    common::ralph_command()
        .args(args)
        .current_dir(temp_path)
        .env("HOME", home_path)
        .env("USERPROFILE", home_path)
        .output()
        .expect("execute ralph")
}

#[test]
fn test_run_dry_run_succeeds() {
    let temp_dir = TempDir::new().expect("temp dir");
    let temp_path = temp_dir.path();

    let output = run_ralph(
        temp_path,
        &[
            "run",
            "--dry-run",
            "--skip-preflight",
            "--prompt",
            "hello world",
            "--completion-promise",
            "done",
            "--max-iterations",
            "1",
            "--backend",
            "claude",
            "--no-tui",
        ],
    );

    assert!(
        output.status.success(),
        "run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Dry run mode"), "stdout: {stdout}");
}

fn dry_run_with_user_defaults(local: Option<&str>) -> Output {
    let temp_dir = TempDir::new().expect("temp dir");
    let home_dir = TempDir::new().expect("temp home");
    let temp_path = temp_dir.path();
    let user_config_dir = home_dir.path().join(".ralph");
    std::fs::create_dir_all(&user_config_dir).expect("create user config dir");
    std::fs::write(
        user_config_dir.join("config.yml"),
        r"
cli:
  backend: claude
event_loop:
  max_iterations: 7
",
    )
    .expect("write user config");

    if let Some(config) = local {
        std::fs::write(temp_path.join("ralph.yml"), config).expect("write local config");
    }
    run_ralph_with_home(
        temp_path,
        home_dir.path(),
        &[
            "run",
            "--dry-run",
            "--skip-preflight",
            "--prompt",
            "hello world",
            "--no-tui",
        ],
    )
}

#[test]
fn test_run_dry_run_uses_user_scoped_config_defaults() {
    let output = dry_run_with_user_defaults(None);
    assert!(
        output.status.success(),
        "run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Backend: claude"), "stdout: {stdout}");
    assert!(stdout.contains("Max iterations: 7"), "stdout: {stdout}");
    assert!(!stdout.contains("Warnings:"), "stdout: {stdout}");
}

#[test]
fn dry_run_summarizes_the_validation_warnings_it_emits() {
    let output = dry_run_with_user_defaults(Some("archive_prompts: true\nenable_metrics: true\n"));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stderr: {stderr}");
    assert!(stderr.contains("Warning [archive_prompts]"), "{stderr}");
    assert!(stderr.contains("Warning [enable_metrics]"), "{stderr}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.lines().any(|line| line.trim() == "Warnings: 2"),
        "{stdout}"
    );
}

#[test]
fn test_run_dry_run_local_config_overrides_user_scoped_defaults() {
    let output = dry_run_with_user_defaults(Some(
        r"
cli:
  backend: gemini
event_loop:
  max_iterations: 3
",
    ));
    assert!(
        output.status.success(),
        "run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Backend: gemini"), "stdout: {stdout}");
    assert!(stdout.contains("Max iterations: 3"), "stdout: {stdout}");
}

fn make_executable(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(path).expect("metadata").permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(path, permissions).expect("set executable permissions");
    }
}

fn write_hook(temp_path: &Path, scope: &str, message: &str) -> std::path::PathBuf {
    let marker = temp_path.join(format!("{scope}-hook-ran.txt"));
    let script = temp_path.join(format!("{scope}-hook.sh"));
    std::fs::write(
        &script,
        format!("#!/bin/sh\nprintf '{message}' > \"{}\"\n", marker.display()),
    )
    .expect("write hook script");
    make_executable(&script);
    marker
}

fn run_hook_smoke(temp_path: &Path, prompt: &str, local_hooks: &str) -> Output {
    let home_dir = TempDir::new().expect("temp home");
    let user_config_dir = home_dir.path().join(".ralph");
    std::fs::create_dir_all(&user_config_dir).expect("create user config dir");

    let backend_script = temp_path.join("backend-complete.sh");
    std::fs::write(
        &backend_script,
        format!(
            "#!/bin/sh\ncat >/dev/null\n\"{}\" emit LOOP_COMPLETE smoke-done\n",
            env!("CARGO_BIN_EXE_ralph")
        ),
    )
    .expect("write backend script");

    make_executable(&backend_script);
    std::fs::write(
        user_config_dir.join("config.yml"),
        r#"
hooks:
  enabled: true
  events:
    pre.loop.start:
      - name: global-hook
        command: ["./global-hook.sh"]
        on_error: warn
"#,
    )
    .expect("write user config");

    std::fs::write(
        temp_path.join("ralph.yml"),
        format!(
            r#"
cli:
  backend: custom
  command: "./backend-complete.sh"
  prompt_mode: stdin
{local_hooks}event_loop:
  max_iterations: 3
  max_runtime_seconds: 10
"#
        ),
    )
    .expect("write local config");
    run_ralph_with_home(
        temp_path,
        home_dir.path(),
        &["run", "--no-tui", "--prompt", prompt],
    )
}

#[test]
fn test_run_smoke_executes_user_scoped_hook_during_real_loop() {
    let temp_dir = TempDir::new().expect("temp dir");
    let temp_path = temp_dir.path();
    let hook_marker = write_hook(temp_path, "global", "hook ran");
    let output = run_hook_smoke(temp_path, "smoke test", "");
    assert!(
        output.status.success(),
        "run failed: {}\nstdout:{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        hook_marker.exists(),
        "expected global hook marker at {}",
        hook_marker.display()
    );
}

#[test]
fn test_run_smoke_local_hook_overrides_user_scoped_hook_during_real_loop() {
    let temp_dir = TempDir::new().expect("temp dir");
    let temp_path = temp_dir.path();
    let global_marker = write_hook(temp_path, "global", "global hook ran");
    let local_marker = write_hook(temp_path, "local", "local hook ran");
    let output = run_hook_smoke(
        temp_path,
        "smoke override test",
        r#"hooks:
  enabled: true
  events:
    pre.loop.start:
      - name: local-hook
        command: ["./local-hook.sh"]
        on_error: warn
"#,
    );
    assert!(
        output.status.success(),
        "run failed: {}\nstdout:{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        local_marker.exists(),
        "expected local hook marker at {}",
        local_marker.display()
    );
    assert!(
        !global_marker.exists(),
        "did not expect global hook marker at {}",
        global_marker.display()
    );
}

#[cfg(unix)]
fn autonomous_run(temp_path: &Path, prompt: &str) -> Output {
    run_ralph(
        temp_path,
        &[
            "run",
            "--autonomous",
            "--skip-preflight",
            "--prompt",
            prompt,
        ],
    )
}

#[cfg(unix)]
const COMPLETION_LIMITS: &str = "  max_iterations: 5\n  max_runtime_seconds: 60";
#[cfg(unix)]
const HANDOFF_LIMITS: &str =
    "  max_iterations: 3\n  max_runtime_seconds: 60\n  max_consecutive_failures: 1";

#[cfg(unix)]
fn write_event_config(temp_path: &Path, script: &str, limits: &str) {
    std::fs::write(
        temp_path.join("ralph.yml"),
        format!(
            r#"
cli:
  backend: custom
  command: "./{script}"
  prompt_mode: stdin
event_loop:
  completion_promise: "LOOP_COMPLETE"
{limits}
adapters:
  custom:
    timeout: 30
"#
        ),
    )
    .expect("write config");
}

#[cfg(unix)]
#[test]
fn test_run_autonomous_mode_does_not_apply_adapter_wall_clock_timeout() {
    let temp_dir = TempDir::new().expect("temp dir");
    let temp_path = temp_dir.path();
    let backend_script = temp_path.join("slow-complete.sh");

    std::fs::write(
        &backend_script,
        format!(
            "#!/bin/sh\ncat >/dev/null\nprintf 'heartbeat-1\\n'\nsleep 0.4\nprintf 'heartbeat-2\\n'\nsleep 0.4\nprintf 'heartbeat-3\\n'\nsleep 0.4\n\"{}\" emit LOOP_COMPLETE autonomous-done\n",
            env!("CARGO_BIN_EXE_ralph")
        ),
    )
    .expect("write backend script");

    make_executable(&backend_script);

    std::fs::write(
        temp_path.join("ralph.yml"),
        r#"
cli:
  backend: custom
  command: "./slow-complete.sh"
  prompt_mode: stdin
adapters:
  claude:
    timeout: 1
event_loop:
  completion_promise: "LOOP_COMPLETE"
  max_iterations: 1
  max_runtime_seconds: 10
"#,
    )
    .expect("write config");

    let output = autonomous_run(temp_path, "slow autonomous test");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stdout.contains("heartbeat-3"),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stdout.contains("Event emitted: LOOP_COMPLETE"),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        !stderr.contains("Execution inactivity timeout reached, sending SIGTERM"),
        "stderr: {stderr}"
    );
}

/// `hats.<hat>.timeout` bounds elapsed time on the sequential path too.
///
/// The backend streams a line every 100 ms for about ten seconds, so the
/// inactivity timer cannot fire — only an elapsed-time cap can end this
/// activation early. Without one the hat streams for the backend's full run,
/// which is what the elapsed assertion below rejects.
#[cfg(unix)]
#[test]
fn test_run_sequential_hat_timeout_cuts_a_continuously_emitting_activation() {
    use std::time::{Duration, Instant};

    let temp_dir = TempDir::new().expect("temp dir");
    let temp_path = temp_dir.path();
    let backend_script = temp_path.join("endless-heartbeat.sh");
    let activation_counter = temp_path.join("activation-count");

    std::fs::write(
        &backend_script,
        format!(
            "#!/bin/sh\nset -eu\ncat >/dev/null\ncounter=\"{}\"\nn=0\nif [ -f \"$counter\" ]; then n=$(cat \"$counter\"); fi\nn=$((n + 1))\nprintf '%s\\n' \"$n\" > \"$counter\"\ni=0\nwhile [ \"$i\" -lt 100 ]; do\n  printf 'endless-heartbeat\\n'\n  sleep 0.1\n  i=$((i + 1))\ndone\n",
            activation_counter.display()
        ),
    )
    .expect("write backend script");
    make_executable(&backend_script);

    std::fs::write(
        temp_path.join("ralph.yml"),
        r#"
cli:
  backend: custom
  command: "./endless-heartbeat.sh"
  prompt_mode: stdin
event_loop:
  completion_promise: "LOOP_COMPLETE"
  starting_event: work.start
  max_iterations: 5
  max_runtime_seconds: 30
  max_consecutive_failures: 1
hats:
  worker:
    name: Worker
    description: Streams output until the hat timeout cuts it
    triggers: ["work.start"]
    publishes: ["work.done"]
    timeout: 1
    instructions: |
      Keep working.
"#,
    )
    .expect("write config");

    let started = Instant::now();
    let output = autonomous_run(temp_path, "endless sequential activation");
    let elapsed = started.elapsed();

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stdout.contains("endless-heartbeat"),
        "the backend must stream output for the test to be meaningful\nstdout:{stdout}\nstderr:{stderr}"
    );
    assert!(
        elapsed < Duration::from_secs(6),
        "a `timeout: 1` hat must be cut at about 1 s even while it keeps emitting, \
         not stream for the backend's full run; elapsed={elapsed:?}\n\
         stdout:{stdout}\nstderr:{stderr}"
    );
    let activations = std::fs::read_to_string(&activation_counter).expect("read activation count");
    assert_eq!(
        activations.trim(),
        "1",
        "the cut activation must not be retried past `max_consecutive_failures: 1`; \
         stdout:{stdout}\nstderr:{stderr}"
    );
}

#[cfg(unix)]
#[test]
fn test_run_text_backend_exits_promptly_after_event_emitted_even_if_backend_lingers() {
    use std::time::{Duration, Instant};

    let temp_dir = TempDir::new().expect("temp dir");
    let temp_path = temp_dir.path();
    let backend_script = temp_path.join("emit-then-hang.sh");

    std::fs::write(
        &backend_script,
        format!(
            "#!/bin/sh\ncat >/dev/null\n\"{}\" emit LOOP_COMPLETE lingering-done\ntrap '' TERM\nsleep 30\n",
            env!("CARGO_BIN_EXE_ralph")
        ),
    )
    .expect("write backend script");

    make_executable(&backend_script);

    write_event_config(temp_path, "emit-then-hang.sh", COMPLETION_LIMITS);

    let started = Instant::now();
    let output = autonomous_run(temp_path, "emit completion and stop promptly");
    let elapsed = started.elapsed();

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "run failed: {stderr}\nstdout:{stdout}"
    );
    assert!(
        stdout.contains("Event emitted: LOOP_COMPLETE"),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        elapsed < Duration::from_secs(10),
        "loop should terminate shortly after event emission, not wait for the full backend timeout; elapsed={elapsed:?}\nstdout:{stdout}\nstderr:{stderr}"
    );
}

#[cfg(unix)]
#[test]
fn test_run_text_backend_exits_promptly_after_event_emitted_even_if_backend_keeps_logging() {
    use std::time::{Duration, Instant};

    let temp_dir = TempDir::new().expect("temp dir");
    let temp_path = temp_dir.path();
    let backend_script = temp_path.join("emit-then-heartbeat.sh");

    std::fs::write(
        &backend_script,
        format!(
            "#!/bin/sh\ncat >/dev/null\n\"{}\" emit LOOP_COMPLETE noisy-done\ntrap '' TERM\nwhile :; do\n  printf 'heartbeat-after-event\\n'\n  sleep 1\ndone\n",
            env!("CARGO_BIN_EXE_ralph")
        ),
    )
    .expect("write backend script");

    make_executable(&backend_script);

    write_event_config(temp_path, "emit-then-heartbeat.sh", COMPLETION_LIMITS);

    let started = Instant::now();
    let output = autonomous_run(
        temp_path,
        "emit completion and stop promptly even if the backend keeps logging",
    );
    let elapsed = started.elapsed();

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "run failed: {stderr}\nstdout:{stdout}"
    );
    assert!(
        stdout.contains("Event emitted: LOOP_COMPLETE"),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stdout.contains("heartbeat-after-event"),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        elapsed < Duration::from_secs(10),
        "loop should terminate after a fixed post-event grace period even if the backend keeps logging; elapsed={elapsed:?}\nstdout:{stdout}\nstderr:{stderr}"
    );
}

#[test]
fn test_run_continue_requires_scratchpad() {
    let temp_dir = TempDir::new().expect("temp dir");
    let temp_path = temp_dir.path();

    let output = run_ralph(
        temp_path,
        &["run", "--continue", "--dry-run", "--skip-preflight"],
    );

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Cannot continue: scratchpad not found"),
        "stderr: {stderr}"
    );
}

#[cfg(unix)]
#[test]
fn test_run_post_event_handoff_does_not_count_as_consecutive_failure() {
    let temp_dir = TempDir::new().expect("temp dir");
    let temp_path = temp_dir.path();
    let backend_script = temp_path.join("post-event-handoff.sh");
    let counter_path = temp_path.join("handoff-count");

    std::fs::write(
        &backend_script,
        format!(
            "#!/bin/sh\nset -eu\ncat >/dev/null\ncounter_file=\"{}\"\ncount=0\nif [ -f \"$counter_file\" ]; then\n  count=$(cat \"$counter_file\")\nfi\ncount=$((count + 1))\nprintf '%s\\n' \"$count\" > \"$counter_file\"\ncase \"$count\" in\n  1)\n    \"{}\" emit \"handoff.$count\" \"step-$count\"\n    sleep 30\n    ;;\n  *)\n    printf 'LOOP_COMPLETE\\n'\n    ;;\nesac\n",
            counter_path.display(),
            env!("CARGO_BIN_EXE_ralph")
        ),
    )
    .expect("write backend script");

    make_executable(&backend_script);

    write_event_config(temp_path, "post-event-handoff.sh", HANDOFF_LIMITS);

    let output = autonomous_run(temp_path, "exercise a post-event handoff");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let handoff_count = std::fs::read_to_string(&counter_path).expect("read handoff counter");

    assert_eq!(
        handoff_count.trim(),
        "2",
        "a valid post-event handoff must not trip the consecutive-failure circuit breaker.\n\
         stdout:\n{stdout}\n\
         stderr:\n{stderr}"
    );
    assert!(
        output.status.success(),
        "loop should complete successfully after the handoff.\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[cfg(unix)]
#[test]
fn test_run_post_event_text_without_jsonl_still_counts_as_failure() {
    let temp_dir = TempDir::new().expect("temp dir");
    let temp_path = temp_dir.path();
    let backend_script = temp_path.join("fake-post-event-handoff.sh");
    let counter_path = temp_path.join("fake-handoff-count");

    std::fs::write(
        &backend_script,
        format!(
            "#!/bin/sh\n\
             set -eu\n\
             cat >/dev/null\n\
             counter_file=\"{}\"\n\
             count=0\n\
             if [ -f \"$counter_file\" ]; then\n\
               count=$(cat \"$counter_file\")\n\
             fi\n\
             count=$((count + 1))\n\
             printf '%s\n' \"$count\" > \"$counter_file\"\n\
             case \"$count\" in\n\
               1)\n\
                 printf 'Event emitted: fake.%s\n' \"$count\"\n\
                 sleep 30\n\
                 ;;\n\
               *)\n\
                 printf 'LOOP_COMPLETE\n'\n\
                 ;;\n\
             esac\n",
            counter_path.display(),
        ),
    )
    .expect("write backend script");

    make_executable(&backend_script);

    write_event_config(temp_path, "fake-post-event-handoff.sh", HANDOFF_LIMITS);

    let output = autonomous_run(temp_path, "exercise fake post-event handoffs");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let handoff_count = std::fs::read_to_string(&counter_path).expect("read handoff counter");

    assert_eq!(
        handoff_count.trim(),
        "1",
        "text that merely claims an event was emitted must not bypass failure accounting.\n\
         stdout:\n{stdout}\n\
         stderr:\n{stderr}"
    );
    assert_eq!(
        output.status.code(),
        Some(1),
        "a fake post-event handoff should still trip consecutive_failures.\n\
         stdout:\n{stdout}\n\
         stderr:\n{stderr}"
    );
}

#[test]
fn test_termination_hook_reports_executed_hat_not_coordinator() {
    // The terminal event (LOOP_COMPLETE) has no subscribing hat, so the
    // pending-derived active hat resolves to the coordinator id. A
    // pre.loop.complete hook must still observe which hat actually
    // executed last — here the builder, which emits completion.
    let temp_dir = TempDir::new().expect("temp dir");
    // Isolated home: a developer's user-level Ralph configuration must not
    // affect the hats, hooks, or backends under test.
    let home_dir = TempDir::new().expect("temp home");
    let temp_path = temp_dir.path();
    let payload_log = temp_path.join("termination-payload.jsonl");
    let backend_script = temp_path.join("backend.sh");

    std::fs::write(
        &backend_script,
        format!(
            "#!/bin/sh\ncat >/dev/null\nn=$(cat counter 2>/dev/null || echo 0)\nn=$((n + 1))\necho \"$n\" > counter\nif [ \"$n\" = 1 ]; then\n  \"{}\" emit plan.ready first\nelse\n  \"{}\" emit LOOP_COMPLETE done\nfi\n",
            env!("CARGO_BIN_EXE_ralph"),
            env!("CARGO_BIN_EXE_ralph"),
        ),
    )
    .expect("write backend script");

    make_executable(&backend_script);

    std::fs::write(
        temp_path.join("ralph.yml"),
        format!(
            r#"
cli:
  backend: custom
  command: "./backend.sh"
  prompt_mode: stdin
event_loop:
  completion_promise: LOOP_COMPLETE
  max_iterations: 5
  max_runtime_seconds: 60
hooks:
  enabled: true
  events:
    pre.loop.complete:
      - name: payload-recorder
        command: ["sh", "-c", "cat > \"{}\""]
        on_error: warn
hats:
  planner:
    name: Planner
    description: Plans work
    triggers: [work.start]
    publishes: [plan.ready]
  builder:
    name: Builder
    description: Builds work
    triggers: [plan.ready]
    publishes: [build.done]
"#,
            payload_log.display()
        ),
    )
    .expect("write local config");

    let output = run_ralph_with_home(
        temp_path,
        home_dir.path(),
        &["run", "--no-tui", "--prompt", "provenance"],
    );
    assert!(
        output.status.success(),
        "run failed: {}\nstdout:{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );

    let raw = std::fs::read_to_string(&payload_log).expect("read recorded payload");
    let payload: serde_json::Value = serde_json::from_str(raw.trim()).expect("parse payload");
    assert_eq!(
        payload["context"]["active_hat"],
        serde_json::json!("builder"),
        "termination hook must report the executed hat, got: {payload}"
    );
}
