use super::checks::{
    find_unsafe_html_interpolation, has_unsafe_sql_interpolation, run_gate, run_probe, run_verify,
};
use super::detect::{FactoryMode, compass_present, detect_mode, discover_stack};
use super::init::scaffold_factory;
use super::invariants::{
    INV_HELPERS_REL, ensure_node_helpers, run_dispute_gate, run_red_gate, sha256_bytes,
    strip_js_comments, validate_invariant_source,
};
use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

fn git_init_commit(dir: &Path) {
    Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir)
        .status()
        .expect("git init");
    Command::new("git")
        .args(["config", "user.email", "test@example.com"])
        .current_dir(dir)
        .status()
        .expect("git email");
    Command::new("git")
        .args(["config", "user.name", "Test User"])
        .current_dir(dir)
        .status()
        .expect("git name");
    Command::new("git")
        .args(["add", "-A"])
        .current_dir(dir)
        .status()
        .expect("git add");
    Command::new("git")
        .args(["commit", "-q", "-m", "init"])
        .current_dir(dir)
        .status()
        .expect("git commit");
}

fn write_clean_node_repo(dir: &Path, with_compass: bool) {
    fs::write(dir.join(".gitignore"), "node_modules/\n.ralph/\n").unwrap();
    fs::write(
        dir.join("AGENTS.md"),
        "# AGENTS\n- Stack: Node\n- Test: npm test\n",
    )
    .unwrap();
    if with_compass {
        fs::write(dir.join("COMPASS.md"), "# COMPASS\n## Goals\n- Clean\n").unwrap();
    }
    fs::write(
        dir.join("package.json"),
        r#"{"name":"demo","type":"module","scripts":{"test":"node --test"}}"#,
    )
    .unwrap();
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::create_dir_all(dir.join("test")).unwrap();
    fs::write(
        dir.join("src/index.mjs"),
        "export const add = (a, b) => a + b;\n",
    )
    .unwrap();
    fs::write(
        dir.join("test/index.test.mjs"),
        "import test from 'node:test';\nimport assert from 'node:assert/strict';\nimport { add } from '../src/index.mjs';\ntest('add', () => assert.equal(add(2, 3), 5));\n",
    )
    .unwrap();
}

#[test]
fn scaffold_refuses_clobber_and_overwrites_with_force() {
    let dir = TempDir::new().unwrap();
    let outcome = scaffold_factory(dir.path(), false, false, false).expect("initial scaffold");
    assert_eq!(outcome.preset_name, "software-factory");
    assert!(
        outcome.compass_lines <= 30,
        "lines={}",
        outcome.compass_lines
    );
    assert!(
        outcome.config_lines <= 18,
        "ralph.yml lines={}",
        outcome.config_lines
    );
    let compass = fs::read_to_string(dir.path().join("COMPASS.md")).unwrap();
    assert!(compass.contains("## Goals"));
    assert!(compass.contains("## 1-Year North Star"));
    assert!(compass.contains("## Protected Seams"));
    assert!(compass.contains("## Anti-YAGNI Boundary"));

    let config = fs::read_to_string(dir.path().join("ralph.yml")).unwrap();
    assert!(config.contains("factory:"));
    assert!(config.contains("invariants: false"));
    assert!(config.contains("parallel_verify: false"));
    assert!(config.contains("planning: inline"));
    assert!(config.contains("guardrails:"));
    assert!(config.contains("Fix root causes"));

    let mut parsed = ralph_core::RalphConfig::parse_yaml(&config).expect("sugar parses");
    parsed.normalize();
    let warnings = parsed.validate().expect("sugar validates");
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(parsed.hats.len(), 5);
    assert!(!parsed.hats.contains_key("build_planner"));
    assert_eq!(parsed.gates.len(), 1);
    assert_eq!(parsed.gates[0].event, "LOOP_COMPLETE");
    assert_eq!(
        parsed.core.guardrails[0],
        "Fix root causes; never weaken tests, add skips/suppressions, hardcode secrets, or leave stray files."
    );
    assert_eq!(parsed.core.guardrails.len(), 3);

    fs::write(dir.path().join("COMPASS.md"), "custom\n").unwrap();
    assert!(scaffold_factory(dir.path(), true, false, false).is_err());
    assert_eq!(
        fs::read_to_string(dir.path().join("COMPASS.md")).unwrap(),
        "custom\n"
    );

    let inv = scaffold_factory(dir.path(), true, true, true).expect("force overwrite");
    assert_eq!(inv.preset_name, "software-factory-invariants-swarm");
    let inv_cfg = fs::read_to_string(dir.path().join("ralph.yml")).unwrap();
    assert!(inv_cfg.contains("invariants: true"));
    assert!(inv_cfg.contains("parallel_verify: true"));
    let mut parsed_inv = ralph_core::RalphConfig::parse_yaml(&inv_cfg).expect("inv sugar parses");
    parsed_inv.normalize();
    let inv_warnings = parsed_inv.validate().expect("inv sugar validates");
    assert!(inv_warnings.is_empty(), "{inv_warnings:?}");
    assert_eq!(parsed_inv.hats.len(), 9);
    assert!(parsed_inv.hats.contains_key("verdict"));
    assert_eq!(parsed_inv.gates.len(), 1);
}

#[test]
fn detect_mode_handles_container_maintenance_and_blood() {
    let empty = TempDir::new().unwrap();
    assert_eq!(detect_mode(empty.path(), None), FactoryMode::Container);
    assert_eq!(
        detect_mode(empty.path(), Some("codebase")),
        FactoryMode::Codebase
    );

    let maint = TempDir::new().unwrap();
    fs::create_dir_all(maint.path().join(".git")).unwrap();
    fs::write(
        maint.path().join("PROMPT.md"),
        "Sanitize the git history by scrubbing exposed HF_TOKEN values.",
    )
    .unwrap();
    assert_eq!(detect_mode(maint.path(), None), FactoryMode::Container);

    fs::write(
        maint.path().join("PROMPT.md"),
        "Sanitize the git repo and add unit tests for the REST API endpoint.",
    )
    .unwrap();
    assert_eq!(detect_mode(maint.path(), None), FactoryMode::Codebase);

    let blood = TempDir::new().unwrap();
    fs::write(blood.path().join("package.blood"), "name = \"demo\"\n").unwrap();
    assert_eq!(detect_mode(blood.path(), None), FactoryMode::Codebase);
    let _ = discover_stack(blood.path(), false, false);
}

#[test]
fn sql_and_html_static_scanners_match_v25_rules() {
    assert!(!has_unsafe_sql_interpolation(
        "db.prepare(`SELECT ${USER_COLUMNS} FROM users WHERE id = ?`);"
    ));
    assert!(has_unsafe_sql_interpolation(
        "db.prepare(`SELECT ${userCols} FROM users WHERE id = ?`);"
    ));
    assert!(has_unsafe_sql_interpolation(
        "db.exec(`DELETE FROM users WHERE id = ${USER_ID}`);"
    ));
    assert!(has_unsafe_sql_interpolation(
        "db.query(`SELECT ${USER_COLUMNS} FROM users WHERE id = ${id}`);"
    ));

    assert!(
        find_unsafe_html_interpolation(
            "const s = `<li class=\"${done ? 'active' : 'idle'}\">${escapeHtml(name)}</li>`;"
        )
        .is_none()
    );
    assert!(find_unsafe_html_interpolation("const s = `<p>${userName}</p>`;").is_some());
}

#[test]
fn probe_detects_optional_compass_and_mature_agents_md() {
    let greenfield = TempDir::new().unwrap();
    fs::write(greenfield.path().join("package.json"), "{}").unwrap();
    let res = run_probe(greenfield.path(), None, None, false);
    assert_eq!(res.event_topic, "upgrade.needed");
    assert_eq!(res.report.compass_present, Some(false));
    assert!(res.report.failures.iter().any(|f| f.contains("greenfield")));

    let mature = TempDir::new().unwrap();
    write_clean_node_repo(mature.path(), true);
    let long_agents = (1..=65)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(mature.path().join("AGENTS.md"), &long_agents).unwrap();
    git_init_commit(mature.path());
    assert!(compass_present(mature.path()));

    let res = run_probe(mature.path(), None, None, false);
    assert_eq!(res.event_topic, "upgrade.passed", "{:?}", res.report);
    assert_eq!(res.report.compass_present, Some(true));
    assert_eq!(res.report.stack, Some("node"));
    assert!(
        res.report
            .warnings
            .iter()
            .any(|w| w.contains("mature repo"))
    );
}

#[test]
fn verify_and_gate_block_untracked_skip_marker_and_allow_safe_patterns() {
    let dir = TempDir::new().unwrap();
    write_clean_node_repo(dir.path(), false);
    fs::write(
        dir.path().join("src/index.mjs"),
        "export const add = (a, b) => a + b;\nexport const COLS = 'a, b';\nexport const q = (db) => db.prepare(`SELECT ${COLS} FROM t WHERE id = ?`);\nexport const html = (ok, esc) => `<p class=\"${ok ? 'ok' : 'bad'}\">${escapeHtml(esc)}</p>`;\n",
    )
    .unwrap();
    git_init_commit(dir.path());

    let ver = run_verify(dir.path(), None, None, false);
    assert_eq!(ver.event_topic, "checks.green", "{:?}", ver.report);
    let gate = run_gate(dir.path(), None, None, false);
    assert!(gate.is_ok(), "{gate:?}");

    fs::write(
        dir.path().join("test/extra.test.mjs"),
        "import test from 'node:test';\ntest('s', (t) => { t.skip('later'); });\n",
    )
    .unwrap();
    let ver2 = run_verify(dir.path(), None, None, false);
    assert_eq!(ver2.event_topic, "verify.blocked");
    assert!(
        ver2.report
            .failures
            .iter()
            .any(|f| f.contains("untracked test file"))
    );
    assert!(run_gate(dir.path(), None, None, false).is_err());
}

#[test]
fn invariant_source_validation_allows_pkg_keys_but_rejects_mocks_and_closed_exports() {
    let clean = strip_js_comments(
        r"
        import assert from 'node:assert/strict';
        // Object.keys(mod).sort() inside comment is ignored
        const mod = await import('../src/index.mjs');
        const pkg = JSON.parse('{}');
        assert.equal(typeof mod.add, 'function');
        assert.deepEqual(Object.keys(pkg.dependencies), []);
        ",
    );
    assert!(validate_invariant_source(&clean).is_empty(), "{clean}");

    let mocked = strip_js_comments(
        "import { mock } from 'node:test';\nimport assert from 'node:assert/strict';\nimport('../x.mjs');\nassert.ok(mock);\n",
    );
    assert!(
        validate_invariant_source(&mocked)
            .iter()
            .any(|f| f.contains("node:test mock"))
    );

    let closed_sort = strip_js_comments(
        "import * as mod from '../src/index.mjs';\nimport assert from 'node:assert/strict';\nassert.deepEqual(Object.keys(mod).sort(), ['add']);\n",
    );
    assert!(
        validate_invariant_source(&closed_sort)
            .iter()
            .any(|f| f.contains("closed exact-export equality"))
    );

    let closed_reflect = strip_js_comments(
        "const api = await import('../src/index.mjs');\nimport assert from 'node:assert/strict';\nassert.equal(Reflect.ownKeys(api).length, 1);\n",
    );
    assert!(
        validate_invariant_source(&closed_reflect)
            .iter()
            .any(|f| f.contains("closed exact-export equality"))
    );
}

#[test]
fn invariant_red_dispute_verify_and_gate_lifecycle() {
    let dir = TempDir::new().unwrap();
    write_clean_node_repo(dir.path(), true);
    let inv_dir = dir.path().join(".ralph-invariants");
    fs::create_dir_all(&inv_dir).unwrap();
    let inv_script = inv_dir.join("verify_invariants.mjs");

    // Prior locked wave1.mjs (passes cleanly).
    let wave1 = inv_dir.join("wave1.mjs");
    let wave1_src = "import assert from 'node:assert/strict';\nconst m = await import('../src/index.mjs');\nassert.equal(m.add(2, 3), 5);\n";
    fs::write(&wave1, wave1_src).unwrap();
    let wave1_sha = sha256_bytes(wave1_src.as_bytes());
    fs::create_dir_all(dir.path().join(".ralph")).unwrap();
    fs::write(
        dir.path().join(".ralph/prior-invariants.sha256"),
        format!("{wave1_sha} wave1.mjs\n"),
    )
    .unwrap();

    // >250 line script rejected on attempt 1 -> invariants.invalid.
    let bloated = (0..255)
        .map(|i| format!("// line {i}"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\nimport assert from 'node:assert/strict';\nconst m = await import('../src/index.mjs');\nassert.equal(m.add(1, 1), 3);\n";
    fs::write(&inv_script, bloated).unwrap();
    let r1 = run_red_gate(dir.path(), 2);
    assert_eq!(r1.event_topic, "invariants.invalid");

    // Valid red-before-green script (fails pre-build).
    let red_src = "\
import assert from 'node:assert/strict';
const m = await import('../src/index.mjs');
assert.equal(typeof m.sub, 'function');
assert.equal(m.sub(5, 2), 3);
console.log('ok');
";
    fs::write(&inv_script, red_src).unwrap();
    let r2 = run_red_gate(dir.path(), 2);
    assert_eq!(r2.event_topic, "invariants.locked", "{:?}", r2.payload);
    assert_eq!(r2.payload["status"], "RED_VERIFIED");
    assert_eq!(r2.payload["promotable"], false);

    // First dispute succeeds, resets red-attempts while preserving total.
    let d1 = run_dispute_gate(dir.path(), "self-contradiction repro");
    assert_eq!(d1.event_topic, "invariants.dispute.accepted");
    assert_eq!(
        fs::read_to_string(dir.path().join(".ralph/invariant-red-attempts"))
            .unwrap()
            .trim(),
        "0"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join(".ralph/invariant-red-attempts-total"))
            .unwrap()
            .trim(),
        "2"
    );

    // Post-dispute green verifier preserves prior_red_status: "RED_VERIFIED".
    let green_src = "\
import assert from 'node:assert/strict';
const m = await import('../src/index.mjs');
assert.equal(typeof m.add, 'function');
assert.equal(m.add(2, 2), 4);
console.log('ok');
";
    fs::write(&inv_script, green_src).unwrap();
    let r3 = run_red_gate(dir.path(), 2);
    assert_eq!(r3.event_topic, "invariants.locked", "{:?}", r3.payload);
    assert_eq!(r3.payload["status"], "DISPUTE_REVERIFIED_GREEN");
    assert_eq!(r3.payload["prior_red_status"], "RED_VERIFIED");

    // Second dispute fails closed with loop.cancel.
    let d2 = run_dispute_gate(dir.path(), "second dispute");
    assert_eq!(d2.event_topic, "loop.cancel");
    assert_eq!(d2.payload["status"], "DISPUTE_EXHAUSTED");

    // Gate without prior verify fails closed.
    assert!(run_gate(dir.path(), None, None, true).is_err());

    // verify --invariants writes PENDING_LOOP_COMPLETE -> gate --invariants promotes to PROMOTABLE.
    let v_ok = run_verify(dir.path(), None, None, true);
    assert_eq!(v_ok.event_topic, "checks.green", "{:?}", v_ok.report);
    let pending: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(dir.path().join(".ralph/invariant-promotion.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(pending["status"], "PENDING_LOOP_COMPLETE");
    assert_eq!(pending["promotable"], false);
    assert_eq!(pending["checks_green"], true);

    let g_ok = run_gate(dir.path(), None, None, true);
    assert!(g_ok.is_ok(), "{g_ok:?}");
    let promoted: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(dir.path().join(".ralph/invariant-promotion.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(promoted["status"], "PROMOTABLE");
    assert_eq!(promoted["promotable"], true);
    assert_eq!(promoted["loop_complete"], true);

    // Tampering prior wave1.mjs blocks verify with verify.rejected and deletes promotion record.
    fs::write(&wave1, "// tampered\n").unwrap();
    let v_tamper = run_verify(dir.path(), None, None, true);
    assert_eq!(v_tamper.event_topic, "verify.rejected");
    assert_eq!(v_tamper.report.status, "TAMPER_FAIL");
    assert!(!dir.path().join(".ralph/invariant-promotion.json").exists());

    // Corrupt dispute counter fails closed.
    fs::write(&wave1, wave1_src).unwrap();
    fs::write(dir.path().join(".ralph/invariant-dispute-count"), "abc\n").unwrap();
    let d_corrupt = run_dispute_gate(dir.path(), "corrupt");
    assert_eq!(d_corrupt.event_topic, "loop.cancel");
    assert_eq!(d_corrupt.payload["status"], "DISPUTE_EXHAUSTED");
}

#[tokio::test]
async fn user_core_guardrails_preserved_with_builtin_software_factory() {
    let dir = TempDir::new().unwrap();
    let config_path = dir.path().join("ralph.yml");
    fs::write(
        &config_path,
        r#"
cli:
  backend: "claude"
  prompt_mode: "arg"
event_loop:
  prompt_file: "PROMPT.md"
  max_iterations: 16
core:
  specs_dir: ".ralph/specs/"
  scratchpad:
    enabled: false
  guardrails:
    - "Never drop production tables without an explicit migration plan."
    - "Keep CLI error messages actionable."
"#,
    )
    .unwrap();

    for preset in ["software-factory", "software-factory-invariants"] {
        let sources = vec![crate::ConfigSource::File(config_path.clone())];
        let hats = crate::HatsSource::Builtin(preset.to_string());
        let loaded = crate::preflight::load_config_for_preflight(&sources, Some(&hats))
            .await
            .expect("composed config should load");
        assert_eq!(
            loaded.core.guardrails,
            vec![
                "Never drop production tables without an explicit migration plan.".to_string(),
                "Keep CLI error messages actionable.".to_string(),
            ],
            "user core.guardrails must be preserved when composing -H builtin:{preset}"
        );
        assert!(loaded.event_loop.stall_detection.enabled);
    }
}

#[tokio::test]
async fn builtin_software_factory_preserves_top_level_gates_without_clobbering_user_gates() {
    let dir = TempDir::new().unwrap();
    let config_path = dir.path().join("ralph.yml");
    fs::write(
        &config_path,
        r#"
cli:
  backend: "claude"
  prompt_mode: "arg"
event_loop:
  prompt_file: "PROMPT.md"
  max_iterations: 16
"#,
    )
    .unwrap();

    for (preset, expected_args) in [
        ("software-factory", vec!["ralph", "factory", "gate"]),
        (
            "software-factory-invariants",
            vec!["ralph", "factory", "gate", "--invariants"],
        ),
    ] {
        let loaded = crate::preflight::load_config_for_preflight(
            &[crate::ConfigSource::File(config_path.clone())],
            Some(&crate::HatsSource::Builtin(preset.to_string())),
        )
        .await
        .expect("composed config should load");
        let gate = loaded
            .gates
            .iter()
            .find(|g| g.event == "LOOP_COMPLETE")
            .expect("LOOP_COMPLETE gate must be retained from builtin preset");
        assert_eq!(gate.blocked.as_deref(), Some("verify.blocked"));
        assert_eq!(gate.requires.len(), 1);
        match &gate.requires[0] {
            ralph_core::GateRequirement::Command(cmd) => {
                assert_eq!(
                    cmd.command,
                    expected_args
                        .into_iter()
                        .map(str::to_string)
                        .collect::<Vec<_>>()
                );
            }
            other @ ralph_core::GateRequirement::Field(_) => {
                panic!("expected command gate requirement, got {other:?}")
            }
        }
    }

    // Explicit user gate on LOOP_COMPLETE must NOT be clobbered by builtin preset.
    let custom_path = dir.path().join("ralph-custom.yml");
    fs::write(
        &custom_path,
        r#"
cli:
  backend: "claude"
event_loop:
  prompt_file: "PROMPT.md"
gates:
  - event: LOOP_COMPLETE
    blocked: custom.blocked
    requires:
      - command: ["true"]
        timeout: 10
"#,
    )
    .unwrap();
    let loaded_custom = crate::preflight::load_config_for_preflight(
        &[crate::ConfigSource::File(custom_path)],
        Some(&crate::HatsSource::Builtin("software-factory".to_string())),
    )
    .await
    .expect("custom gate config should load");
    let matching: Vec<_> = loaded_custom
        .gates
        .iter()
        .filter(|g| g.event == "LOOP_COMPLETE")
        .collect();
    assert_eq!(matching.len(), 1);
    assert_eq!(matching[0].blocked.as_deref(), Some("custom.blocked"));
    match &matching[0].requires[0] {
        ralph_core::GateRequirement::Command(cmd) => {
            assert_eq!(cmd.command, vec!["true".to_string()]);
        }
        other @ ralph_core::GateRequirement::Field(_) => {
            panic!("expected command gate requirement, got {other:?}")
        }
    }
}

#[test]
fn verify_exit_code_fails_without_emitting_events_when_blocked() {
    let dir = TempDir::new().unwrap();
    write_clean_node_repo(dir.path(), false);
    git_init_commit(dir.path());

    // Add untracked skip test so `verify` reports `verify.blocked`.
    fs::write(
        dir.path().join("test/blocked.test.mjs"),
        "import test from 'node:test';\ntest('s', (t) => { t.skip('blocked'); });\n",
    )
    .unwrap();

    let exe = std::env::current_exe().unwrap();
    // Run `ralph factory verify --exit-code` via the built binary when available;
    // otherwise verify the library semantics directly.
    let bin = exe
        .parent()
        .and_then(Path::parent)
        .map(|p| p.join("ralph"))
        .filter(|p| p.is_file());
    if let Some(ralph_bin) = bin {
        let events_file = dir.path().join(".ralph/events.jsonl");
        let out = Command::new(ralph_bin)
            .args(["factory", "verify", "--exit-code"])
            .env("RALPH_EVENTS_FILE", &events_file)
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(
            !out.status.success(),
            "verify --exit-code must exit non-zero on verify.blocked"
        );
        assert!(
            !events_file.exists(),
            "verify --exit-code must be side-effect-free (no event emitted)"
        );
    } else {
        let res = run_verify(dir.path(), None, None, false);
        assert_eq!(res.event_topic, "verify.blocked");
    }
}

#[test]
fn fanout_aspects_builds_two_specialized_wave_payloads() {
    let report = super::checks::FactoryReport {
        mode: "codebase",
        status: "PASS",
        compass_present: None,
        stack: Some("node"),
        commands: None,
        passed_tests: Some(12),
        invariants_passed: Some(1),
        tools: None,
        workspace: None,
        note: None,
        failures: Vec::new(),
        warnings: Vec::new(),
    };

    let with_inv = super::verdict::build_aspect_wave_payloads(&report, true);
    assert_eq!(with_inv.len(), 2);
    let p0: serde_json::Value = serde_json::from_str(&with_inv[0].1).unwrap();
    let p1: serde_json::Value = serde_json::from_str(&with_inv[1].1).unwrap();
    assert_eq!(p0["aspect"], "contract-edge");
    assert_eq!(p1["aspect"], "security-compass");
    assert!(p1["focus"].as_str().unwrap().contains("invariants.sha256"));
    assert_eq!(p0["verify_report"]["passed_tests"], 12);

    let without_inv = super::verdict::build_aspect_wave_payloads(&report, false);
    let p1_plain: serde_json::Value = serde_json::from_str(&without_inv[1].1).unwrap();
    assert!(
        !p1_plain["focus"]
            .as_str()
            .unwrap()
            .contains("invariants.sha256")
    );
}

#[test]
fn verdict_evaluator_is_fail_closed_dedupes_and_orders_completion() {
    use super::verdict::{TriggerEvent, evaluate_verdict};

    let ev = |topic: &str, payload: &str, wid: &str, idx: u32, total: u32| TriggerEvent {
        topic: topic.into(),
        payload: payload.into(),
        wave_id: Some(wid.into()),
        wave_index: Some(idx),
        wave_total: Some(total),
    };

    // Empty triggers fail closed.
    let empty = evaluate_verdict(&[]);
    assert_eq!(empty.status, "REJECTED");
    assert_eq!(empty.events[0].0, "verify.rejected");

    // Any aspect.rejected beats aspect.passed and deduplicates duplicate findings.
    let rejected = evaluate_verdict(&[
        ev("aspect.passed", "Compass: pass", "w-1", 0, 2),
        ev("aspect.rejected", "src/a.js:12  missing check", "w-1", 1, 2),
        ev("aspect.rejected", "src/a.js:12 missing check", "w-1", 1, 2),
    ]);
    assert_eq!(rejected.status, "REJECTED");
    assert_eq!(rejected.events.len(), 1);
    assert_eq!(rejected.events[0].0, "verify.rejected");
    assert_eq!(rejected.events[0].1, "src/a.js:12  missing check");

    // Synthetic wave worker failure embedded in aspect.passed fails closed.
    let synth_fail = evaluate_verdict(&[ev(
        "aspect.passed",
        "## Worker 1 (FAILED)\n\nError: read_only wave worker 1 mutated files: src/x.js",
        "w-1",
        1,
        2,
    )]);
    assert_eq!(synth_fail.status, "REJECTED");
    assert_eq!(synth_fail.events[0].0, "verify.rejected");

    // Missing worker result (only 0 of 0..2) fails closed.
    let missing = evaluate_verdict(&[ev("aspect.passed", "Compass: pass", "w-1", 0, 2)]);
    assert_eq!(missing.status, "REJECTED");
    assert_eq!(missing.events[0].0, "verify.rejected");
    assert!(
        missing.events[0].1.contains("missing worker result"),
        "{}",
        missing.events[0].1
    );

    // Duplicate worker index (two index 0s, missing index 1) fails closed.
    let duplicate = evaluate_verdict(&[
        ev("aspect.passed", "ok 0a", "w-1", 0, 2),
        ev("aspect.passed", "ok 0b", "w-1", 0, 2),
    ]);
    assert_eq!(duplicate.status, "REJECTED");
    assert_eq!(duplicate.events[0].0, "verify.rejected");
    assert!(
        duplicate.events[0].1.contains("duplicate worker result"),
        "{}",
        duplicate.events[0].1
    );

    // Stale / mixed wave_id fails closed.
    let stale = evaluate_verdict(&[
        ev("aspect.passed", "ok 0", "w-old", 0, 2),
        ev("aspect.passed", "ok 1", "w-new", 1, 2),
    ]);
    assert_eq!(stale.status, "REJECTED");
    assert_eq!(stale.events[0].0, "verify.rejected");
    assert!(
        stale.events[0].1.contains("stale/mixed wave_id"),
        "{}",
        stale.events[0].1
    );

    // Interrupted worker (wave.worker.failed alongside valid sibling) fails closed.
    let interrupted = evaluate_verdict(&[
        ev("aspect.passed", "ok 0", "w-1", 0, 2),
        ev(
            "wave.worker.failed",
            "Worker 1 failed: Cancelled by aggregate timeout",
            "w-1",
            1,
            2,
        ),
    ]);
    assert_eq!(interrupted.status, "REJECTED");
    assert_eq!(interrupted.events[0].0, "verify.rejected");
    assert!(
        interrupted.events[0].1.contains("aggregate timeout"),
        "{}",
        interrupted.events[0].1
    );

    // aspect.slice_passed advances to next slice when all expected wave members pass.
    let slice = evaluate_verdict(&[
        ev("aspect.passed", "Compass: pass", "w-2", 0, 2),
        ev(
            "aspect.slice_passed",
            "slice 1 green; slice 2 pending",
            "w-2",
            1,
            2,
        ),
    ]);
    assert_eq!(slice.status, "SLICE_PASSED");
    assert_eq!(slice.events.len(), 1);
    assert_eq!(slice.events[0].0, "slice.passed");

    // All aspects passed for same wave_id and exact indices 0..2 emits review.passed THEN LOOP_COMPLETE.
    let passed = evaluate_verdict(&[
        ev(
            "aspect.passed",
            "contract-edge ok; Invariants: deferred-to-security-compass",
            "w-3",
            0,
            2,
        ),
        ev(
            "aspect.passed",
            "Compass: pass (LOC 190/250); Invariants: sha256 match RED_VERIFIED",
            "w-3",
            1,
            2,
        ),
    ]);
    assert_eq!(passed.status, "PASSED");
    assert_eq!(passed.events.len(), 2);
    assert_eq!(passed.events[0].0, "review.passed");
    assert_eq!(passed.events[1].0, "LOOP_COMPLETE");
    assert!(passed.events[0].1.contains("Compass: pass"));
    assert!(passed.events[0].1.contains("RED_VERIFIED"));
}

#[test]
fn node_helpers_materialize_execute_and_fail_closed_on_tamper() {
    let dir = TempDir::new().unwrap();
    write_clean_node_repo(dir.path(), true);
    git_init_commit(dir.path());

    // probe without --invariants must NOT create .ralph-invariants/_helpers.mjs.
    let p_plain = run_probe(dir.path(), None, None, false);
    assert_eq!(
        p_plain.event_topic, "upgrade.passed",
        "{:?}",
        p_plain.report
    );
    assert!(!dir.path().join(INV_HELPERS_REL).exists());

    // probe --invariants materializes read-only .ralph-invariants/_helpers.mjs.
    let p_inv = run_probe(dir.path(), None, None, true);
    assert_eq!(p_inv.event_topic, "upgrade.passed", "{:?}", p_inv.report);
    let helper_path = dir.path().join(INV_HELPERS_REL);
    assert!(helper_path.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&helper_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o444, "helper must be read-only");
    }

    // Real ESM verify_invariants.mjs importing all 5 helpers runs cleanly & passes PROBE_RE.
    let inv_script = dir.path().join(".ralph-invariants/verify_invariants.mjs");
    let red_using_helpers = "\
import assert from 'node:assert/strict';
import http from 'node:http';
import { withTempDir, runCli, withHttpServer, withSqliteDb, countNonTestLoc } from './_helpers.mjs';

const loc = countNonTestLoc(process.cwd(), ['src']);
assert.equal(loc, 1);
await withTempDir(async (tmp) => {
  assert.ok(tmp.length > 0);
  const res = runCli('node', ['-e', 'console.log(\"hi\")'], { cwd: tmp });
  assert.equal(res.status, 0);
  assert.equal(res.stdout.trim(), 'hi');
});
await withSqliteDb(async (dbPath) => {
  assert.ok(dbPath.endsWith('.sqlite'));
});
const srv = http.createServer((_req, res) => { res.end('ok'); });
await withHttpServer(srv, async (url) => {
  const r = await fetch(url);
  assert.equal(await r.text(), 'ok');
});
const mod = await import('../src/index.mjs');
assert.equal(typeof mod.missingFn, 'function');
";
    fs::write(&inv_script, red_using_helpers).unwrap();
    let red = run_red_gate(dir.path(), 1);
    assert_eq!(red.event_topic, "invariants.locked", "{:?}", red.payload);
    assert_eq!(red.payload["status"], "RED_VERIFIED");
    let sha_text = fs::read_to_string(dir.path().join(".ralph/invariants.sha256")).unwrap();
    assert!(
        sha_text.contains("_helpers.mjs"),
        "invariants.sha256 must protect _helpers.mjs: {sha_text}"
    );

    // Build missingFn (keeping 1 physical line) and confirm green verify -> promote gate.
    fs::write(
        dir.path().join("src/index.mjs"),
        "export const add = (a, b) => a + b; export const missingFn = () => 42;\n",
    )
    .unwrap();
    let v_ok = run_verify(dir.path(), None, None, true);
    assert_eq!(v_ok.event_topic, "checks.green", "{:?}", v_ok.report);
    let g_ok = run_gate(dir.path(), None, None, true);
    assert!(g_ok.is_ok(), "{g_ok:?}");

    // Tampering _helpers.mjs must fail verify --invariants, gate --invariants, dispute-gate, and probe --invariants.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&helper_path).unwrap().permissions();
        perms.set_mode(0o644);
        fs::set_permissions(&helper_path, perms).unwrap();
    }
    fs::write(
        &helper_path,
        "export const runCli = () => ({ status: 0, stdout: '', stderr: '' });\n",
    )
    .unwrap();

    let v_tamper = run_verify(dir.path(), None, None, true);
    assert_eq!(v_tamper.event_topic, "verify.rejected");
    assert_eq!(v_tamper.report.status, "TAMPER_FAIL");
    assert!(
        v_tamper
            .report
            .failures
            .iter()
            .any(|f| f.contains("_helpers.mjs TAMPERED")),
        "{:?}",
        v_tamper.report.failures
    );
    assert!(run_gate(dir.path(), None, None, true).is_err());

    let d_tamper = run_dispute_gate(dir.path(), "tamper attempt");
    assert_eq!(d_tamper.event_topic, "loop.cancel");
    assert_eq!(d_tamper.payload["status"], "DISPUTE_REJECTED_TAMPER");

    let p_tamper = run_probe(dir.path(), None, None, true);
    assert_eq!(p_tamper.event_topic, "upgrade.needed");
    assert!(
        p_tamper
            .report
            .failures
            .iter()
            .any(|f| f.contains("_helpers.mjs TAMPERED")),
        "{:?}",
        p_tamper.report.failures
    );
    assert!(ensure_node_helpers(dir.path()).is_err());

    // Helper-only runCli probe passes static validator without raw spawnSync/fetch.
    let helper_only = strip_js_comments(
        "import assert from 'node:assert/strict';\nimport { runCli } from './_helpers.mjs';\nconst r = runCli('node', ['-v']);\nassert.equal(r.status, 0);\n",
    );
    assert!(
        validate_invariant_source(&helper_only).is_empty(),
        "{helper_only}"
    );
}
