//! Integration tests verifying `hats.<hat>.timeout` enforces a wall-clock
//! deadline on sequential hat activations (including continuously emitting
//! backends that defeat inactivity timers).

#![cfg(unix)]

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};

use tempfile::TempDir;

fn write_executable(path: &std::path::Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    let mut perms = fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).unwrap();
}

#[test]
fn test_sequential_hat_timeout_cuts_continuously_emitting_backend_and_routes_timeout_event() {
    let dir = TempDir::new().unwrap();
    let counter_file = dir.path().join("calls.txt");
    let backend_script = dir.path().join("fake-backend.sh");

    // Call 1 (worker): emits a bogus event AND keeps printing every 100ms for
    // 6s so an inactivity timer never fires.
    // Call 2 (handler): completes the loop when invoked for worker.timeout.
    write_executable(
        &backend_script,
        &format!(
            r#"set -eu
count=0
if [ -f "{counter}" ]; then
  count="$(cat "{counter}")"
fi
count=$((count + 1))
printf '%s' "$count" > "{counter}"

if [ "$count" -eq 1 ]; then
  "$RALPH_BIN" emit "work.done" "should-be-discarded" >/dev/null 2>&1 || true
  i=0
  while [ "$i" -lt 60 ]; do
    echo "still working tick $i"
    sleep 0.1
    i=$((i + 1))
  done
  exit 0
fi

"$RALPH_BIN" emit "LOOP_COMPLETE" "handled timeout"
"#,
            counter = counter_file.display()
        ),
    );

    let config = format!(
        r#"
cli:
  backend: "custom"
  command: "{}"
  prompt_mode: "stdin"

event_loop:
  starting_event: "work.start"
  completion_promise: "LOOP_COMPLETE"
  max_iterations: 4
  max_consecutive_failures: 3

memories:
  enabled: false
tasks:
  enabled: false

hats:
  worker:
    name: "Worker"
    description: "Loops continuously until wall-clock timeout"
    triggers: ["work.start"]
    publishes: ["work.done"]
    default_publishes: "work.done"
    timeout: 1
    instructions: "Do work."
  handler:
    name: "Timeout Handler"
    description: "Handles worker.timeout"
    triggers: ["worker.timeout"]
    publishes: ["handled.done"]
    timeout: 10
    instructions: "Complete the loop after timeout."
  wrong_next:
    name: "Should Not Run"
    description: "Would run only if discarded work.done leaked"
    triggers: ["work.done"]
    publishes: ["wrong.done"]
    timeout: 10
    instructions: "Should never be activated."
"#,
        backend_script.display()
    );
    fs::write(dir.path().join("ralph.yml"), config).unwrap();

    let started = Instant::now();
    let output = common::ralph_command()
        .current_dir(dir.path())
        .args(["run", "--no-tui", "-p", "trigger timeout"])
        .output()
        .unwrap();
    let elapsed = started.elapsed();

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        elapsed < Duration::from_secs(5),
        "sequential hat timeout: 1 must cut the 6s continuously emitting backend (took {elapsed:?})\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        output.status.success(),
        "loop should continue via worker.timeout handler instead of dying (status={:?})\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status
    );

    let events_out = common::ralph_command()
        .current_dir(dir.path())
        .args(["events", "--format", "json"])
        .output()
        .unwrap();
    let events_text = String::from_utf8_lossy(&events_out.stdout);
    assert!(
        events_text.contains("worker.timeout"),
        "ralph events must record worker.timeout:\n{events_text}\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        !stdout.contains("wrong_next"),
        "timed-out worker's emitted work.done event must be discarded and not activate wrong_next:\n{stdout}"
    );
    assert!(
        stdout.contains("handler"),
        "loop must route worker.timeout to handler:\n{stdout}"
    );
}
