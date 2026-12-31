//! Shared deterministic verification core for `probe`, `verify`, and `gate`.
//!
//! Zero duplication: `verify` and `gate` call the exact same checks, security
//! scanners, polyglot runners, and locked-invariant verification helpers.

use super::detect::{
    DiscoveredCommands, FactoryMode, JS_EXTS, JS_TS_EXTS, SRC_EXTS, compass_present,
    detect_container_tools, detect_mode, discover_stack, file_ext, find_in_path, find_node_bin,
    has_skip_dir, is_executable_file, is_test_path, read_package_json, walk_files,
    workspace_entries_preview,
};
use super::invariants::{self, InvariantVerifyResult};
use ralph_core::{HookExecutor, HookExecutorContract, HookRunRequest};
use regex::Regex;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

const MAX_OUTPUT_BYTES: u64 = 256 * 1024;
const CONFLICT_MARKER_SIZE_LIMIT: u64 = 512_000;

/// Structured outcome emitted by `probe` and `verify`.
#[derive(Debug, Clone)]
pub(crate) struct FactoryActionResult {
    pub(crate) event_topic: &'static str,
    pub(crate) report: FactoryReport,
}

/// JSON report printed to stdout and attached to emitted events.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct FactoryReport {
    pub(crate) mode: &'static str,
    pub(crate) status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) compass_present: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) stack: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) commands: Option<DiscoveredCommands>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) passed_tests: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) invariants_passed: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) tools: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) workspace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) note: Option<&'static str>,
    pub(crate) failures: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) warnings: Vec<String>,
}

/// Result of a passing final `gate`.
#[derive(Debug, Clone)]
pub(crate) struct GateSuccess {
    pub(crate) message: String,
    pub(crate) warnings: Vec<String>,
}

/// Result of a failing final `gate`.
#[derive(Debug, Clone)]
pub(crate) struct GateFailure {
    pub(crate) summary: String,
    pub(crate) failures: Vec<String>,
}

/// Captured command output from subprocess execution via `HookExecutor`.
#[derive(Debug, Clone)]
pub(crate) struct CmdOutput {
    pub(crate) exit_code: Option<i32>,
    pub(crate) timed_out: bool,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

impl CmdOutput {
    pub(crate) fn combined(&self) -> String {
        if self.stderr.is_empty() {
            self.stdout.clone()
        } else if self.stdout.is_empty() {
            self.stderr.clone()
        } else {
            format!("{}\n{}", self.stdout, self.stderr)
        }
    }
}

/// Runs an argv command inside its own process group with a wall timeout.
pub(crate) fn run_cmd(
    program: &str,
    args: &[&str],
    cwd: &Path,
    timeout_secs: u64,
) -> Result<CmdOutput, String> {
    let mut command = Vec::with_capacity(args.len() + 1);
    command.push(program.to_string());
    command.extend(args.iter().map(|s| (*s).to_string()));
    let request = HookRunRequest {
        phase_event: "factory.check".to_string(),
        hook_name: program.to_string(),
        command,
        workspace_root: cwd.to_path_buf(),
        cwd: None,
        env: HashMap::new(),
        timeout_seconds: timeout_secs,
        max_output_bytes: MAX_OUTPUT_BYTES,
        stdin_payload: serde_json::Value::Null,
        own_process_group: true,
    };
    HookExecutor::new()
        .run(request)
        .map(|res| CmdOutput {
            exit_code: res.exit_code,
            timed_out: res.timed_out,
            stdout: res.stdout.content,
            stderr: res.stderr.content,
        })
        .map_err(|e| e.to_string())
}

#[derive(Debug, Clone, Copy)]
struct CheckTimeouts {
    cargo_check: u64,
    cargo_test: u64,
    go_vet: u64,
    go_test: u64,
    blood: u64,
    tsc: u64,
    esbuild: u64,
    node_test: u64,
    py_test: u64,
    verify_sh: u64,
}

const PROBE_TIMEOUTS: CheckTimeouts = CheckTimeouts {
    cargo_check: 60,
    cargo_test: 90,
    go_vet: 60,
    go_test: 90,
    blood: 90,
    tsc: 45,
    esbuild: 45,
    node_test: 90,
    py_test: 60,
    verify_sh: 90,
};

const VERIFY_TIMEOUTS: CheckTimeouts = CheckTimeouts {
    cargo_check: 120,
    cargo_test: 120,
    go_vet: 120,
    go_test: 120,
    blood: 120,
    tsc: 60,
    esbuild: 60,
    node_test: 120,
    py_test: 60,
    verify_sh: 120,
};

#[derive(Debug)]
struct CodebaseEvaluation {
    stack: &'static str,
    commands: DiscoveredCommands,
    passed_tests: u64,
    failures: Vec<String>,
    warnings: Vec<String>,
}

static CONFLICT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^(?:<<<<<<< |>>>>>>> )").expect("valid conflict regex"));

static SECRET_RES: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    vec![
        (
            "token literal",
            Regex::new(r"sk-(?:live|test)-[A-Za-z0-9_-]{8,}").expect("valid token regex"),
        ),
        (
            "private key",
            Regex::new(r"-----BEGIN (?:RSA |EC |OPENSSH )?PRIVATE KEY-----")
                .expect("valid private key regex"),
        ),
        (
            "hardcoded secret literal",
            Regex::new(r#"\b(?:API_SECRET|API_KEY|SECRET_KEY|BOOKMARK_API_KEY|ACCESS_TOKEN)\s*(?:=|:)\s*['"][A-Za-z0-9_\-+/=.]{8,}['"]"#)
                .expect("valid secret literal regex"),
        ),
        (
            "hardcoded secret fallback",
            Regex::new(r#"\b(?:API_SECRET|API_KEY|SECRET_KEY|BOOKMARK_API_KEY|ACCESS_TOKEN)\s*(?:\?\?|\|\|)\s*['"][^'"]+['"]"#)
                .expect("valid secret fallback regex"),
        ),
    ]
});

static SQL_CALL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:db|conn|client|sqlite)\.(?:exec|prepare|query)\(\s*`")
        .expect("valid sql call regex")
});

static UPPER_CONST_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Z][A-Z0-9_]*$").expect("valid upper const regex"));

static SELECT_PREFIX_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^\s*SELECT\b").expect("valid select prefix regex"));

static HTML_TAG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:<!doctype\s+html|<html\b|<h[1-6]\b|<li\b|<td\b|<p\b)")
        .expect("valid html tag regex")
});

static STATIC_TERNARY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^[^?]+\?\s*(?:'[A-Za-z0-9_=:.,\s/-]*'|"[A-Za-z0-9_=:.,\s/-]*")\s*:\s*(?:'[A-Za-z0-9_=:.,\s/-]*'|"[A-Za-z0-9_=:.,\s/-]*")$"#)
        .expect("valid static ternary regex")
});

static SAFE_EXPR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:\s*(?:escapeHtml|escapeHTML|htmlEscape|escape|esc|encodeURIComponent|format\w+|Number|Boolean|Math\.\w+)\s*\(|\s*[\w$.]*Html\b|\s*[\w$.]*HTML\b|\s*(?:\w+\.)*(?:quantity|qty|count|index|length|statusCode|port)\b)",
    )
    .expect("valid safe expr regex")
});

static SAFE_VAR_ASSIGN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\b(?:const|let|var)\s+(\w+)\s*=\s*[^;]{0,600}?(?:escapeHtml|escapeHTML|htmlEscape|esc|escape)\s*\(",
    )
    .expect("valid safe var assign regex")
});

static SKIP_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:\b(?:it|test|describe)\.(?:skip|only)\s*\(|pytest\.mark\.(?:skip|xfail)|#\[ignore\b|\bt\.[Ss]kip\s*\()")
        .expect("valid skip marker regex")
});

static SUPPRESSION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:@ts-ignore|@ts-nocheck|eslint-disable|#\s*noqa\b|#\s*type:\s*ignore\b)")
        .expect("valid suppression regex")
});

static CARGO_PASSED_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"test result: ok\.\s+(\d+)\s+passed").expect("cargo passed"));
static CARGO_IGNORED_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(\d+)\s+ignored").expect("cargo ignored"));
static GO_PASS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^--- PASS:").expect("go pass"));
static GO_SKIP_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^--- SKIP:").expect("go skip"));
static NODE_TESTS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:#|ℹ)\s*tests\s+(\d+)").expect("node tests"));
static NODE_PASS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:#|ℹ)\s*pass\s+(\d+)").expect("node pass"));
static NODE_SKIP_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:#|ℹ)\s*skipped\s+(\d+)").expect("node skip"));
static NODE_FAIL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:#|ℹ)\s*fail\s+(\d+)").expect("node fail"));
static PYTEST_PASS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(\d+)\s+passed").expect("pytest pass"));
static PYTEST_SKIP_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(\d+)\s+skipped").expect("pytest skip"));
static UNITTEST_RAN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"Ran\s+(\d+)\s+test").expect("unittest ran"));
static UNITTEST_SKIP_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"skipped=(\d+)").expect("unittest skip"));
static BLOOD_PASS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(\d+)\s+passed").expect("blood pass"));
static BLOOD_SKIP_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(\d+)\s+skipped").expect("blood skip"));
static ESBUILD_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\besbuild\b").expect("esbuild regex"));

/// Executes `ralph factory probe [--invariants]`.
pub(crate) fn run_probe(
    root: &Path,
    mode_override: Option<&str>,
    verify_script_override: Option<&str>,
    with_invariants: bool,
) -> FactoryActionResult {
    let _ = verify_script_override;
    let mode = detect_mode(root, mode_override);
    let has_compass = compass_present(root);

    if mode == FactoryMode::Container {
        return FactoryActionResult {
            event_topic: "upgrade.passed",
            report: FactoryReport {
                mode: "container",
                status: "FAST_PATH",
                compass_present: Some(has_compass),
                stack: Some("container"),
                commands: None,
                passed_tests: None,
                invariants_passed: None,
                tools: Some(detect_container_tools()),
                workspace: Some(workspace_entries_preview(root)),
                note: Some(
                    "Skip Phase 1 upgrader for self-contained container task; builder creates and runs /tmp/factory-verify.sh before emitting verify.ready.",
                ),
                failures: Vec::new(),
                warnings: Vec::new(),
            },
        };
    }

    let mut eval = evaluate_codebase(root, true, PROBE_TIMEOUTS);
    if with_invariants
        && eval.stack == "node"
        && let Err(err) = invariants::ensure_node_helpers(root)
    {
        eval.failures.push(err);
    }
    let passed = eval.failures.is_empty();
    FactoryActionResult {
        event_topic: if passed {
            "upgrade.passed"
        } else {
            "upgrade.needed"
        },
        report: FactoryReport {
            mode: "codebase",
            status: if passed { "PASS" } else { "FAIL" },
            compass_present: Some(has_compass),
            stack: Some(eval.stack),
            commands: Some(eval.commands),
            passed_tests: Some(eval.passed_tests),
            invariants_passed: None,
            tools: None,
            workspace: None,
            note: None,
            failures: eval.failures,
            warnings: eval.warnings,
        },
    }
}

/// Executes `ralph factory verify [--invariants]`.
pub(crate) fn run_verify(
    root: &Path,
    mode_override: Option<&str>,
    verify_script_override: Option<&str>,
    with_invariants: bool,
) -> FactoryActionResult {
    let mode = detect_mode(root, mode_override);

    if mode == FactoryMode::Container {
        let mut failures = evaluate_container_script(root, verify_script_override);
        let mut invariants_passed = None;
        if failures.is_empty() && with_invariants && invariants::has_current_lock(root) {
            let inv = invariants::verify_locked_invariants(root);
            if !inv.tamper_failures.is_empty() {
                invariants::delete_promotion_record(root);
                return FactoryActionResult {
                    event_topic: "verify.rejected",
                    report: FactoryReport {
                        mode: "container",
                        status: "TAMPER_FAIL",
                        compass_present: None,
                        stack: Some("container"),
                        commands: None,
                        passed_tests: None,
                        invariants_passed: Some(0),
                        tools: None,
                        workspace: None,
                        note: None,
                        failures: inv.tamper_failures,
                        warnings: Vec::new(),
                    },
                };
            }
            failures.extend(inv.run_failures);
            invariants_passed = Some(inv.invariants_passed);
            if failures.is_empty()
                && let Some(cur_sha) = inv.current_sha256.as_deref()
            {
                invariants::write_pending_promotion(root, cur_sha);
            } else {
                invariants::delete_promotion_record(root);
            }
        } else if !failures.is_empty() && with_invariants {
            invariants::delete_promotion_record(root);
        }

        let passed = failures.is_empty();
        return FactoryActionResult {
            event_topic: if passed {
                "checks.green"
            } else {
                "verify.blocked"
            },
            report: FactoryReport {
                mode: "container",
                status: if passed { "PASS" } else { "FAIL" },
                compass_present: None,
                stack: Some("container"),
                commands: None,
                passed_tests: None,
                invariants_passed,
                tools: None,
                workspace: None,
                note: None,
                failures,
                warnings: Vec::new(),
            },
        };
    }

    let mut eval = evaluate_codebase(root, false, VERIFY_TIMEOUTS);
    if !with_invariants {
        let passed = eval.failures.is_empty();
        return FactoryActionResult {
            event_topic: if passed {
                "checks.green"
            } else {
                "verify.blocked"
            },
            report: FactoryReport {
                mode: "codebase",
                status: if passed { "PASS" } else { "FAIL" },
                compass_present: None,
                stack: Some(eval.stack),
                commands: Some(eval.commands),
                passed_tests: Some(eval.passed_tests),
                invariants_passed: None,
                tools: None,
                workspace: None,
                note: None,
                failures: eval.failures,
                warnings: eval.warnings,
            },
        };
    }

    let inv = invariants::verify_locked_invariants(root);
    if !inv.tamper_failures.is_empty() {
        invariants::delete_promotion_record(root);
        return FactoryActionResult {
            event_topic: "verify.rejected",
            report: FactoryReport {
                mode: "codebase",
                status: "TAMPER_FAIL",
                compass_present: None,
                stack: Some(eval.stack),
                commands: Some(eval.commands),
                passed_tests: Some(eval.passed_tests),
                invariants_passed: Some(0),
                tools: None,
                workspace: None,
                note: None,
                failures: inv.tamper_failures,
                warnings: Vec::new(),
            },
        };
    }

    eval.failures.extend(inv.run_failures);
    let passed = eval.failures.is_empty();
    if passed {
        if let Some(cur_sha) = inv.current_sha256.as_deref() {
            invariants::write_pending_promotion(root, cur_sha);
        }
    } else {
        invariants::delete_promotion_record(root);
    }

    FactoryActionResult {
        event_topic: if passed {
            "checks.green"
        } else {
            "verify.blocked"
        },
        report: FactoryReport {
            mode: "codebase",
            status: if passed { "PASS" } else { "FAIL" },
            compass_present: None,
            stack: Some(eval.stack),
            commands: Some(eval.commands),
            passed_tests: Some(eval.passed_tests),
            invariants_passed: Some(inv.invariants_passed),
            tools: None,
            workspace: None,
            note: None,
            failures: eval.failures,
            warnings: eval.warnings,
        },
    }
}

/// Executes `ralph factory gate [--invariants]`, sharing the exact verification core with `verify`.
pub(crate) fn run_gate(
    root: &Path,
    mode_override: Option<&str>,
    verify_script_override: Option<&str>,
    with_invariants: bool,
) -> Result<GateSuccess, GateFailure> {
    let mode = detect_mode(root, mode_override);

    if mode == FactoryMode::Container {
        let script_path = container_verify_script_path(verify_script_override);
        let mut failures = evaluate_container_script(root, verify_script_override);
        if with_invariants && invariants::has_current_lock(root) {
            let inv = invariants::verify_locked_invariants(root);
            failures.extend(inv.tamper_failures.iter().cloned());
            failures.extend(inv.run_failures.iter().cloned());
            if failures.is_empty() {
                if let Err(err) = verify_and_promote(root, &inv) {
                    failures.push(err);
                }
            } else {
                invariants::delete_promotion_record(root);
            }
        } else if !failures.is_empty() && with_invariants {
            invariants::delete_promotion_record(root);
        }
        if !failures.is_empty() {
            return Err(GateFailure {
                summary: format!("GATE FAIL (container): {} issue(s)", failures.len()),
                failures,
            });
        }
        return Ok(GateSuccess {
            message: format!("GATE PASS (container): {script_path} exited 0"),
            warnings: Vec::new(),
        });
    }

    let mut eval = evaluate_codebase(root, false, VERIFY_TIMEOUTS);
    let mut inv_passed = 0;
    let mut promo_ok = false;

    if with_invariants {
        let inv = invariants::verify_locked_invariants(root);
        inv_passed = inv.invariants_passed;
        eval.failures.extend(inv.tamper_failures.iter().cloned());
        eval.failures.extend(inv.run_failures.iter().cloned());

        if eval.failures.is_empty() {
            match verify_and_promote(root, &inv) {
                Ok(()) => promo_ok = true,
                Err(msg) => eval.failures.push(msg),
            }
        } else {
            invariants::delete_promotion_record(root);
        }
    }

    if !eval.failures.is_empty() {
        return Err(GateFailure {
            summary: format!("GATE FAIL ({} issue(s))", eval.failures.len()),
            failures: eval.failures,
        });
    }

    let warn_note = if eval.warnings.is_empty() {
        String::new()
    } else {
        format!(", {} warning(s)", eval.warnings.len())
    };
    let message = if with_invariants {
        format!(
            "GATE PASS (codebase): hygiene, security, AGENTS.md, syntax, tests ({} passed), locked invariants ({inv_passed} passed, promotable={promo_ok}{warn_note})",
            eval.passed_tests
        )
    } else {
        format!(
            "GATE PASS (codebase): hygiene, security, AGENTS.md, syntax, tests ({} passed{warn_note})",
            eval.passed_tests
        )
    };
    Ok(GateSuccess {
        message,
        warnings: eval.warnings,
    })
}

fn verify_and_promote(root: &Path, inv: &InvariantVerifyResult) -> Result<(), String> {
    let Some(cur_sha) = inv.current_sha256.as_deref() else {
        invariants::delete_promotion_record(root);
        return Err("missing current invariant sha256 digest".to_string());
    };
    if let Err(err) = invariants::promote_if_pending_matches(root, cur_sha) {
        invariants::delete_promotion_record(root);
        return Err(err);
    }
    Ok(())
}

fn container_verify_script_path(override_path: Option<&str>) -> String {
    override_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("/tmp/factory-verify.sh")
        .to_string()
}

fn evaluate_container_script(root: &Path, override_path: Option<&str>) -> Vec<String> {
    let script_str = container_verify_script_path(override_path);
    let script_path = Path::new(&script_str);
    let Ok(meta) = fs::metadata(script_path) else {
        return vec![format!("missing or empty {script_str}")];
    };
    if !meta.is_file() || meta.len() == 0 {
        return vec![format!("missing or empty {script_str}")];
    }
    let Ok(content) = fs::read_to_string(script_path) else {
        return vec![format!("unreadable {script_str}")];
    };
    let non_comment = content
        .lines()
        .filter(|line| {
            let trimmed = line.trim();
            !trimmed.is_empty() && !trimmed.starts_with('#')
        })
        .count();
    if non_comment < 2 {
        return vec![format!("{script_str} is vacuous (< 2 executable lines)")];
    }

    let result = if is_executable_file(script_path) {
        run_cmd(&script_str, &[], root, 120)
    } else {
        run_cmd("sh", &[&script_str], root, 120)
    };
    match result {
        Err(err) => vec![format!("{script_str} failed to run: {err}")],
        Ok(out) if out.timed_out => vec![format!("{script_str} timed out after 120s")],
        Ok(out) if out.exit_code != Some(0) => {
            let tail = tail_lines(&out.combined(), 25);
            vec![format!(
                "{script_str} exited {}: {tail}",
                out.exit_code
                    .map_or_else(|| "signal".to_string(), |c| c.to_string())
            )]
        }
        Ok(out) if out.combined().trim().is_empty() => {
            vec![format!("{script_str} produced no output")]
        }
        Ok(_) => Vec::new(),
    }
}

fn evaluate_codebase(root: &Path, is_probe: bool, timeouts: CheckTimeouts) -> CodebaseEvaluation {
    let mut failures = Vec::new();
    let mut warnings = Vec::new();

    let all_files = walk_files(root);
    let src_files: Vec<PathBuf> = all_files
        .iter()
        .filter(|p| SRC_EXTS.contains(&file_ext(p)))
        .cloned()
        .collect();
    let prod_files: Vec<&PathBuf> = src_files
        .iter()
        .filter(|p| !is_test_path(root, p))
        .collect();
    let test_files: Vec<&PathBuf> = src_files.iter().filter(|p| is_test_path(root, p)).collect();

    let has_git_head = check_git_head(root);

    check_gitignore(root, &mut failures);
    check_agents_md(root, has_git_head, is_probe, &mut failures, &mut warnings);
    check_hygiene_artifacts(root, &all_files, &mut failures);
    check_prod_security(root, &prod_files, &mut failures);
    let added_skip_marker =
        check_skip_markers_and_suppressions(root, has_git_head, &test_files, &mut failures);

    if src_files.is_empty() {
        failures.push(
            if is_probe {
                "greenfield: no source files yet"
            } else {
                "no source files found"
            }
            .to_string(),
        );
    }

    check_syntax(root, &src_files, &mut failures);

    let has_node_tests = test_files.iter().any(|p| JS_TS_EXTS.contains(&file_ext(p)));
    let has_py_tests = test_files.iter().any(|p| file_ext(p) == "py");
    let stack_info = discover_stack(root, has_node_tests, has_py_tests);

    let passed_tests = run_polyglot_checks(
        root,
        &PolyglotContext {
            has_git_head,
            added_skip_marker,
            has_node_tests,
            has_py_tests,
            timeouts,
        },
        &mut failures,
    );

    CodebaseEvaluation {
        stack: stack_info.stack,
        commands: stack_info.commands,
        passed_tests,
        failures,
        warnings,
    }
}

fn check_git_head(root: &Path) -> bool {
    if find_in_path("git").is_none() {
        return false;
    }
    let in_git = run_cmd("git", &["rev-parse", "--is-inside-work-tree"], root, 10)
        .is_ok_and(|o| !o.timed_out && o.exit_code == Some(0));
    if !in_git {
        return false;
    }
    run_cmd("git", &["rev-parse", "--verify", "HEAD"], root, 10)
        .is_ok_and(|o| !o.timed_out && o.exit_code == Some(0))
}

fn check_gitignore(root: &Path, failures: &mut Vec<String>) {
    let path = root.join(".gitignore");
    let valid = fs::read_to_string(&path)
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    if !valid {
        failures.push("missing or empty .gitignore".to_string());
    }
}

fn count_lines_python_equiv(text: &str) -> usize {
    let trimmed = text.trim_end_matches('\n');
    if trimmed.is_empty() {
        0
    } else {
        trimmed.lines().count()
    }
}

fn check_agents_md(
    root: &Path,
    has_git_head: bool,
    is_probe: bool,
    failures: &mut Vec<String>,
    warnings: &mut Vec<String>,
) {
    let path = root.join("AGENTS.md");
    if !path.is_file() {
        failures.push("missing AGENTS.md".to_string());
        return;
    }
    let text = read_lossy(&path);
    let lines = count_lines_python_equiv(&text);
    if lines == 0 {
        failures.push(
            if is_probe {
                "AGENTS.md is empty (must be 1..50 lines for new repos; aim <=40)"
            } else {
                "AGENTS.md is empty (must be 1..50 lines for new repos)"
            }
            .to_string(),
        );
    } else if lines > 50 {
        let head_lines = if has_git_head {
            run_cmd("git", &["show", "HEAD:AGENTS.md"], root, 10)
                .ok()
                .filter(|o| !o.timed_out && o.exit_code == Some(0))
                .map(|o| count_lines_python_equiv(&o.stdout))
                .unwrap_or(0)
        } else {
            0
        };
        if head_lines > 50 && lines <= head_lines + 20 {
            warnings.push(format!(
                "AGENTS.md has {lines} lines (allowed for mature repo; HEAD had {head_lines} lines)"
            ));
        } else {
            failures.push(if is_probe {
                format!("AGENTS.md has {lines} lines (must be 1..50; aim <=40)")
            } else {
                format!("AGENTS.md has {lines} lines (must be 1..50)")
            });
        }
    }
}

fn check_hygiene_artifacts(root: &Path, all_files: &[PathBuf], failures: &mut Vec<String>) {
    for path in all_files {
        let rel = rel_posix(root, path);
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default();
        if file_ext(path) == "log" || name.ends_with(".tmp") || name.ends_with(".bak") {
            failures.push(format!("stray artifact file: {rel}"));
        }
        let ext = file_ext(path);
        let scannable =
            SRC_EXTS.contains(&ext) || matches!(ext, "md" | "json" | "yml" | "yaml" | "toml");
        if scannable
            && fs::metadata(path)
                .map(|m| m.len() < CONFLICT_MARKER_SIZE_LIMIT)
                .unwrap_or(false)
        {
            let text = read_lossy(path);
            if CONFLICT_RE.is_match(&text) {
                failures.push(format!("merge conflict marker in {rel}"));
            }
        }
    }
}

fn check_prod_security(root: &Path, prod_files: &[&PathBuf], failures: &mut Vec<String>) {
    for path in prod_files {
        let rel = rel_posix(root, path);
        let text = read_lossy(path);
        for (label, rx) in SECRET_RES.iter() {
            if rx.is_match(&text) {
                failures.push(format!("{label} in {rel}"));
            }
        }
        if has_unsafe_sql_interpolation(&text) {
            failures.push(format!(
                "SQL template interpolation in {rel} (use static SQL with ? placeholders)"
            ));
        }
        if JS_TS_EXTS.contains(&file_ext(path))
            && let Some(expr) = find_unsafe_html_interpolation(&text)
        {
            let snippet: String = expr.chars().take(40).collect();
            failures.push(format!(
                "possible unescaped HTML interpolation ${{{snippet}}} in {rel}"
            ));
        }
    }
}

/// Checks SQL template literals passed to `db|conn|client|sqlite.(exec|prepare|query)`.
/// Allows constant `SELECT ${UPPER_CONST}` interpolations; flags all dynamic SQL interpolations.
pub(crate) fn has_unsafe_sql_interpolation(src: &str) -> bool {
    for mat in SQL_CALL_RE.find_iter(src) {
        let start = mat.end() - 1; // points at opening '`'
        let Some((tpl, _end)) = scan_template_literal(src, start) else {
            continue;
        };
        let is_select = SELECT_PREFIX_RE.is_match(&tpl);
        for expr in extract_template_interpolations(&tpl) {
            let trimmed = expr.trim();
            if is_select && UPPER_CONST_RE.is_match(trimmed) {
                continue;
            }
            return true;
        }
    }
    false
}

/// Scans JS/TS template literals containing HTML tags and returns the first unsafe `${...}` expression.
pub(crate) fn find_unsafe_html_interpolation(src: &str) -> Option<String> {
    let safe_vars: HashSet<String> = SAFE_VAR_ASSIGN_RE
        .captures_iter(src)
        .filter_map(|cap| cap.get(1).map(|m| m.as_str().to_string()))
        .collect();

    let mut idx = 0;
    let bytes = src.as_bytes();
    while idx < bytes.len() {
        if bytes[idx] == b'`'
            && let Some((tpl, end)) = scan_template_literal(src, idx)
        {
            if HTML_TAG_RE.is_match(&tpl) {
                for expr in extract_template_interpolations(&tpl) {
                    let trimmed = expr.trim();
                    if safe_vars.contains(trimmed) || STATIC_TERNARY_RE.is_match(trimmed) {
                        continue;
                    }
                    if !SAFE_EXPR_RE.is_match(trimmed) {
                        return Some(trimmed.to_string());
                    }
                }
            }
            idx = end;
            continue;
        }
        idx += 1;
    }
    None
}

/// Returns `(inner_text, index_after_closing_backtick)` for a template literal starting at `start`.
fn scan_template_literal(src: &str, start: usize) -> Option<(String, usize)> {
    let bytes = src.as_bytes();
    if bytes.get(start) != Some(&b'`') {
        return None;
    }
    let mut i = start + 1;
    let mut brace_depth = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'$' if bytes.get(i + 1) == Some(&b'{') => {
                brace_depth += 1;
                i += 2;
            }
            b'{' if brace_depth > 0 => {
                brace_depth += 1;
                i += 1;
            }
            b'}' if brace_depth > 0 => {
                brace_depth -= 1;
                i += 1;
            }
            b'`' if brace_depth == 0 => {
                return Some((src[start + 1..i].to_string(), i + 1));
            }
            _ => i += 1,
        }
    }
    None
}

/// Extracts top-level `${...}` expressions from inside a template literal body.
fn extract_template_interpolations(body: &str) -> Vec<String> {
    let bytes = body.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b'$' && bytes.get(i + 1) == Some(&b'{') {
            let expr_start = i + 2;
            let mut j = expr_start;
            let mut depth = 1usize;
            while j < bytes.len() && depth > 0 {
                match bytes[j] {
                    b'\\' => j += 2,
                    b'\'' | b'"' => {
                        let quote = bytes[j];
                        j += 1;
                        while j < bytes.len() {
                            if bytes[j] == b'\\' {
                                j += 2;
                            } else if bytes[j] == quote {
                                j += 1;
                                break;
                            } else {
                                j += 1;
                            }
                        }
                    }
                    b'{' => {
                        depth += 1;
                        j += 1;
                    }
                    b'}' => {
                        depth -= 1;
                        if depth == 0 {
                            out.push(body[expr_start..j].to_string());
                        }
                        j += 1;
                    }
                    _ => j += 1,
                }
            }
            i = j;
            continue;
        }
        i += 1;
    }
    out
}

fn check_skip_markers_and_suppressions(
    root: &Path,
    has_git_head: bool,
    test_files: &[&PathBuf],
    failures: &mut Vec<String>,
) -> bool {
    let mut added_skip_marker = false;
    if has_git_head {
        if let Ok(diff) = run_cmd(
            "git",
            &[
                "diff",
                "HEAD",
                "--no-ext-diff",
                "--no-color",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                "--unified=0",
            ],
            root,
            20,
        ) && !diff.timed_out
            && diff.exit_code == Some(0)
        {
            let mut cur_file: Option<String> = None;
            let mut added_all = Vec::new();
            let mut flagged_skip_files = HashSet::new();
            for line in diff.stdout.lines() {
                if let Some(rest) = line.strip_prefix("+++ b/") {
                    cur_file = Some(rest.to_string());
                    continue;
                }
                if line.starts_with("+++ ") {
                    cur_file = None;
                    continue;
                }
                if let Some(content) = line.strip_prefix('+')
                    && !line.starts_with("+++")
                {
                    added_all.push(content);
                    if let Some(file_rel) = cur_file.as_deref() {
                        let p_cur = root.join(file_rel);
                        if (is_test_path(root, &p_cur) || file_ext(&p_cur) == "rs")
                            && SKIP_RE.is_match(content)
                        {
                            added_skip_marker = true;
                            if flagged_skip_files.insert(file_rel.to_string()) {
                                failures.push(format!(
                                    "newly added skipped/focused test marker in {file_rel}"
                                ));
                            }
                        }
                    }
                }
            }
            if SUPPRESSION_RE.is_match(&added_all.join("\n")) {
                failures.push("newly added lint/type suppression in git diff".to_string());
            }
        }

        if let Ok(untracked) = run_cmd(
            "git",
            &["ls-files", "--others", "--exclude-standard"],
            root,
            15,
        ) && !untracked.timed_out
            && untracked.exit_code == Some(0)
        {
            for rel_u in untracked.stdout.lines() {
                let rel_u = rel_u.trim();
                if rel_u.is_empty() {
                    continue;
                }
                let p_u = root.join(rel_u);
                if p_u.is_file()
                    && !has_skip_dir(root, &p_u)
                    && SRC_EXTS.contains(&file_ext(&p_u))
                    && is_test_path(root, &p_u)
                    && SKIP_RE.is_match(&read_lossy(&p_u))
                {
                    added_skip_marker = true;
                    failures.push(format!(
                        "skipped/focused test marker in untracked test file {rel_u}"
                    ));
                }
            }
        }
    } else {
        for path in test_files {
            let rel = rel_posix(root, path);
            if SKIP_RE.is_match(&read_lossy(path)) {
                added_skip_marker = true;
                failures.push(format!("skipped/focused test marker in {rel}"));
            }
        }
    }

    added_skip_marker
}

fn check_syntax(root: &Path, src_files: &[PathBuf], failures: &mut Vec<String>) {
    if find_in_path("node").is_some() {
        for path in src_files {
            if JS_EXTS.contains(&file_ext(path)) {
                let rel = rel_posix(root, path);
                let path_str = path.to_string_lossy();
                match run_cmd("node", &["--check", &path_str], root, 30) {
                    Ok(out) if out.timed_out => {
                        failures.push(format!("node --check timed out for {rel}"));
                    }
                    Ok(out) if out.exit_code != Some(0) => {
                        let msg = first_nonempty(&out.stderr, &out.stdout);
                        failures.push(format!(
                            "syntax error in {rel}: {}",
                            take_chars(msg.trim(), 200)
                        ));
                    }
                    Err(err) => failures.push(format!("node --check failed for {rel}: {err}")),
                    _ => {}
                }
            }
        }
    }

    let has_py = src_files.iter().any(|p| file_ext(p) == "py");
    if has_py && find_in_path("python3").is_some() {
        for path in src_files {
            if file_ext(path) == "py" {
                let rel = rel_posix(root, path);
                let path_str = path.to_string_lossy();
                match run_cmd(
                    "python3",
                    &[
                        "-c",
                        "import ast,sys; ast.parse(open(sys.argv[1],'r',encoding='utf-8',errors='replace').read(), filename=sys.argv[1])",
                        &path_str,
                    ],
                    root,
                    20,
                ) {
                    Ok(out) if out.timed_out => {
                        failures.push(format!("python syntax check timed out for {rel}"));
                    }
                    Ok(out) if out.exit_code != Some(0) => {
                        let msg = first_nonempty(&out.stderr, &out.stdout);
                        failures.push(format!(
                            "python syntax error in {rel}: {}",
                            tail_chars(msg.trim(), 200)
                        ));
                    }
                    _ => {}
                }
            }
        }
    }
}

struct PolyglotContext {
    has_git_head: bool,
    added_skip_marker: bool,
    has_node_tests: bool,
    has_py_tests: bool,
    timeouts: CheckTimeouts,
}

fn run_polyglot_checks(root: &Path, ctx: &PolyglotContext, failures: &mut Vec<String>) -> u64 {
    let has_git_head = ctx.has_git_head;
    let added_skip_marker = ctx.added_skip_marker;
    let has_node_tests = ctx.has_node_tests;
    let has_py_tests = ctx.has_py_tests;
    let timeouts = ctx.timeouts;
    let has_cargo = root.join("Cargo.toml").is_file() && find_in_path("cargo").is_some();
    let has_go = root.join("go.mod").is_file() && find_in_path("go").is_some();
    let has_blood = root.join("package.blood").is_file() && find_in_path("blood").is_some();
    let pkg_status = read_package_json(root);
    let pkg_valid = matches!(pkg_status, Some(Ok(_)));
    let pkg_value = match pkg_status {
        Some(Ok(val)) => Some(val),
        Some(Err(err)) => {
            if !has_cargo && !has_go && !has_blood {
                failures.push(format!("invalid package.json: {err}"));
            }
            None
        }
        None => None,
    };
    let pkg_scripts = pkg_value.as_ref().and_then(|v| v.get("scripts"));

    if has_cargo {
        match run_cmd("cargo", &["check", "--offline"], root, timeouts.cargo_check) {
            Ok(out) if out.timed_out => {
                failures.push(format!(
                    "cargo check timed out after {}s",
                    timeouts.cargo_check
                ));
            }
            Ok(out) if out.exit_code != Some(0) => {
                failures.push(format!(
                    "cargo check failed: {}",
                    tail_chars(first_nonempty(&out.stderr, &out.stdout).trim(), 250)
                ));
            }
            Err(err) => failures.push(format!("cargo check failed to run: {err}")),
            _ => {}
        }
    }

    if has_go {
        match run_cmd("go", &["vet", "./..."], root, timeouts.go_vet) {
            Ok(out) if out.timed_out => {
                failures.push(format!("go vet timed out after {}s", timeouts.go_vet));
            }
            Ok(out) if out.exit_code != Some(0) => {
                failures.push(format!(
                    "go vet failed: {}",
                    tail_chars(first_nonempty(&out.stderr, &out.stdout).trim(), 250)
                ));
            }
            Err(err) => failures.push(format!("go vet failed to run: {err}")),
            _ => {}
        }
    }

    if has_blood {
        for sub in ["check", "lint", "build"] {
            match run_cmd("blood", &["--frozen", sub], root, timeouts.blood) {
                Ok(out) if out.timed_out => {
                    failures.push(format!(
                        "blood --frozen {sub} timed out after {}s",
                        timeouts.blood
                    ));
                }
                Ok(out) if out.exit_code != Some(0) => {
                    failures.push(format!(
                        "blood --frozen {sub} failed: {}",
                        tail_chars(first_nonempty(&out.stderr, &out.stdout).trim(), 250)
                    ));
                }
                Err(err) => failures.push(format!("blood --frozen {sub} failed to run: {err}")),
                _ => {}
            }
        }
    }

    if !has_cargo
        && !has_go
        && !has_blood
        && root.join("tsconfig.json").is_file()
        && let Some(tsc_bin) = find_node_bin(root, "tsc")
    {
        let tsc_str = tsc_bin.to_string_lossy();
        match run_cmd(&tsc_str, &["--noEmit", "-p", "."], root, timeouts.tsc) {
            Ok(out) if out.timed_out => {
                failures.push(format!("tsc --noEmit timed out after {}s", timeouts.tsc));
            }
            Ok(out) if out.exit_code != Some(0) => {
                failures.push(format!(
                    "tsc --noEmit failed: {}",
                    tail_chars(first_nonempty(&out.stderr, &out.stdout).trim(), 250)
                ));
            }
            Err(err) => failures.push(format!("tsc --noEmit failed to run: {err}")),
            _ => {}
        }
    }

    if !has_cargo && !has_go && !has_blood && pkg_valid && find_in_path("npm").is_some() {
        let build_script = pkg_scripts
            .and_then(|s| s.get("build"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        if !build_script.is_empty()
            && ESBUILD_RE.is_match(build_script)
            && find_node_bin(root, "esbuild").is_some()
        {
            match run_cmd("npm", &["run", "build", "--silent"], root, timeouts.esbuild) {
                Ok(out) if out.timed_out => {
                    failures.push(format!(
                        "esbuild build timed out after {}s",
                        timeouts.esbuild
                    ));
                }
                Ok(out) if out.exit_code != Some(0) => {
                    failures.push(format!(
                        "esbuild build failed: {}",
                        tail_chars(first_nonempty(&out.stderr, &out.stdout).trim(), 250)
                    ));
                }
                Err(err) => failures.push(format!("esbuild build failed to run: {err}")),
                _ => {}
            }
        }
    }

    let mut ran_tests = false;
    let mut passed_tests = 0u64;
    let verify_sh = root.join("scripts").join("verify.sh");

    if has_cargo {
        ran_tests = true;
        match run_cmd("cargo", &["test", "--offline"], root, timeouts.cargo_test) {
            Ok(out) if out.timed_out => {
                failures.push(format!(
                    "cargo test timed out after {}s",
                    timeouts.cargo_test
                ));
            }
            Ok(out) => {
                let combined = out.combined();
                let passed: u64 = sum_captures(&CARGO_PASSED_RE, &combined);
                let ignored: u64 = sum_captures(&CARGO_IGNORED_RE, &combined);
                if out.exit_code != Some(0) {
                    failures.push(format!(
                        "cargo test failed: {}",
                        tail_chars(combined.trim(), 300)
                    ));
                } else if passed < 1 {
                    failures.push("vacuous cargo test run (0 passed)".to_string());
                } else if ignored > 0 && (!has_git_head || added_skip_marker) {
                    failures.push(format!("ignored cargo tests detected ({ignored})"));
                } else {
                    passed_tests += passed;
                }
            }
            Err(err) => failures.push(format!("cargo test failed to run: {err}")),
        }
    } else if has_go {
        ran_tests = true;
        match run_cmd("go", &["test", "-v", "./..."], root, timeouts.go_test) {
            Ok(out) if out.timed_out => {
                failures.push(format!("go test timed out after {}s", timeouts.go_test));
            }
            Ok(out) => {
                let combined = out.combined();
                let passed = GO_PASS_RE.find_iter(&combined).count() as u64;
                let skipped = GO_SKIP_RE.find_iter(&combined).count() as u64;
                if out.exit_code != Some(0) || passed < 1 {
                    failures.push(format!(
                        "go test failed or empty (rc={:?}, passed={passed}): {}",
                        out.exit_code,
                        tail_chars(combined.trim(), 300)
                    ));
                } else if skipped > 0 && (!has_git_head || added_skip_marker) {
                    failures.push(format!("skipped go tests detected ({skipped})"));
                } else {
                    passed_tests += passed;
                }
            }
            Err(err) => failures.push(format!("go test failed to run: {err}")),
        }
    } else if has_blood {
        ran_tests = true;
        match run_cmd("blood", &["--frozen", "test"], root, timeouts.blood) {
            Ok(out) if out.timed_out => {
                failures.push(format!(
                    "blood --frozen test timed out after {}s",
                    timeouts.blood
                ));
            }
            Ok(out) => {
                let combined = out.combined();
                let passed = last_capture_u64(&BLOOD_PASS_RE, &combined).unwrap_or(0);
                let skipped = last_capture_u64(&BLOOD_SKIP_RE, &combined).unwrap_or(0);
                if out.exit_code != Some(0) || combined.trim().is_empty() {
                    failures.push(format!(
                        "blood --frozen test failed or empty (rc={:?}): {}",
                        out.exit_code,
                        tail_chars(combined.trim(), 300)
                    ));
                } else if skipped > 0 && (!has_git_head || added_skip_marker) {
                    failures.push(format!("skipped blood tests detected ({skipped})"));
                } else {
                    passed_tests += passed.max(1);
                }
            }
            Err(err) => failures.push(format!("blood --frozen test failed to run: {err}")),
        }
    } else if root.join("package.json").is_file()
        && find_in_path("node").is_some()
        && (has_node_tests || !has_py_tests)
    {
        if pkg_valid {
            let test_script = pkg_scripts
                .and_then(|s| s.get("test"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            if test_script.is_empty()
                || test_script
                    .to_ascii_lowercase()
                    .contains("no test specified")
            {
                failures.push("package.json missing runnable test script".to_string());
            } else if !has_node_tests {
                failures.push("no JS/TS test files found".to_string());
            } else {
                ran_tests = true;
                let (prog, args): (&str, &[&str]) = if test_script == "node --test" {
                    ("node", &["--test", "--test-reporter=tap"])
                } else {
                    ("npm", &["test", "--silent"])
                };
                match run_cmd(prog, args, root, timeouts.node_test) {
                    Ok(out) if out.timed_out => {
                        failures.push(format!(
                            "node test run timed out after {}s",
                            timeouts.node_test
                        ));
                    }
                    Ok(out) => {
                        let combined = out.combined();
                        let t_cnt = last_capture_u64(&NODE_TESTS_RE, &combined).unwrap_or(0);
                        let p_cnt = last_capture_u64(&NODE_PASS_RE, &combined).unwrap_or(0);
                        let s_cnt = last_capture_u64(&NODE_SKIP_RE, &combined).unwrap_or(0);
                        let f_cnt = last_capture_u64(&NODE_FAIL_RE, &combined).unwrap_or(0);
                        if out.exit_code != Some(0) || f_cnt > 0 {
                            failures.push(format!(
                                "tests failed (rc={:?}, pass={p_cnt}, fail={f_cnt}): {}",
                                out.exit_code,
                                tail_chars(combined.trim(), 300)
                            ));
                        } else if t_cnt < 1 || p_cnt < 1 {
                            failures
                                .push(format!("vacuous test run (tests={t_cnt}, pass={p_cnt})"));
                        } else if s_cnt > 0 && (!has_git_head || added_skip_marker) {
                            failures.push(format!("skipped tests detected (skipped={s_cnt})"));
                        } else {
                            passed_tests += p_cnt;
                        }
                    }
                    Err(err) => failures.push(format!("node test run failed to start: {err}")),
                }
            }
        }
    } else if has_py_tests && find_in_path("pytest").is_some() {
        ran_tests = true;
        match run_cmd("pytest", &["-q"], root, timeouts.py_test) {
            Ok(out) if out.timed_out => {
                failures.push(format!("pytest timed out after {}s", timeouts.py_test));
            }
            Ok(out) => {
                let combined = out.combined();
                let passed = last_capture_u64(&PYTEST_PASS_RE, &combined).unwrap_or(0);
                let skipped = last_capture_u64(&PYTEST_SKIP_RE, &combined).unwrap_or(0);
                if out.exit_code != Some(0) || passed < 1 {
                    failures.push(format!(
                        "pytest failed or empty (rc={:?}, passed={passed}): {}",
                        out.exit_code,
                        tail_chars(combined.trim(), 300)
                    ));
                } else if skipped > 0 && (!has_git_head || added_skip_marker) {
                    failures.push(format!("skipped pytest tests ({skipped})"));
                } else {
                    passed_tests += passed;
                }
            }
            Err(err) => failures.push(format!("pytest failed to run: {err}")),
        }
    } else if has_py_tests {
        ran_tests = true;
        match run_cmd(
            "python3",
            &["-m", "unittest", "discover", "-q"],
            root,
            timeouts.py_test,
        ) {
            Ok(out) if out.timed_out => {
                failures.push(format!("unittest timed out after {}s", timeouts.py_test));
            }
            Ok(out) => {
                let combined = out.combined();
                let ran = last_capture_u64(&UNITTEST_RAN_RE, &combined).unwrap_or(0);
                let skipped = last_capture_u64(&UNITTEST_SKIP_RE, &combined).unwrap_or(0);
                if out.exit_code != Some(0) || ran < 1 {
                    failures.push(format!(
                        "unittest failed or empty (rc={:?}, ran={ran}): {}",
                        out.exit_code,
                        tail_chars(combined.trim(), 300)
                    ));
                } else if skipped > 0 && (!has_git_head || added_skip_marker) {
                    failures.push(format!("skipped unittest tests ({skipped})"));
                } else {
                    passed_tests += ran;
                }
            }
            Err(err) => failures.push(format!("unittest failed to run: {err}")),
        }
    } else if is_executable_file(&verify_sh) {
        ran_tests = true;
        let verify_str = verify_sh.to_string_lossy();
        match run_cmd(&verify_str, &[], root, timeouts.verify_sh) {
            Ok(out) if out.timed_out => {
                failures.push(format!(
                    "scripts/verify.sh timed out after {}s",
                    timeouts.verify_sh
                ));
            }
            Ok(out) if out.exit_code != Some(0) || out.stdout.trim().is_empty() => {
                failures.push(format!(
                    "scripts/verify.sh failed or vacuous (rc={:?}): {}",
                    out.exit_code,
                    tail_chars(first_nonempty(&out.stderr, &out.stdout).trim(), 300)
                ));
            }
            Ok(_) => passed_tests += 1,
            Err(err) => failures.push(format!("scripts/verify.sh failed to run: {err}")),
        }
    }

    if !ran_tests {
        failures.push("no runnable automated test suite detected".to_string());
    }

    passed_tests
}

fn read_lossy(path: &Path) -> String {
    fs::read(path)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default()
}

fn rel_posix(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn first_nonempty<'a>(a: &'a str, b: &'a str) -> &'a str {
    if a.trim().is_empty() { b } else { a }
}

fn take_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

fn tail_chars(s: &str, max_chars: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_chars {
        s.to_string()
    } else {
        chars[chars.len() - max_chars..].iter().collect()
    }
}

fn tail_lines(s: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = s.lines().collect();
    if lines.len() <= max_lines {
        s.to_string()
    } else {
        lines[lines.len() - max_lines..].join("\n")
    }
}

fn sum_captures(rx: &Regex, text: &str) -> u64 {
    rx.captures_iter(text)
        .filter_map(|cap| cap.get(1).and_then(|m| m.as_str().parse::<u64>().ok()))
        .sum()
}

fn last_capture_u64(rx: &Regex, text: &str) -> Option<u64> {
    rx.captures_iter(text)
        .filter_map(|cap| cap.get(1).and_then(|m| m.as_str().parse::<u64>().ok()))
        .last()
}
