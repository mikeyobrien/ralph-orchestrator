//! Tier 1: Connectivity test scenarios.
//!
//! These scenarios verify basic connectivity to AI backends:
//! - Backend availability
//! - Authentication validation
//! - Basic prompt/response roundtrip
//!
//! These are the most fundamental tests and should pass before running
//! more complex scenarios.

use super::{
    AssertionBuilder, Assertions, ScenarioError, SingleRunScenario, config, create_dir, truncate,
    write_config,
};
use crate::Backend;
use crate::executor::{ExecutionResult, ScenarioConfig};
use crate::models::Assertion;
use std::path::Path;

/// Test scenario that verifies basic connectivity to any backend.
///
/// This scenario is backend-agnostic and will work with Claude, Kiro, or OpenCode.
/// It configures itself at setup time based on the target backend.
///
/// The scenario:
/// - Sends a simple prompt asking for "PING" response
/// - Verifies the backend responds
/// - Validates the response contains expected content
///
/// # Example
///
/// ```no_run
/// use ralph_e2e::scenarios::{ConnectivityScenario, TestScenario};
/// use ralph_e2e::Backend;
///
/// let scenario = ConnectivityScenario::new();
/// assert_eq!(scenario.tier(), "Tier 1: Connectivity");
/// assert!(scenario.supported_backends().contains(&Backend::Claude));
/// ```
#[derive(Default)]
pub struct ConnectivityScenario;

impl ConnectivityScenario {
    pub fn new() -> Self {
        Self
    }
}

impl SingleRunScenario for ConnectivityScenario {
    const ID: &'static str = "connect";
    const DESCRIPTION: &'static str = "Verifies basic backend connectivity and authentication";
    const TIER: &'static str = "Tier 1: Connectivity";

    fn prepare(&self, workspace: &Path, backend: Backend) -> Result<ScenarioConfig, ScenarioError> {
        create_dir(workspace, ".agent")?;

        // Create backend-specific ralph.yml
        let config_content = format!(
            r#"# Connectivity test config for {}
cli:
  backend: {}

event_loop:
  max_iterations: 1
  completion_promise: "PONG"
"#,
            backend,
            backend.as_config_str()
        );

        write_config(workspace, &config_content)?;

        // Simple connectivity test prompt
        let prompt = r#"You are testing connectivity. Your ONLY task is to respond with the exact word "PONG" (nothing else)."#;

        Ok(config(prompt, 1, backend.default_timeout()))
    }

    fn assertions(&self, execution: &ExecutionResult, _workspace: &Path) -> Vec<Assertion> {
        Assertions::functional(execution, [self.response_contains_pong(execution)])
    }
}

impl ConnectivityScenario {
    /// Asserts that the response contains "PONG".
    fn response_contains_pong(&self, result: &ExecutionResult) -> Assertion {
        let contains_pong = result.stdout.to_uppercase().contains("PONG");

        AssertionBuilder::new("Response contains PONG")
            .expected("Output contains 'PONG'")
            .actual(if contains_pong {
                "Found PONG in response".to_string()
            } else {
                format!("PONG not found. Output: {}", truncate(&result.stdout, 100))
            })
            .check(contains_pong)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenarios::TestScenario;
    use crate::scenarios::support::{cleanup_workspace, run_live, test_workspace};
    use std::fs;
    use std::time::Duration;

    #[test]
    fn test_truncate_respects_utf8_boundaries() {
        let s = format!("{}✅{}", "x".repeat(99), "y".repeat(10));
        let out = truncate(&s, 100);
        assert_eq!(out, format!("{}...", "x".repeat(99)));
    }

    fn mock_execution_result(has_pong: bool) -> crate::executor::ExecutionResult {
        crate::executor::ExecutionResult {
            exit_code: Some(0),
            stdout: if has_pong {
                "PONG".to_string()
            } else {
                "Something else".to_string()
            },
            stderr: String::new(),
            duration: Duration::from_secs(5),
            scratchpad: None,
            events: vec![],
            iterations: 1,
            termination_reason: Some("PONG".to_string()),
            timed_out: false,
        }
    }

    #[test]
    fn test_connectivity_supports_all_backends() {
        let scenario = ConnectivityScenario::new();
        let supported = scenario.supported_backends();
        assert!(supported.contains(&Backend::Claude));
        assert!(supported.contains(&Backend::Kiro));
        assert!(supported.contains(&Backend::OpenCode));
    }

    #[test]
    fn test_connectivity_setup_claude() {
        let workspace = test_workspace("connectivity", "setup-claude");
        fs::create_dir_all(&workspace).unwrap();

        let scenario = ConnectivityScenario::new();
        let config = scenario.setup(&workspace, Backend::Claude).unwrap();

        let config_path = workspace.join("ralph.yml");
        assert!(config_path.exists());

        let content = fs::read_to_string(&config_path).unwrap();
        assert!(content.contains("backend: claude"));

        assert_eq!(config.timeout, Backend::Claude.default_timeout());

        cleanup_workspace(&workspace);
    }

    #[test]
    fn test_connectivity_setup_kiro() {
        let workspace = test_workspace("connectivity", "setup-kiro");
        fs::create_dir_all(&workspace).unwrap();

        let scenario = ConnectivityScenario::new();
        let config = scenario.setup(&workspace, Backend::Kiro).unwrap();

        let config_path = workspace.join("ralph.yml");
        let content = fs::read_to_string(&config_path).unwrap();
        assert!(content.contains("backend: kiro"));

        assert_eq!(config.timeout, Backend::Kiro.default_timeout());

        cleanup_workspace(&workspace);
    }

    #[test]
    fn test_connectivity_setup_opencode() {
        let workspace = test_workspace("connectivity", "setup-opencode");
        fs::create_dir_all(&workspace).unwrap();

        let scenario = ConnectivityScenario::new();
        let config = scenario.setup(&workspace, Backend::OpenCode).unwrap();

        let config_path = workspace.join("ralph.yml");
        let content = fs::read_to_string(&config_path).unwrap();
        assert!(content.contains("backend: opencode"));

        assert_eq!(config.timeout, Backend::OpenCode.default_timeout());

        cleanup_workspace(&workspace);
    }

    #[test]
    fn test_connectivity_pong_assertion_passed() {
        let scenario = ConnectivityScenario::new();
        let result = mock_execution_result(true);
        let assertion = scenario.response_contains_pong(&result);
        assert!(assertion.passed, "Should pass when PONG is in output");
    }

    #[test]
    fn test_connectivity_pong_assertion_failed() {
        let scenario = ConnectivityScenario::new();
        let result = mock_execution_result(false);
        let assertion = scenario.response_contains_pong(&result);
        assert!(!assertion.passed, "Should fail when PONG is not in output");
    }

    #[tokio::test]
    #[ignore = "requires live backend"]
    async fn test_connectivity_full_run_claude() {
        run_live(
            ConnectivityScenario::new(),
            test_workspace("connectivity", "full-claude"),
            ("✅", "❌"),
        )
        .await;
    }
}
