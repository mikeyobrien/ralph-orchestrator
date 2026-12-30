//! Deterministic end-to-end integration test for BUG 1 + BUG 3:
//! `verify_gate --fanout-aspects` -> `2x verifier` (`concurrency: 2`,
//! `isolation: read_only`, `enforce_hat_scope: true`) -> `aspect.passed x 2`
//! -> `verdict` (`ralph factory verdict`) -> `review.passed` -> `LOOP_COMPLETE`
//! with zero `*.scope_violation` events.

#[cfg(unix)]
#[test]
fn wave_fanout_aspects_under_enforce_hat_scope_completes_with_zero_violations() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    let tmp = tempfile::TempDir::new().unwrap();
    let root = tmp.path();

    // Minimal clean Node repo so `ralph factory verify --fanout-aspects` goes green.
    fs::write(root.join(".gitignore"), "node_modules/\n.ralph/\n").unwrap();
    fs::write(
        root.join("AGENTS.md"),
        "# AGENTS\n- Stack: Node\n- Test: npm test\n",
    )
    .unwrap();
    fs::write(
        root.join("PROMPT.md"),
        "Verify add(2, 3) == 5.\n",
    )
    .unwrap();
    fs::write(
        root.join("package.json"),
        r#"{"name":"scope-demo","type":"module","scripts":{"test":"node --test"}}"#,
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join("test")).unwrap();
    fs::write(
        root.join("src/index.mjs"),
        "export const add = (a, b) => a + b;\n",
    )
    .unwrap();
    fs::write(
        root.join("test/index.test.mjs"),
        "import test from 'node:test';\nimport assert from 'node:assert/strict';\nimport { add } from '../src/index.mjs';\ntest('add', () => assert.equal(add(2, 3), 5));\n",
    )
    .unwrap();

    Command::new("git")
        .args(["init", "-q"])
        .current_dir(root)
        .status()
        .unwrap();
    Command::new("git")
        .args(["config", "user.email", "test@example.com"])
        .current_dir(root)
        .status()
        .unwrap();
    Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(root)
        .status()
        .unwrap();
    Command::new("git")
        .args(["add", "-A"])
        .current_dir(root)
        .status()
        .unwrap();
    Command::new("git")
        .args(["commit", "-q", "-m", "init"])
        .current_dir(root)
        .status()
        .unwrap();

    let ralph_bin = env!("CARGO_BIN_EXE_ralph");

    // Fake CLI verifier backend emitting `aspect.passed` for each worker.
    let fake_worker = root.join("fake-verifier.sh");
    fs::write(
        &fake_worker,
        format!(
            "#!/usr/bin/env bash\nset -euo pipefail\n\
             \"{ralph_bin}\" emit \"aspect.passed\" \"aspect-$RALPH_WAVE_INDEX passed; Compass: n/a\"\n"
        ),
    )
    .unwrap();
    let mut perms = fs::metadata(&fake_worker).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&fake_worker, perms).unwrap();

    let config = format!(
        r#"
event_loop:
  prompt_file: PROMPT.md
  starting_event: verify.ready
  completion_promise: LOOP_COMPLETE
  cancellation_promise: loop.cancel
  required_events: [review.passed]
  enforce_hat_scope: true
  max_iterations: 8
  max_script_runs: 8
  max_runtime_seconds: 120
cli:
  backend: custom
  command: "{}"
  prompt_mode: arg
  output_format: text
core:
  scratchpad: {{ enabled: false }}
gates:
  - event: LOOP_COMPLETE
    blocked: verify.blocked
    requires:
      - command: ["{ralph_bin}", "factory", "gate"]
        timeout: 60
hats:
  verify_gate:
    name: Verify Gate
    description: Runs deterministic factory verify and fans out aspect waves.
    triggers: [verify.ready]
    publishes: [checks.green, verify.blocked]
    max_activations: 3
    timeout: 60
    run: ["{ralph_bin}", "factory", "verify", "--fanout-aspects"]
  verifier:
    name: Parallel Aspect Verifier
    description: Runs assigned aspect verification in parallel read-only mode.
    triggers: [checks.green]
    publishes: [aspect.passed, aspect.slice_passed, aspect.rejected]
    default_publishes: aspect.rejected
    max_activations: 3
    timeout: 60
    concurrency: 2
    isolation: read_only
    disallowed_tools: [Edit, Write]
    instructions: "Audit assigned aspect."
  verdict:
    name: Verifier Aggregator
    description: Strict wave-join veto_on_fail aggregator for aspect results.
    triggers: [aspect.passed, aspect.slice_passed, aspect.rejected]
    publishes: [review.passed, slice.passed, verify.rejected, LOOP_COMPLETE]
    default_publishes: verify.rejected
    max_activations: 3
    timeout: 30
    aggregate:
      mode: veto_on_fail
      cancel_remaining: true
      timeout: 60
    run: ["{ralph_bin}", "factory", "verdict"]
"#,
        fake_worker.display()
    );
    fs::write(root.join("ralph.yml"), config).unwrap();

    let output = Command::new(ralph_bin)
        .args(["run", "-c", "ralph.yml"])
        .current_dir(root)
        .output()
        .expect("run ralph loop");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let events_path = fs::read_to_string(root.join(".ralph/current-events"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(|rel| {
            let p = std::path::PathBuf::from(&rel);
            if p.is_absolute() { p } else { root.join(p) }
        })
        .unwrap_or_else(|| root.join(".ralph/events.jsonl"));
    let events_text = fs::read_to_string(&events_path).unwrap_or_default();

    assert!(
        output.status.success(),
        "ralph run failed (status={:?})\nstdout:\n{stdout}\nstderr:\n{stderr}\nevents:\n{events_text}",
        output.status
    );
    assert!(
        !events_text.contains("scope_violation"),
        "expected ZERO scope_violation events, got:\n{events_text}"
    );
    assert!(
        events_text.contains("\"aspect.passed\""),
        "expected aspect.passed events:\n{events_text}"
    );
    let aspect_passed_count = events_text
        .lines()
        .filter(|l| l.contains("\"topic\":\"aspect.passed\"") || l.contains("\"topic\": \"aspect.passed\""))
        .count();
    assert_eq!(
        aspect_passed_count, 2,
        "expected exactly 2 aspect.passed events:\n{events_text}"
    );
    assert!(
        events_text.contains("\"review.passed\""),
        "expected review.passed:\n{events_text}"
    );
    assert!(
        events_text.contains("\"LOOP_COMPLETE\""),
        "expected LOOP_COMPLETE:\n{events_text}"
    );
}
