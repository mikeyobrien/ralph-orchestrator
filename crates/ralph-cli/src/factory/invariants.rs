//! Pure-Rust black-box invariant verifier gates (`red-gate`, `dispute-gate`, lock integrity, safe promotion).

use super::checks::run_cmd;
use super::detect::find_in_path;
use chrono::Utc;
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Instant;

const INV_DIR_REL: &str = ".ralph-invariants";
const INV_HELPERS_NAME: &str = "_helpers.mjs";
pub(crate) const INV_HELPERS_REL: &str = ".ralph-invariants/_helpers.mjs";
const INV_SCRIPT_REL: &str = ".ralph-invariants/verify_invariants.mjs";
const SHA_FILE_REL: &str = ".ralph/invariants.sha256";
const PRIOR_MANIFEST_REL: &str = ".ralph/prior-invariants.sha256";
const RED_ATTEMPTS_REL: &str = ".ralph/invariant-red-attempts";
const TOTAL_RED_ATTEMPTS_REL: &str = ".ralph/invariant-red-attempts-total";
const DISPUTE_COUNT_REL: &str = ".ralph/invariant-dispute-count";
const DISPUTE_JSON_REL: &str = ".ralph/invariant-dispute.json";
const RED_PROOF_REL: &str = ".ralph/invariant-red-proof.json";
const PROMOTION_REL: &str = ".ralph/invariant-promotion.json";
const MAX_DISPUTES: u64 = 1;
const HARD_LINE_CEILING: usize = 250;

/// Zero-dependency read-only Node ESM helper module materialized at `.ralph-invariants/_helpers.mjs`.
pub(crate) const NODE_HELPERS_TEMPLATE: &str = "\
import { mkdtempSync, readdirSync, readFileSync, rmSync, statSync } from 'node:fs';
import { spawnSync } from 'node:child_process';
import { tmpdir } from 'node:os';
import { join, relative } from 'node:path';

export async function withTempDir(fn, prefix = 'ralph-inv-') {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  try {
    return await fn(dir);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

export function runCli(cmd, args = [], opts = {}) {
  const { cwd, input, env, timeoutMs = 15_000 } = opts;
  const res = spawnSync(cmd, args, {
    cwd,
    input,
    env: env ? { ...process.env, ...env } : process.env,
    encoding: 'utf8',
    timeout: timeoutMs,
  });
  return {
    status: res.status,
    stdout: res.stdout ?? '',
    stderr: res.stderr ?? '',
    signal: res.signal ?? null,
    error: res.error ?? null,
  };
}

export async function withHttpServer(server, fn) {
  if (!server.listening) {
    await new Promise((resolve, reject) => {
      const onError = (err) => { server.off('listening', onListening); reject(err); };
      const onListening = () => { server.off('error', onError); resolve(); };
      server.once('error', onError);
      server.once('listening', onListening);
      server.listen(0, '127.0.0.1');
    });
  }
  const addr = server.address();
  const port = typeof addr === 'object' && addr ? addr.port : 0;
  const url = `http://127.0.0.1:${port}`;
  try {
    return await fn(url, port);
  } finally {
    server.closeAllConnections?.();
    await new Promise((resolve) => server.close(() => resolve()));
  }
}

export async function withSqliteDb(fn) {
  return withTempDir((dir) => fn(join(dir, 'test.sqlite'), dir), 'ralph-db-');
}

function isTestRelPath(rel) {
  const parts = rel.split(/[\\\\/]/);
  if (parts.some((p) => p === 'test' || p === 'tests' || p === '__tests__')) return true;
  const base = parts[parts.length - 1].toLowerCase();
  return base.includes('.test.') || base.includes('_test.') || base.startsWith('test_');
}

export function countNonTestLoc(root, dirs = ['bin', 'src']) {
  let total = 0;
  const walk = (dir) => {
    let entries;
    try { entries = readdirSync(dir, { withFileTypes: true }); } catch { return; }
    for (const entry of entries) {
      if (entry.name === 'node_modules' || entry.name === '.git') continue;
      const full = join(dir, entry.name);
      if (entry.isDirectory()) { walk(full); continue; }
      if (!entry.isFile() || isTestRelPath(relative(root, full))) continue;
      const buf = readFileSync(full);
      for (let i = 0; i < buf.length; i++) if (buf[i] === 10) total++;
    }
  };
  for (const sub of dirs) {
    const target = join(root, sub);
    try { if (statSync(target).isDirectory()) walk(target); } catch { /* absent */ }
  }
  return total;
}
";

const BANNED_MOCK_PKGS: &[&str] = &[
    "sinon",
    "nock",
    "msw",
    "jest",
    "vitest",
    "proxyquire",
    "rewire",
    "testdouble",
    "memfs",
    "mock-fs",
    "faker",
    "@faker-js/faker",
    "supertest-mock",
];

static HEX64_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9a-f]{64}$").expect("valid hex64 regex"));
static DIGITS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9]+$").expect("valid digits regex"));
static IMPORT_SPEC_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?:\bimport\s+(?:[\s\S]*?\s+from\s+)?|\bimport\s*\(\s*|\brequire\s*\(\s*)['"]([^'"]+)['"]"#)
        .expect("valid import spec regex")
});
static BANNED_SEG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[/._-])(mock|mocks|__mocks__|fake|fakes|stub|stubs|standin|stand-in)(?:[/._-]|$)")
        .expect("valid banned seg regex")
});
static NODE_TEST_MOCK_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"\bimport\s*\{[^}]*\bmock\b[^}]*\}\s*from\s*['"]node:test['"]"#)
        .expect("valid node:test mock regex")
});
static MOCK_CALL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\bmock\.(?:fn|method|module|getter|setter|timers)\s*\(")
        .expect("valid mock call regex")
});
static FETCH_PATCH_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:globalThis|global)\.fetch\s*=").expect("valid fetch patch regex")
});
static NS_STAR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\bimport\s+\*\s+as\s+([A-Za-z_$][\w$]*)\s+from\b").expect("valid ns star regex")
});
static NS_DYN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:const|let|var)\s+([A-Za-z_$][\w$]*)\s*=\s*await\s+import\s*\(")
        .expect("valid ns dyn regex")
});
static INLINE_DYN_KEYS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:Object\.keys|Object\.getOwnPropertyNames|Reflect\.ownKeys)\s*\(\s*await\s+import\s*\(")
        .expect("valid inline dyn keys regex")
});
static ASSERT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:assert\b|AssertionError\b|throw\s+new\s+Error\b)")
        .expect("valid assert regex")
});
static PROBE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\b(?:fetch\s*\(|http\.request|http\.createServer|spawn\s*\(|spawnSync\s*\(|execFile\s*\(|execFileSync\s*\(|DatabaseSync\b|import\s*\(|net\.connect|createConnection|runCli\s*\(|withHttpServer\s*\(|withSqliteDb\s*\()",
    )
    .expect("valid probe regex")
});

/// Result of checking and running locked `.ralph-invariants/*.mjs` scripts.
#[derive(Debug, Clone, Default)]
pub(crate) struct InvariantVerifyResult {
    pub(crate) tamper_failures: Vec<String>,
    pub(crate) run_failures: Vec<String>,
    pub(crate) invariants_passed: u64,
    pub(crate) current_sha256: Option<String>,
}

/// Output emitted by `red-gate` or `dispute-gate`.
#[derive(Debug, Clone)]
pub(crate) struct GateEventResult {
    pub(crate) event_topic: &'static str,
    pub(crate) payload: serde_json::Value,
}

#[derive(Debug, Serialize, Deserialize)]
struct PriorHashEntry {
    file: String,
    sha256: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct PromotionRecord {
    status: String,
    promotable: bool,
    checks_green: bool,
    loop_complete: bool,
    script_path: String,
    sha256: String,
    timestamp_iso: String,
}

/// Returns true if `.ralph/invariants.sha256` exists.
pub(crate) fn has_current_lock(root: &Path) -> bool {
    root.join(SHA_FILE_REL).is_file()
}

/// Returns the SHA-256 hex digest of the compiled-in `_helpers.mjs` template.
pub(crate) fn expected_helpers_sha256() -> String {
    sha256_bytes(NODE_HELPERS_TEMPLATE.as_bytes())
}

/// Materializes read-only `.ralph-invariants/_helpers.mjs` if absent, or verifies
/// its integrity fail-closed against the compiled-in template if already present.
pub(crate) fn ensure_node_helpers(root: &Path) -> Result<String, String> {
    let inv_dir = root.join(INV_DIR_REL);
    fs::create_dir_all(&inv_dir)
        .map_err(|e| format!("failed to create {INV_DIR_REL}/ for _helpers.mjs: {e}"))?;
    let helper_path = inv_dir.join(INV_HELPERS_NAME);
    let expected = expected_helpers_sha256();

    if fs::symlink_metadata(&helper_path).is_ok() {
        let actual = sha256_regular_in_dir(&inv_dir, &helper_path, INV_HELPERS_REL)?;
        if actual != expected {
            return Err(format!(
                "{INV_HELPERS_REL} TAMPERED: expected {} got {}",
                &expected[..12],
                &actual[..12]
            ));
        }
        set_readonly_mode(&helper_path);
        return Ok(actual);
    }

    fs::write(&helper_path, NODE_HELPERS_TEMPLATE)
        .map_err(|e| format!("failed to write {INV_HELPERS_REL}: {e}"))?;
    set_readonly_mode(&helper_path);
    Ok(expected)
}

#[cfg(unix)]
fn set_readonly_mode(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = fs::metadata(path) {
        let mut perms = meta.permissions();
        perms.set_mode(0o444);
        let _ = fs::set_permissions(path, perms);
    }
}

#[cfg(not(unix))]
fn set_readonly_mode(_path: &Path) {}

fn read_helpers_sha_from_lock(sha_file: &Path) -> Result<Option<String>, String> {
    if !sha_file.is_file() {
        return Ok(None);
    }
    let raw = fs::read_to_string(sha_file).unwrap_or_default();
    for line in raw.lines().skip(1) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let Some(hash) = parts.next() else {
            continue;
        };
        let Some(name) = parts.next() else {
            continue;
        };
        let norm_name = name
            .trim()
            .trim_start_matches("./")
            .trim_start_matches(".ralph-invariants/");
        if norm_name == INV_HELPERS_NAME {
            if !HEX64_RE.is_match(hash) {
                return Err(format!(
                    "corrupt {INV_HELPERS_NAME} entry in {SHA_FILE_REL}"
                ));
            }
            return Ok(Some(hash.to_string()));
        }
    }
    Ok(None)
}

fn check_helpers_integrity(
    inv_dir: &Path,
    sha_file: &Path,
    context: Option<&str>,
) -> Result<Option<String>, String> {
    let helper_path = inv_dir.join(INV_HELPERS_NAME);
    let lock_sha = read_helpers_sha_from_lock(sha_file)?;
    let helper_exists = fs::symlink_metadata(&helper_path).is_ok();
    if lock_sha.is_none() && !helper_exists {
        return Ok(None);
    }
    let suffix = context.map_or_else(String::new, |c| format!(" {c}"));
    let actual = sha256_regular_in_dir(inv_dir, &helper_path, INV_HELPERS_REL)
        .map_err(|err| format!("{err}{suffix}"))?;
    let expected_builtin = expected_helpers_sha256();
    if actual != expected_builtin {
        return Err(format!(
            "{INV_HELPERS_REL} TAMPERED{suffix}: expected {} got {}",
            &expected_builtin[..12],
            &actual[..12]
        ));
    }
    if let Some(expected_lock) = lock_sha
        && actual != expected_lock
    {
        return Err(format!(
            "{INV_HELPERS_REL} TAMPERED{suffix}: lock expected {} got {}",
            &expected_lock[..12],
            &actual[..12]
        ));
    }
    Ok(Some(actual))
}

/// Deletes `.ralph/invariant-promotion.json` if present (fail closed).
pub(crate) fn delete_promotion_record(root: &Path) {
    let path = root.join(PROMOTION_REL);
    if path.exists() || path.symlink_metadata().is_ok() {
        let _ = fs::remove_file(path);
    }
}

/// Writes `PENDING_LOOP_COMPLETE` promotion record after `verify --invariants` passes.
pub(crate) fn write_pending_promotion(root: &Path, sha256: &str) {
    let _ = fs::create_dir_all(root.join(".ralph"));
    let record = PromotionRecord {
        status: "PENDING_LOOP_COMPLETE".to_string(),
        promotable: false,
        checks_green: true,
        loop_complete: false,
        script_path: INV_SCRIPT_REL.to_string(),
        sha256: sha256.to_string(),
        timestamp_iso: Utc::now().to_rfc3339(),
    };
    if let Ok(json) = serde_json::to_string_pretty(&record) {
        let _ = fs::write(root.join(PROMOTION_REL), format!("{json}\n"));
    }
}

/// Verifies `PENDING_LOOP_COMPLETE` matches `cur_sha` with `checks_green: true` and promotes it.
pub(crate) fn promote_if_pending_matches(root: &Path, cur_sha: &str) -> Result<(), String> {
    let path = root.join(PROMOTION_REL);
    if !path.is_file() {
        return Err(
            "missing .ralph/invariant-promotion.json (verify_gate did not emit checks.green for current wave)"
                .to_string(),
        );
    }
    let raw = fs::read_to_string(&path).map_err(|e| format!("unreadable promotion record: {e}"))?;
    let val: serde_json::Value = serde_json::from_str(&raw).unwrap_or_default();
    let checks_green = val.get("checks_green").and_then(|v| v.as_bool()) == Some(true);
    let sha_matches = val.get("sha256").and_then(|v| v.as_str()) == Some(cur_sha);
    if !checks_green || !sha_matches {
        return Err(
            "stale or unmatched .ralph/invariant-promotion.json (requires checks.green for current sha256)"
                .to_string(),
        );
    }
    let promoted = PromotionRecord {
        status: "PROMOTABLE".to_string(),
        promotable: true,
        checks_green: true,
        loop_complete: true,
        script_path: INV_SCRIPT_REL.to_string(),
        sha256: cur_sha.to_string(),
        timestamp_iso: Utc::now().to_rfc3339(),
    };
    let json = serde_json::to_string_pretty(&promoted)
        .map_err(|e| format!("failed to serialize promotion record: {e}"))?;
    fs::write(&path, format!("{json}\n"))
        .map_err(|e| format!("failed to write promotion record: {e}"))?;
    Ok(())
}

/// Verifies prior- and current-wave invariant SHA-256 locks and executes all locked verifiers.
pub(crate) fn verify_locked_invariants(root: &Path) -> InvariantVerifyResult {
    let mut result = InvariantVerifyResult::default();
    let inv_dir = root.join(INV_DIR_REL);
    let inv_script = root.join(INV_SCRIPT_REL);
    let sha_file = root.join(SHA_FILE_REL);

    let (prior_tamper, mut to_run, _prior_hashes) = check_prior_invariants(root, &inv_dir);
    result.tamper_failures.extend(prior_tamper);

    if let Err(err) = check_helpers_integrity(&inv_dir, &sha_file, None) {
        result.tamper_failures.push(err);
    }

    match check_current_invariant_lock(&sha_file, &inv_dir, &inv_script, None) {
        Ok(actual) => {
            result.current_sha256 = Some(actual);
            to_run.push((INV_SCRIPT_REL.to_string(), inv_script));
        }
        Err(err) => result.tamper_failures.push(err),
    }

    if !result.tamper_failures.is_empty() {
        return result;
    }

    for (label, path) in to_run {
        let path_str = path.to_string_lossy();
        match run_cmd("node", &[&path_str], root, 60) {
            Ok(out) if out.timed_out => {
                result
                    .run_failures
                    .push(format!("black-box invariant TIMED OUT after 60s ({label})"));
            }
            Ok(out) if out.exit_code != Some(0) => {
                let tail = tail_chars(out.combined().trim(), 350);
                result.run_failures.push(format!(
                    "black-box invariant FAILED ({label}, rc={:?}): {tail}",
                    out.exit_code
                ));
            }
            Ok(_) => result.invariants_passed += 1,
            Err(err) => {
                result.run_failures.push(format!(
                    "black-box invariant failed to run ({label}): {err}"
                ));
            }
        }
    }

    result
}

/// Runs `ralph factory invariants red-gate`.
pub(crate) fn run_red_gate(root: &Path, wave: u32) -> GateEventResult {
    let ralph_dir = root.join(".ralph");
    let _ = fs::create_dir_all(&ralph_dir);
    delete_promotion_record(root);

    let attempt = increment_counter(&root.join(RED_ATTEMPTS_REL), None);
    let total_attempts = increment_counter(&root.join(TOTAL_RED_ATTEMPTS_REL), Some(attempt));
    let dispute_count = read_dispute_count_signed(&root.join(DISPUTE_COUNT_REL));
    let prev_red_verified = read_prior_red_verified(&root.join(RED_PROOF_REL));
    let dispute_accepted = read_dispute_accepted(&root.join(DISPUTE_JSON_REL));
    let is_post_dispute = dispute_count >= 1 || dispute_accepted;
    let now_iso = Utc::now().to_rfc3339();

    let inv_dir = root.join(INV_DIR_REL);
    let inv_script = root.join(INV_SCRIPT_REL);
    let sha_file = root.join(SHA_FILE_REL);
    let proof_file = root.join(RED_PROOF_REL);

    let (mut failures, _to_run, prior_hashes) = check_prior_invariants(root, &inv_dir);

    let mut helpers_sha: Option<String> = None;
    let should_have_helpers = root.join("package.json").is_file()
        || fs::symlink_metadata(inv_dir.join(INV_HELPERS_NAME)).is_ok();
    if should_have_helpers {
        match ensure_node_helpers(root) {
            Ok(h) => helpers_sha = Some(h),
            Err(err) => failures.push(err),
        }
    }

    let inv_meta = fs::symlink_metadata(&inv_script);
    let mut sha_hex: Option<String> = None;
    match inv_meta {
        Ok(meta) if meta.file_type().is_symlink() => {
            failures.push(
                ".ralph-invariants/verify_invariants.mjs must be a regular file, not a symlink"
                    .to_string(),
            );
        }
        Ok(meta) if meta.is_file() => {
            if let Ok(raw_bytes) = fs::read(&inv_script) {
                sha_hex = Some(sha256_bytes(&raw_bytes));
                let raw_text = String::from_utf8_lossy(&raw_bytes);
                let physical_lines = raw_text.lines().count();
                if physical_lines > HARD_LINE_CEILING {
                    failures.push(format!(
                        "verify_invariants.mjs exceeds conciseness ceiling ({physical_lines} lines > {HARD_LINE_CEILING}; target <= 240)"
                    ));
                }
                let cleaned = strip_js_comments(&raw_text);
                let exec_lines = cleaned.lines().filter(|l| !l.trim().is_empty()).count();
                if exec_lines < 5 {
                    failures.push(format!(
                        "vacuous verify_invariants.mjs ({exec_lines} non-comment lines < 5)"
                    ));
                }
                failures.extend(validate_invariant_source(&cleaned));

                if find_in_path("node").is_none() {
                    failures.push("node missing for invariant syntax/red check".to_string());
                } else {
                    let script_str = inv_script.to_string_lossy();
                    match run_cmd("node", &["--check", &script_str], root, 15) {
                        Ok(out) if out.timed_out => {
                            failures.push(
                                "node --check timed out for verify_invariants.mjs".to_string(),
                            );
                        }
                        Ok(out) if out.exit_code != Some(0) => {
                            let msg = if out.stderr.trim().is_empty() {
                                out.stdout.trim()
                            } else {
                                out.stderr.trim()
                            };
                            failures.push(format!(
                                "syntax error in verify_invariants.mjs: {}",
                                take_chars(msg, 240)
                            ));
                        }
                        Err(err) => {
                            failures.push(format!("node --check failed to start: {err}"));
                        }
                        _ => {}
                    }
                }
            } else {
                failures.push("unreadable .ralph-invariants/verify_invariants.mjs".to_string());
            }
        }
        _ => {
            failures.push("missing .ralph-invariants/verify_invariants.mjs".to_string());
        }
    }

    let mut exit_code: Option<i32> = None;
    let mut timed_out = false;
    let mut duration_ms: u64 = 0;
    let mut stdout_tail = String::new();
    let mut stderr_tail = String::new();
    let mut status = "RED_VERIFIED";
    let mut prior_red_status: Option<&'static str> = None;

    if failures.is_empty() {
        let script_str = inv_script.to_string_lossy();
        let started = Instant::now();
        match run_cmd("node", &[&script_str], root, 60) {
            Ok(out) => {
                duration_ms = started.elapsed().as_millis() as u64;
                stdout_tail = tail_chars(&out.stdout, 600);
                stderr_tail = tail_chars(&out.stderr, 600);
                if out.timed_out {
                    timed_out = true;
                    exit_code = Some(124);
                    failures.push(
                        "verify_invariants.mjs timed out after 60s during pre-build red check"
                            .to_string(),
                    );
                } else {
                    exit_code = out.exit_code;
                    if out.exit_code == Some(0) {
                        if is_post_dispute && prev_red_verified {
                            status = "DISPUTE_REVERIFIED_GREEN";
                            prior_red_status = Some("RED_VERIFIED");
                        } else {
                            failures.push(
                                "RED-BEFORE-GREEN FAILED: verify_invariants.mjs exited 0 on pre-build workspace (rubber-stamp or already-satisfied verifier rejected)"
                                    .to_string(),
                            );
                        }
                    } else if is_post_dispute && prev_red_verified {
                        prior_red_status = Some("RED_VERIFIED");
                    }
                }
            }
            Err(err) => {
                duration_ms = started.elapsed().as_millis() as u64;
                failures.push(format!("failed to execute verify_invariants.mjs: {err}"));
            }
        }
    }

    if !failures.is_empty() {
        let _ = fs::remove_file(&sha_file);
        let proof = serde_json::json!({
            "status": "REJECTED",
            "promotable": false,
            "timestamp_iso": now_iso,
            "wave": wave,
            "attempt": attempt,
            "total_attempts": total_attempts,
            "dispute_count": dispute_count,
            "script_path": INV_SCRIPT_REL,
            "sha256": sha_hex,
            "exit_code": exit_code,
            "timed_out": timed_out,
            "duration_ms": duration_ms,
            "failures": failures,
            "stdout_tail": stdout_tail,
            "stderr_tail": stderr_tail,
            "prior_invariants": prior_hashes,
        });
        write_json_pretty(&proof_file, &proof);
        return GateEventResult {
            event_topic: if attempt < 2 {
                "invariants.invalid"
            } else {
                "loop.cancel"
            },
            payload: proof,
        };
    }

    if let Some(hex) = sha_hex.as_deref() {
        let lock_body = match helpers_sha.as_deref() {
            Some(h) => format!("{hex}  verify_invariants.mjs\n{h}  {INV_HELPERS_NAME}\n"),
            None => format!("{hex}\n"),
        };
        let _ = fs::write(&sha_file, lock_body);
    }
    let mut proof = serde_json::json!({
        "status": status,
        "promotable": false,
        "timestamp_iso": now_iso,
        "wave": wave,
        "attempt": attempt,
        "total_attempts": total_attempts,
        "dispute_count": dispute_count,
        "script_path": INV_SCRIPT_REL,
        "sha256": sha_hex,
        "exit_code": exit_code,
        "timed_out": false,
        "duration_ms": duration_ms,
        "stdout_tail": stdout_tail,
        "stderr_tail": stderr_tail,
        "prior_invariants": prior_hashes,
    });
    if let Some(prior_status) = prior_red_status {
        proof["prior_red_status"] = serde_json::Value::String(prior_status.to_string());
    }
    write_json_pretty(&proof_file, &proof);
    GateEventResult {
        event_topic: "invariants.locked",
        payload: proof,
    }
}

/// Runs `ralph factory invariants dispute-gate` (fail-closed max-1 escape hatch).
pub(crate) fn run_dispute_gate(root: &Path, repro: &str) -> GateEventResult {
    let ralph_dir = root.join(".ralph");
    let _ = fs::create_dir_all(&ralph_dir);
    delete_promotion_record(root);

    let inv_dir = root.join(INV_DIR_REL);
    let inv_script = root.join(INV_SCRIPT_REL);
    let sha_file = root.join(SHA_FILE_REL);
    let dispute_count_file = root.join(DISPUTE_COUNT_REL);
    let dispute_file = root.join(DISPUTE_JSON_REL);
    let attempts_file = root.join(RED_ATTEMPTS_REL);
    let now_iso = Utc::now().to_rfc3339();
    let repro_clip = take_chars(repro, 2000);

    let (count, count_invalid) = if dispute_count_file.is_file() {
        let raw = fs::read_to_string(&dispute_count_file).unwrap_or_default();
        let trimmed = raw.trim();
        if DIGITS_RE.is_match(trimmed) {
            match trimmed.parse::<u64>() {
                Ok(n) => (n, false),
                Err(_) => (MAX_DISPUTES, true),
            }
        } else {
            (MAX_DISPUTES, true)
        }
    } else {
        (0, false)
    };

    let (mut tamper_failures, _to_run, _prior_hashes) = check_prior_invariants(root, &inv_dir);

    if let Err(err) = check_helpers_integrity(&inv_dir, &sha_file, Some("before dispute")) {
        tamper_failures.push(err);
    }

    if let Err(err) =
        check_current_invariant_lock(&sha_file, &inv_dir, &inv_script, Some("before dispute"))
    {
        tamper_failures.push(err);
    }

    if !tamper_failures.is_empty() {
        let record = serde_json::json!({
            "status": "DISPUTE_REJECTED_TAMPER",
            "promotable": false,
            "timestamp_iso": now_iso,
            "dispute_count": count,
            "max_disputes": MAX_DISPUTES,
            "failures": tamper_failures,
            "repro": repro_clip,
        });
        write_json_pretty(&dispute_file, &record);
        return GateEventResult {
            event_topic: "loop.cancel",
            payload: record,
        };
    }

    if count_invalid || count >= MAX_DISPUTES {
        let msg = if count_invalid {
            "corrupt .ralph/invariant-dispute-count (fail closed)".to_string()
        } else {
            format!(
                "1-shot invariant dispute budget exhausted (count={count} >= max={MAX_DISPUTES})"
            )
        };
        let record = serde_json::json!({
            "status": "DISPUTE_EXHAUSTED",
            "promotable": false,
            "timestamp_iso": now_iso,
            "dispute_count": count,
            "max_disputes": MAX_DISPUTES,
            "failures": [msg],
            "repro": repro_clip,
        });
        write_json_pretty(&dispute_file, &record);
        return GateEventResult {
            event_topic: "loop.cancel",
            payload: record,
        };
    }

    let new_count = count + 1;
    let _ = fs::write(&dispute_count_file, format!("{new_count}\n"));
    let _ = fs::remove_file(&sha_file);
    let _ = fs::write(&attempts_file, "0\n");
    let record = serde_json::json!({
        "status": "DISPUTE_ACCEPTED",
        "promotable": false,
        "timestamp_iso": now_iso,
        "dispute_count": new_count,
        "max_disputes": MAX_DISPUTES,
        "repro": repro_clip,
    });
    write_json_pretty(&dispute_file, &record);
    GateEventResult {
        event_topic: "invariants.dispute.accepted",
        payload: record,
    }
}

/// Validates comment-stripped JS invariant code for mocks, exact-export equality, asserts, and probes.
pub(crate) fn validate_invariant_source(cleaned: &str) -> Vec<String> {
    let mut failures = Vec::new();

    for cap in IMPORT_SPEC_RE.captures_iter(cleaned) {
        let Some(spec_match) = cap.get(1) else {
            continue;
        };
        let spec = spec_match.as_str();
        let banned_pkg = BANNED_MOCK_PKGS
            .iter()
            .any(|pkg| spec == *pkg || spec.starts_with(&format!("{pkg}/")));
        if banned_pkg || BANNED_SEG_RE.is_match(spec) {
            failures.push(format!(
                "forbidden mock/stand-in import in verify_invariants.mjs: {spec}"
            ));
        }
    }

    if NODE_TEST_MOCK_RE.is_match(cleaned) {
        failures.push("forbidden node:test mock import in verify_invariants.mjs".to_string());
    }
    if MOCK_CALL_RE.is_match(cleaned) {
        failures.push("forbidden mock.* call in verify_invariants.mjs".to_string());
    }
    if FETCH_PATCH_RE.is_match(cleaned) {
        failures.push("forbidden global fetch monkey-patch in verify_invariants.mjs".to_string());
    }

    let mut ns_names = BTreeSet::new();
    for cap in NS_STAR_RE.captures_iter(cleaned) {
        if let Some(m) = cap.get(1) {
            ns_names.insert(m.as_str().to_string());
        }
    }
    for cap in NS_DYN_RE.captures_iter(cleaned) {
        if let Some(m) = cap.get(1) {
            ns_names.insert(m.as_str().to_string());
        }
    }
    if INLINE_DYN_KEYS_RE.is_match(cleaned) {
        failures.push(
            "forbidden closed exact-export equality on dynamic import namespace (use superset/capability checks)"
                .to_string(),
        );
    }
    for ns in ns_names {
        let esc = regex::escape(&ns);
        let closed_patterns = [
            format!(r"\bObject\.keys\s*\(\s*{esc}\s*\)\s*\.sort\s*\("),
            format!(r"\bReflect\.ownKeys\s*\(\s*{esc}\s*\)"),
            format!(r"\bObject\.getOwnPropertyNames\s*\(\s*{esc}\s*\)"),
            format!(r"\bdeep(?:Strict)?Equal\s*\(\s*Object\.keys\s*\(\s*{esc}\s*\)"),
            format!(r"\bObject\.keys\s*\(\s*{esc}\s*\)\s*\.length\s*==="),
            format!(r"\b(?:strictE|e)qual\s*\(\s*Object\.keys\s*\(\s*{esc}\s*\)\s*\.length\b"),
        ];
        if closed_patterns
            .iter()
            .any(|pat| Regex::new(pat).is_ok_and(|rx| rx.is_match(cleaned)))
        {
            failures.push(format!(
                "forbidden closed exact-export equality on module namespace '{ns}' (use superset/capability checks)"
            ));
        }
    }

    if !ASSERT_RE.is_match(cleaned) {
        failures.push(
            "verify_invariants.mjs contains no assertions (node:assert / throw new Error)"
                .to_string(),
        );
    }
    if !PROBE_RE.is_match(cleaned) {
        failures.push(
            "verify_invariants.mjs contains no real black-box probe (fetch / spawn / DatabaseSync / http / import)"
                .to_string(),
        );
    }

    failures
}

/// Strips `//` and `/* */` comments while preserving string and template literals.
pub(crate) fn strip_js_comments(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' | b'`' => {
                let quote = bytes[i];
                out.push(quote as char);
                i += 1;
                while i < bytes.len() {
                    let b = bytes[i];
                    if b == b'\\' && i + 1 < bytes.len() {
                        let ch_len = utf8_char_len(src, i + 1);
                        out.push_str(&src[i..i + 1 + ch_len]);
                        i += 1 + ch_len;
                    } else {
                        let ch_len = utf8_char_len(src, i);
                        out.push_str(&src[i..i + ch_len]);
                        i += ch_len;
                        if b == quote {
                            break;
                        }
                    }
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
            }
            _ => {
                let ch_len = utf8_char_len(src, i);
                out.push_str(&src[i..i + ch_len]);
                i += ch_len;
            }
        }
    }
    out
}

fn utf8_char_len(s: &str, idx: usize) -> usize {
    s[idx..].chars().next().map_or(1, char::len_utf8)
}

fn check_prior_invariants(
    root: &Path,
    inv_dir: &Path,
) -> (Vec<String>, Vec<(String, PathBuf)>, Vec<PriorHashEntry>) {
    let manifest_path = root.join(PRIOR_MANIFEST_REL);
    let mut tamper_failures = Vec::new();
    let mut to_run = Vec::new();
    let mut prior_hashes = Vec::new();

    if !manifest_path.is_file() {
        return (tamper_failures, to_run, prior_hashes);
    }

    let raw = fs::read_to_string(&manifest_path).unwrap_or_default();
    for raw_line in raw.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.splitn(2, char::is_whitespace);
        let Some(expected_sha) = parts.next() else {
            continue;
        };
        let Some(raw_name) = parts.next() else {
            tamper_failures.push(format!(
                "invalid prior-invariants.sha256 entry: {}",
                take_chars(line, 80)
            ));
            continue;
        };
        if !HEX64_RE.is_match(expected_sha) {
            tamper_failures.push(format!(
                "invalid prior-invariants.sha256 entry: {}",
                take_chars(line, 80)
            ));
            continue;
        }
        let mut rel_name = raw_name.trim().trim_start_matches("./");
        if let Some(stripped) = rel_name.strip_prefix(".ralph-invariants/") {
            rel_name = stripped;
        }
        if rel_name.is_empty()
            || rel_name.contains('/')
            || rel_name.contains('\\')
            || rel_name.contains("..")
        {
            tamper_failures.push(format!("invalid prior invariant filename: {rel_name}"));
            continue;
        }
        let p_prior = inv_dir.join(rel_name);
        let label = format!("{INV_DIR_REL}/{rel_name}");
        match sha256_regular_in_dir(inv_dir, &p_prior, &label) {
            Ok(actual) if actual != expected_sha => {
                tamper_failures.push(format!(
                    "prior invariant TAMPERED ({rel_name}): expected {} got {}",
                    &expected_sha[..12],
                    &actual[..12]
                ));
            }
            Ok(actual) => {
                to_run.push((label, p_prior));
                prior_hashes.push(PriorHashEntry {
                    file: rel_name.to_string(),
                    sha256: actual,
                });
            }
            Err(err) => tamper_failures.push(err),
        }
    }

    (tamper_failures, to_run, prior_hashes)
}

fn check_current_invariant_lock(
    sha_file: &Path,
    inv_dir: &Path,
    inv_script: &Path,
    context: Option<&str>,
) -> Result<String, String> {
    let suffix = context.map_or_else(String::new, |c| format!(" {c}"));
    if !sha_file.is_file() {
        return Err(if context.is_some() {
            format!("missing .ralph/invariants.sha256{suffix}")
        } else {
            "missing .ralph/invariants.sha256 (pre-build invariant red gate was bypassed or deleted)"
                .to_string()
        });
    }
    let raw_sha = fs::read_to_string(sha_file).unwrap_or_default();
    let expected = raw_sha.split_whitespace().next().unwrap_or("");
    if !HEX64_RE.is_match(expected) {
        return Err(if context.is_some() {
            format!("corrupt .ralph/invariants.sha256{suffix}")
        } else {
            "corrupt .ralph/invariants.sha256 (expected 64-char hex digest)".to_string()
        });
    }
    match sha256_regular_in_dir(inv_dir, inv_script, INV_SCRIPT_REL) {
        Ok(actual) if actual != expected => Err(format!(
            "verify_invariants.mjs TAMPERED{suffix}: expected {} got {}",
            &expected[..12],
            &actual[..12]
        )),
        Ok(actual) => Ok(actual),
        Err(err) => Err(format!("{err}{suffix}")),
    }
}

fn sha256_regular_in_dir(inv_dir: &Path, path: &Path, label: &str) -> Result<String, String> {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return Err(format!("missing locked invariant artifact: {label}"));
    };
    if meta.file_type().is_symlink() {
        return Err(format!("invariant symlink forbidden: {label}"));
    }
    if !meta.is_file() {
        return Err(format!("missing locked invariant artifact: {label}"));
    }
    let canon_dir = fs::canonicalize(inv_dir)
        .map_err(|_| format!("invariant path escapes {INV_DIR_REL}/: {label}"))?;
    let canon_path = fs::canonicalize(path)
        .map_err(|_| format!("invariant path escapes {INV_DIR_REL}/: {label}"))?;
    if !canon_path.starts_with(&canon_dir) {
        return Err(format!("invariant path escapes {INV_DIR_REL}/: {label}"));
    }
    let bytes =
        fs::read(&canon_path).map_err(|e| format!("unreadable invariant artifact {label}: {e}"))?;
    Ok(sha256_bytes(&bytes))
}

pub(crate) fn sha256_bytes(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn increment_counter(path: &Path, fallback: Option<u64>) -> u64 {
    let next = fs::read_to_string(path)
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(|n| n + 1)
        .unwrap_or_else(|| fallback.unwrap_or(1));
    let _ = fs::write(path, format!("{next}\n"));
    next
}

fn read_dispute_count_signed(path: &Path) -> i64 {
    if !path.is_file() {
        return 0;
    }
    fs::read_to_string(path)
        .ok()
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(-1)
}

fn read_prior_red_verified(path: &Path) -> bool {
    let Ok(raw) = fs::read_to_string(path) else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    val.get("status").and_then(|v| v.as_str()) == Some("RED_VERIFIED")
        || val.get("prior_red_status").and_then(|v| v.as_str()) == Some("RED_VERIFIED")
}

fn read_dispute_accepted(path: &Path) -> bool {
    let Ok(raw) = fs::read_to_string(path) else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    val.get("status").and_then(|v| v.as_str()) == Some("DISPUTE_ACCEPTED")
}

fn write_json_pretty(path: &Path, val: &serde_json::Value) {
    if let Ok(text) = serde_json::to_string_pretty(val) {
        let _ = fs::write(path, format!("{text}\n"));
    }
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
