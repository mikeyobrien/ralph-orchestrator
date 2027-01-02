//! CLI command for `ralph doctor`.

use anyhow::Result;
use clap::Parser;
use ralph_adapters::CliBackend;
use ralph_core::{
    CheckResult, CheckStatus, ConfigError, HatBackend, PreflightReport, RalphConfig, backend,
};
use std::collections::HashSet;
use std::env;
use std::ffi::OsString;
use std::path::Path;
use std::process::Command;

use crate::{ConfigSource, HatsSource};

/// Run first-run diagnostics and environment validation.
#[derive(Parser, Debug)]
pub struct DoctorArgs {}

pub async fn execute(
    config_sources: &[ConfigSource],
    hats_source: Option<&HatsSource>,
    _args: DoctorArgs,
    use_colors: bool,
) -> Result<()> {
    let source_label = crate::preflight::config_source_label(config_sources, hats_source);
    let config = crate::preflight::load_config_for_preflight(config_sources, hats_source).await?;

    let runner = ralph_core::PreflightRunner::default_checks();
    let preflight_report = runner.run_all(&config).await;

    let mut config_check = None;
    let mut other_checks = Vec::new();
    for check in preflight_report.checks {
        match check.name.as_str() {
            "config" => config_check = Some(check),
            "backend" => {}
            _ => other_checks.push(check),
        }
    }

    let mut checks = Vec::new();
    if let Some(check) = config_check {
        checks.push(check);
    }

    checks.push(hat_collection_check(&config));

    let backend_checks = backend_checks(&config, command_version_ok, command_exists);
    checks.extend(backend_checks);

    let auth_backends = auth_backend_names(&config);
    checks.push(auth_hint_check(&auth_backends, |key| env::var(key).ok()));

    checks.extend(other_checks);

    let report = report_from_checks(checks);
    crate::preflight::print_checks("Doctor", &report, &source_label, use_colors);

    if report.failures > 0 {
        std::process::exit(1);
    }

    Ok(())
}

fn backend_checks(
    config: &RalphConfig,
    version_ok: impl Fn(&str) -> bool,
    exists: impl Fn(&str) -> bool,
) -> Vec<CheckResult> {
    let mut checks = Vec::new();
    let mut seen = HashSet::new();
    // Probe each label once. Custom commands need only exist on PATH, since
    // running an arbitrary executable with --version may have side effects.
    let mut check = |backend: &str, command: &str, required: bool, probe: &dyn Fn(&str) -> bool| {
        let name = backend_check_name(backend, command);
        if !seen.insert(name.clone()) {
            return None;
        }
        if probe(command) {
            return Some(CheckResult::pass(
                &name,
                format!("{backend} CLI available ({command})"),
            ));
        }
        let detail = format!("Command not found or not executable: {command}");
        Some(if required {
            CheckResult::fail(&name, format!("{backend} CLI missing"), detail)
        } else {
            CheckResult::warn(
                &name,
                format!("{backend} CLI missing (optional for auto)"),
                detail,
            )
        })
    };

    match config.cli.backend.trim() {
        "auto" => {
            for entry in backend::iter() {
                checks.extend(check(entry.id, entry.command, false, &version_ok));
            }
            let any_available = checks.iter().any(|check| check.status == CheckStatus::Pass);
            checks.push(if any_available {
                CheckResult::pass("backend:auto", "Auto backend available")
            } else {
                CheckResult::fail(
                    "backend:auto",
                    "No supported backend found",
                    format!("Checked: {}", backend::default_priority().join(", ")),
                )
            });
        }
        "custom" => {
            let command = config.cli.command.as_deref().unwrap_or_default();
            if command.trim().is_empty() {
                checks.push(CheckResult::fail(
                    "backend:custom",
                    "Custom backend command missing",
                    "Set cli.command in ralph.yml",
                ));
            } else {
                let backend = canonical_backend_name("custom", Some(command));
                checks.extend(check(&backend, command, true, &exists));
            }
        }
        backend => {
            let backend = backend.to_lowercase();
            match command_for_named_backend(&backend, config.cli.command.as_deref()) {
                Ok(command) => checks.extend(check(&backend, &command, true, &version_ok)),
                Err(err) => checks.push(CheckResult::fail(
                    &format!("backend:{backend}"),
                    "Unknown backend",
                    err,
                )),
            }
        }
    }

    for (hat_id, hat) in &config.hats {
        let Some(backend) = &hat.backend else {
            continue;
        };
        match CliBackend::from_hat_backend(backend) {
            Ok(cli) => {
                let name = canonical_backend_name(&backend.to_cli_backend(), Some(&cli.command));
                let probe: &dyn Fn(&str) -> bool = match backend {
                    HatBackend::Custom { .. } => &exists,
                    _ => &version_ok,
                };
                checks.extend(check(&name, &cli.command, true, probe));
            }
            Err(_) => checks.push(CheckResult::fail(
                &format!("backend:hat:{hat_id}"),
                "Unknown hat backend",
                format!("Hat '{hat_id}' specifies an unknown backend"),
            )),
        }
    }
    checks
}

pub fn auth_hint_check(
    backends: &[String],
    env_lookup: impl Fn(&str) -> Option<String>,
) -> CheckResult {
    auth_hint_check_with_fs(backends, env_lookup, |p| p.exists())
}

pub fn auth_hint_check_with_fs(
    backends: &[String],
    env_lookup: impl Fn(&str) -> Option<String>,
    file_exists: impl Fn(&Path) -> bool,
) -> CheckResult {
    let mut missing = Vec::new();

    let mut backends: Vec<String> = backends
        .iter()
        .map(|backend| backend.trim().to_lowercase())
        .collect();
    backends.sort();
    backends.dedup();

    for backend in backends {
        let Some(envs) = auth_env_vars(&backend) else {
            missing.push(format!("{backend}: authenticate via the CLI"));
            continue;
        };

        if envs.iter().any(|key| env_lookup(key).is_some()) {
            continue;
        }

        // For Google backends (agy, gemini, antigravity), also check ADC file and Antigravity token
        if matches!(backend.as_str(), "agy" | "antigravity" | "gemini")
            && let Ok(home) = std::env::var("HOME")
        {
            let home_path = std::path::Path::new(&home);
            let adc_path = home_path.join(".config/gcloud/application_default_credentials.json");
            if file_exists(&adc_path) {
                continue;
            }
            if matches!(backend.as_str(), "agy" | "antigravity") {
                let agy_token = home_path.join(".gemini/antigravity-cli/antigravity-oauth-token");
                if file_exists(&agy_token) {
                    continue;
                }
            }
        }

        missing.push(format!("{backend}: set {}", envs.join(" or ")));
    }

    if missing.is_empty() {
        CheckResult::pass("auth", "Auth hints satisfied")
    } else {
        CheckResult::warn(
            "auth",
            "Authentication not detected for some backends",
            missing.join("\n"),
        )
    }
}

fn hat_collection_check(config: &RalphConfig) -> CheckResult {
    match config.validate() {
        Ok(_) => {
            if config.hats.is_empty() {
                CheckResult::pass("hats", "No custom hats configured (solo mode)")
            } else {
                CheckResult::pass(
                    "hats",
                    format!("Hat collection parsed ({} hat(s))", config.hats.len()),
                )
            }
        }
        Err(err) => match err {
            ConfigError::AmbiguousRouting { .. }
            | ConfigError::ReservedTrigger { .. }
            | ConfigError::MissingDescription { .. } => {
                CheckResult::fail("hats", "Hat collection invalid", err.to_string())
            }
            _ => CheckResult::pass("hats", "Hat collection parsed"),
        },
    }
}

fn auth_backend_names(config: &RalphConfig) -> Vec<String> {
    let mut names = HashSet::new();

    match config.cli.backend.trim() {
        "auto" => {
            for id in backend::default_priority() {
                names.insert((*id).to_string());
            }
        }
        backend => {
            names.insert(canonical_backend_name(
                backend,
                config.cli.command.as_deref(),
            ));
        }
    }

    for hat in config.hats.values() {
        let Some(backend) = &hat.backend else {
            continue;
        };

        let name = match backend {
            HatBackend::Named(name) => name.clone(),
            HatBackend::NamedWithArgs { backend_type, .. }
            | HatBackend::KiroAgent { backend_type, .. } => backend_type.clone(),
            HatBackend::Custom { command, .. } => canonical_backend_name("custom", Some(command)),
        };

        names.insert(name.to_lowercase());
    }

    names.into_iter().collect()
}

fn auth_env_vars(backend: &str) -> Option<&'static [&'static str]> {
    match backend {
        "claude" => Some(&["ANTHROPIC_API_KEY"]),
        "gemini" => Some(&["GEMINI_API_KEY"]),
        "agy" | "antigravity" => Some(&["GEMINI_API_KEY", "ANTIGRAVITY_API_KEY"]),
        "codex" => Some(&["OPENAI_API_KEY", "CODEX_API_KEY"]),
        "kiro" | "kiro-acp" => Some(&["KIRO_API_KEY"]),
        "opencode" => Some(&[
            "OPENCODE_API_KEY",
            "ORCAROUTER_API_KEY",
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
        ]),
        "pi" | "roo" => Some(&[
            "ORCAROUTER_API_KEY",
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "GEMINI_API_KEY",
        ]),
        _ => None,
    }
}

fn command_for_named_backend(
    backend: &str,
    command_override: Option<&str>,
) -> Result<String, String> {
    let backend = backend.trim().to_lowercase();
    if let Some(command) = command_override
        && !command.trim().is_empty()
    {
        return Ok(command.to_string());
    }

    CliBackend::from_name(&backend)
        .map(|backend| backend.command)
        .map_err(|_| format!("Unknown backend: {backend}"))
}

/// Basename of `command` with any Windows executable extension stripped.
///
/// Case is preserved so an unrecognized command (e.g. `my-cli.exe`) keeps its
/// original spelling in check labels; recognized commands are matched
/// case-insensitively against the catalog in [`canonical_backend_name`].
fn strip_executable_extension(command: &str) -> String {
    let basename = Path::new(command)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(command);

    let mut normalized = basename.to_string();
    let normalized_lower = normalized.to_lowercase();
    for ext in [".exe", ".cmd", ".bat", ".com"] {
        if normalized_lower.ends_with(ext) {
            let new_len = normalized.len().saturating_sub(ext.len());
            normalized.truncate(new_len);
            break;
        }
    }
    normalized
}

fn canonical_backend_name(backend: &str, command: Option<&str>) -> String {
    if backend != "custom" {
        return backend.to_lowercase();
    }

    let Some(command) = command else {
        return "custom".to_string();
    };

    let basename = strip_executable_extension(command);

    // Reverse-map the command basename to the first catalog backend that uses it
    // (catalog order puts `kiro` before `kiro-acp`, so `kiro-cli` → `kiro`).
    let lookup = basename.to_lowercase();
    if let Some(metadata) = backend::iter().find(|metadata| metadata.command == lookup.as_str()) {
        return metadata.id.to_string();
    }

    basename
}

fn backend_check_name(backend: &str, command: &str) -> String {
    if backend.eq_ignore_ascii_case(command) {
        format!("backend:{backend}")
    } else {
        format!("backend:{backend}@{command}")
    }
}

fn command_version_ok(command: &str) -> bool {
    Command::new(command)
        .arg("--version")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

fn command_exists(command: &str) -> bool {
    let path = Path::new(command);
    if path.components().count() > 1 {
        return path.is_file();
    }

    let Some(path_var) = env::var_os("PATH") else {
        return false;
    };
    let extensions = executable_extensions();

    for dir in env::split_paths(&path_var) {
        for ext in &extensions {
            let candidate = if ext.is_empty() {
                dir.join(command)
            } else {
                dir.join(format!("{}{}", command, ext.to_string_lossy()))
            };

            if candidate.is_file() {
                return true;
            }
        }
    }

    false
}

fn executable_extensions() -> Vec<OsString> {
    if cfg!(windows) {
        let exts = env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string());
        exts.split(';')
            .filter(|ext| !ext.trim().is_empty())
            .map(|ext| OsString::from(ext.trim().to_string()))
            .collect()
    } else {
        vec![OsString::new()]
    }
}

fn report_from_checks(checks: Vec<CheckResult>) -> PreflightReport {
    let warnings = checks
        .iter()
        .filter(|check| check.status == CheckStatus::Warn)
        .count();
    let failures = checks
        .iter()
        .filter(|check| check.status == CheckStatus::Fail)
        .count();

    PreflightReport {
        passed: failures == 0,
        warnings,
        failures,
        checks,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ralph_core::HatConfig;

    fn base_hat(name: &str, backend: Option<HatBackend>) -> HatConfig {
        HatConfig {
            name: name.to_string(),
            description: Some("Test hat".to_string()),
            triggers: vec!["work.start".to_string()],
            publishes: vec![],
            instructions: String::new(),
            extra_instructions: vec![],
            backend_args: None,
            effort: None,
            model: None,
            backend,
            default_publishes: None,
            max_activations: None,
            scratchpad: None,
            disallowed_tools: vec![],
            timeout: None,
            concurrency: 1,
            max_in_flight: None,
            token_budget: None,
            wall_budget_secs: None,
            scale: None,
            isolation: ralph_core::IsolationMode::default(),
            requires_seen: vec![],
            aggregate: None,
            run: None,
        }
    }

    #[test]
    fn backend_checks_include_cli_and_hat_backends() {
        let mut config = RalphConfig::default();
        config.cli.backend = "claude".to_string();
        config.hats.insert(
            "reviewer".to_string(),
            base_hat("Reviewer", Some(HatBackend::Named("gemini".to_string()))),
        );
        let checks = backend_checks(&config, |cmd| cmd == "claude", |_| false);
        let names: HashSet<_> = checks.iter().map(|check| check.name.as_str()).collect();

        assert!(names.contains("backend:claude"));
        assert!(names.contains("backend:gemini"));
    }

    #[test]
    fn backend_checks_map_custom_command_to_known_backend() {
        let mut config = RalphConfig::default();
        config.cli.backend = "custom".to_string();
        config.cli.command = Some("opencode".to_string());
        let checks = backend_checks(&config, |_| false, |cmd| cmd == "opencode");
        let names: Vec<_> = checks.iter().map(|check| check.name.as_str()).collect();

        assert!(names.contains(&"backend:opencode"));
    }

    #[test]
    fn backend_checks_fail_required_missing() {
        let mut config = RalphConfig::default();
        config.cli.backend = "claude".to_string();

        let checks = backend_checks(&config, |_| false, |_| false);
        let claude = checks
            .iter()
            .find(|check| check.name == "backend:claude")
            .expect("expected claude backend check");

        assert_eq!(claude.status, CheckStatus::Fail);
    }

    #[test]
    fn auth_hint_warns_when_env_missing() {
        let backends = vec!["codex".to_string(), "gemini".to_string()];
        let check = auth_hint_check_with_fs(
            &backends,
            |key| match key {
                "OPENAI_API_KEY" => Some("present".to_string()),
                _ => None,
            },
            |_| false,
        );

        assert_eq!(check.status, CheckStatus::Warn);
        assert!(check.message.as_deref().unwrap_or("").contains("gemini"));
    }

    #[test]
    fn auth_hint_passes_when_all_env_present() {
        let backends = vec!["codex".to_string(), "gemini".to_string()];
        let check = auth_hint_check_with_fs(
            &backends,
            |key| match key {
                "OPENAI_API_KEY" => Some("present".to_string()),
                "GEMINI_API_KEY" => Some("present".to_string()),
                _ => None,
            },
            |_| false,
        );

        assert_eq!(check.status, CheckStatus::Pass);
    }

    #[test]
    fn auth_hint_passes_when_agy_token_present() {
        let backends = vec!["agy".to_string()];
        let check = auth_hint_check_with_fs(
            &backends,
            |_| None,
            |path| path.to_string_lossy().contains("antigravity-oauth-token"),
        );

        assert_eq!(check.status, CheckStatus::Pass);
    }

    #[test]
    fn orcarouter_api_key_satisfies_opencode_pi_roo_auth_hints() {
        for backend in ["opencode", "pi", "roo"] {
            let backends = vec![backend.to_string()];
            let check = auth_hint_check(&backends, |key| match key {
                "ORCAROUTER_API_KEY" => Some("present".to_string()),
                _ => None,
            });
            assert_eq!(
                check.status,
                CheckStatus::Pass,
                "ORCAROUTER_API_KEY should satisfy {backend} auth hint"
            );
        }
    }

    #[test]
    fn orcarouter_api_key_listed_in_auth_env_vars_for_models_dev_backends() {
        for backend in ["opencode", "pi", "roo"] {
            let envs = auth_env_vars(backend).expect("known backend");
            assert!(
                envs.contains(&"ORCAROUTER_API_KEY"),
                "{backend} auth env vars should include ORCAROUTER_API_KEY: {envs:?}"
            );
        }
    }

    #[test]
    fn canonical_backend_name_strips_exe_extension() {
        assert_eq!(
            canonical_backend_name("custom", Some("claude.exe")),
            "claude"
        );
    }

    #[test]
    fn canonical_backend_name_strips_extension_for_unknown_command() {
        assert_eq!(
            canonical_backend_name("custom", Some("my-cli.exe")),
            "my-cli"
        );
    }

    #[test]
    fn canonical_name_maps_each_unique_catalog_command_to_first_id() {
        // The reverse command→id map is derived from the catalog, so every
        // distinct command basename canonicalizes to the first backend that uses
        // it (kiro-cli → kiro, since kiro precedes kiro-acp). Adding a backend to
        // the catalog must not require editing a parallel match here.
        use std::collections::HashSet;
        let mut seen_commands: HashSet<&str> = HashSet::new();
        for metadata in ralph_core::backend::iter() {
            if !seen_commands.insert(metadata.command) {
                continue; // kiro-acp shares kiro-cli with kiro
            }
            assert_eq!(
                canonical_backend_name("custom", Some(metadata.command)),
                metadata.id,
                "command {} should canonicalize to {}",
                metadata.command,
                metadata.id
            );
            // Case-insensitive and extension-tolerant.
            assert_eq!(
                canonical_backend_name("custom", Some(&metadata.command.to_uppercase())),
                metadata.id,
                "uppercase command {} should still canonicalize to {}",
                metadata.command,
                metadata.id
            );
        }
    }

    #[test]
    fn auto_backend_checks_cover_every_catalog_backend() {
        // `backend_checks` in auto mode must iterate the whole catalog, so a newly
        // catalogued backend is checked without a parallel edit here. The check name
        // is `backend:{id}` (or `backend:{id}@{command}` when id ≠ command, e.g. kiro).
        let mut config = RalphConfig::default();
        config.cli.backend = "auto".to_string();
        let checks = backend_checks(&config, |_| false, |_| false);
        for metadata in ralph_core::backend::iter() {
            let exact = format!("backend:{}", metadata.id);
            let with_command = format!("backend:{}@{}", metadata.id, metadata.command);
            assert!(
                checks
                    .iter()
                    .any(|check| check.name == exact || check.name == with_command),
                "auto backend checks missing {} (got {:?})",
                metadata.id,
                checks.iter().map(|c| c.name.as_str()).collect::<Vec<_>>()
            );
        }
    }

    // ─────────────────────────────────────────────────────────────────────────
    // OMP auth boundary (R14 / AC11): doctor must NOT enumerate OMP's provider
    // env vars as proof of auth, and missing env vars must stay a *warning*
    // (the "authenticate via the CLI" hint) — never a hard executable failure.
    // ─────────────────────────────────────────────────────────────────────────

    #[test]
    fn auth_env_vars_returns_none_for_omp() {
        // OMP authenticates through its own CLI; Ralph must not mirror pi/roo's
        // Some(vec![ANTHROPIC, OPENAI, GEMINI]) subset for omp.
        assert_eq!(auth_env_vars("omp"), None);
    }

    #[test]
    fn auth_hint_for_omp_is_a_warning_not_a_failure() {
        // With no provider env vars set, omp routes to the generic CLI hint and
        // produces a warning — not a failure (no false hard auth failure).
        let check = auth_hint_check(&["omp".to_string()], |_| None);

        assert_eq!(
            check.status,
            CheckStatus::Warn,
            "omp auth absence must be a warning, not a failure"
        );
        let message = check.message.as_deref().unwrap_or("");
        assert!(
            message.contains("omp: authenticate via the CLI"),
            "omp must get the CLI-native auth hint: {message}"
        );
    }

    #[test]
    fn backend_check_for_omp_passes_when_command_available() {
        // The executable check for a named omp backend passes when `omp --version`
        // succeeds (Demo: controlled-PATH `ralph doctor` executable pass). Inject
        // the version probe so this does not depend on OMP being installed.
        let mut config = RalphConfig::default();
        config.cli.backend = "omp".to_string();
        let checks = backend_checks(&config, |cmd| cmd == "omp", |_| false);

        let omp = checks
            .iter()
            .find(|check| check.name == "backend:omp")
            .expect("expected a backend:omp check");
        assert_eq!(
            omp.status,
            CheckStatus::Pass,
            "omp executable check must pass when `omp --version` succeeds"
        );
    }
}
