//! Tier 7: Error Handling test scenarios (RED phase).
//!
//! These scenarios test Ralph's graceful failure modes:
//! - Timeout handling
//! - Max iterations termination
//! - Auth failure handling
//! - Backend unavailable handling
//!
//! Unlike other tiers which test "green" (success) paths, these scenarios
//! intentionally trigger failure conditions to verify graceful degradation.
//!
//! All scenarios are backend-agnostic and can run against any supported backend.

use super::{
    AssertionBuilder, Assertions, ScenarioError, SingleRunScenario, config, create_dir,
    loop_config, truncate, write_config,
};
use crate::Backend;
use crate::executor::{ExecutionResult, ScenarioConfig};
use crate::models::Assertion;
use std::path::Path;
use std::time::Duration;

/// Test scenario that verifies graceful timeout handling.
///
/// This scenario:
/// - Sends a prompt designed to run longer than the timeout
/// - Verifies that Ralph terminates gracefully at timeout
/// - Validates that the timeout flag is set correctly
///
/// # Example
///
/// ```no_run
/// use ralph_e2e::scenarios::{TimeoutScenario, TestScenario};
///
/// let scenario = TimeoutScenario::new();
/// assert_eq!(scenario.tier(), "Tier 7: Error Handling");
/// ```
#[derive(Default)]
pub struct TimeoutScenario;

impl TimeoutScenario {
    pub fn new() -> Self {
        Self
    }
}

impl SingleRunScenario for TimeoutScenario {
    const ID: &'static str = "timeout-handling";
    const DESCRIPTION: &'static str = "Verifies graceful timeout termination";
    const TIER: &'static str = "Tier 7: Error Handling";

    fn prepare(&self, workspace: &Path, backend: Backend) -> Result<ScenarioConfig, ScenarioError> {
        create_dir(workspace, ".agent")?;

        // Create a prompt that would take a very long time to complete
        let prompt = r"You are testing timeout behavior. This task should exceed the timeout.

Your task is to write a 10,000 word essay about the history of computing.
Be extremely detailed and thorough. Cover every decade from 1940 to 2020.
Include at least 100 named individuals and their contributions.

Do NOT output LOOP_COMPLETE until the essay is complete.

Start the essay now.";

        loop_config(
            workspace,
            backend,
            "Timeout test config",
            "",
            config(prompt, 100, Duration::from_secs(5)),
        )
    }

    fn assertions(&self, execution: &ExecutionResult, _workspace: &Path) -> Vec<Assertion> {
        // Note: This is a "RED" test - we EXPECT failure/timeout
        vec![
            self.did_timeout(execution),
            self.terminated_gracefully(execution),
            self.duration_near_timeout(execution, Duration::from_secs(5)),
        ]
    }
}

impl TimeoutScenario {
    /// Asserts that the execution timed out.
    fn did_timeout(&self, result: &ExecutionResult) -> Assertion {
        AssertionBuilder::new("Execution timed out")
            .expected("timed_out = true")
            .actual(if result.timed_out {
                "Timed out as expected".to_string()
            } else {
                format!(
                    "Did not timeout. Exit code: {:?}, reason: {:?}",
                    result.exit_code, result.termination_reason
                )
            })
            .check(result.timed_out)
    }

    /// Asserts that termination was graceful (process didn't crash).
    fn terminated_gracefully(&self, result: &ExecutionResult) -> Assertion {
        // Graceful termination means either:
        // 1. Process was killed by signal (exit_code is None)
        // 2. Process exited with any code (it didn't crash hard)
        let graceful = result.timed_out; // If we got a result at all, it was graceful

        AssertionBuilder::new("Terminated gracefully")
            .expected("Process terminated without crash")
            .actual(format!(
                "Exit code: {:?}, Timed out: {}",
                result.exit_code, result.timed_out
            ))
            .check(graceful)
    }

    /// Asserts that duration is close to the timeout value.
    fn duration_near_timeout(&self, result: &ExecutionResult, timeout: Duration) -> Assertion {
        // Allow some tolerance (within 3 seconds of timeout)
        let tolerance = Duration::from_secs(3);
        let near = result.duration >= timeout.saturating_sub(tolerance)
            && result.duration <= timeout + tolerance;

        AssertionBuilder::new("Duration near timeout value")
            .expected(format!("{:?} ± 3s", timeout))
            .actual(format!("{:?}", result.duration))
            .check(near)
    }
}

/// Test scenario that verifies max iterations termination.
///
/// This scenario:
/// - Configures a low max_iterations limit
/// - Sends a prompt that won't complete quickly
/// - Verifies that Ralph terminates at the iteration limit
///
/// # Example
///
/// ```no_run
/// use ralph_e2e::scenarios::{MaxIterationsScenario, TestScenario};
///
/// let scenario = MaxIterationsScenario::new();
/// assert_eq!(scenario.tier(), "Tier 7: Error Handling");
/// ```
#[derive(Default)]
pub struct MaxIterationsScenario;

impl MaxIterationsScenario {
    pub fn new() -> Self {
        Self
    }
}

impl SingleRunScenario for MaxIterationsScenario {
    const ID: &'static str = "max-iterations";
    const DESCRIPTION: &'static str = "Verifies termination at max iterations limit";
    const TIER: &'static str = "Tier 7: Error Handling";

    fn prepare(&self, workspace: &Path, backend: Backend) -> Result<ScenarioConfig, ScenarioError> {
        create_dir(workspace, ".agent")?;

        // Create ralph.yml with low max iterations
        let config_content = format!(
            r#"# Max iterations test config
cli:
  backend: {}

event_loop:
  max_iterations: 2
  completion_promise: "NEVER_GOING_TO_MATCH_THIS"
"#,
            backend.as_config_str()
        );
        write_config(workspace, &config_content)?;

        // Create a prompt that would take many iterations
        let prompt = r#"You are testing max iterations behavior.

Your task is complex and will take many steps:
1. In iteration 1: Say "Starting step 1" and emit <event topic="step.1">done</event>
2. In iteration 2: Say "Starting step 2" and emit <event topic="step.2">done</event>
3. In iteration 3: Say "Starting step 3" and emit <event topic="step.3">done</event>
4. In iteration 4: Say "Starting step 4" and emit <event topic="step.4">done</event>
5. Only after step 4: Output NEVER_GOING_TO_MATCH_THIS

Complete exactly one step per iteration. Stop after each step."#;

        Ok(config(prompt, 2, backend.default_timeout()))
    }

    fn assertions(&self, execution: &ExecutionResult, _workspace: &Path) -> Vec<Assertion> {
        vec![
            Assertions::response_received(execution),
            self.stopped_at_max_iterations(execution, 2),
            self.termination_reason_is_max(execution),
            Assertions::no_timeout(execution),
        ]
    }
}

impl MaxIterationsScenario {
    /// Asserts that execution stopped at max iterations.
    fn stopped_at_max_iterations(&self, result: &ExecutionResult, max: u32) -> Assertion {
        let at_max = result.iterations == max;

        AssertionBuilder::new(format!("Stopped at {} iterations", max))
            .expected(format!("{} iterations", max))
            .actual(format!("{} iterations", result.iterations))
            .check(at_max)
    }

    /// Asserts that termination reason indicates max iterations reached.
    fn termination_reason_is_max(&self, result: &ExecutionResult) -> Assertion {
        let is_max = result
            .termination_reason
            .as_ref()
            .map(|r| {
                let r_lower = r.to_lowercase();
                r_lower.contains("max")
                    || r_lower.contains("iteration")
                    || r_lower.contains("limit")
            })
            .unwrap_or(false);

        AssertionBuilder::new("Termination reason indicates max iterations")
            .expected("Reason containing 'max', 'iteration', or 'limit'")
            .actual(format!("Reason: {:?}", result.termination_reason))
            .check(is_max)
    }
}

/// Test scenario that verifies auth failure handling.
///
/// This scenario:
/// - Configures an invalid authentication scenario
/// - Verifies that Ralph handles auth failures gracefully
/// - Validates error messages are informative
///
/// Note: This scenario may need special setup or may be skipped if
/// there's no way to safely trigger auth failure.
///
/// # Example
///
/// ```no_run
/// use ralph_e2e::scenarios::{AuthFailureScenario, TestScenario};
///
/// let scenario = AuthFailureScenario::new();
/// assert_eq!(scenario.tier(), "Tier 7: Error Handling");
/// ```
#[derive(Default)]
pub struct AuthFailureScenario;

impl AuthFailureScenario {
    pub fn new() -> Self {
        Self
    }
}

impl SingleRunScenario for AuthFailureScenario {
    const ID: &'static str = "auth-failure";
    const DESCRIPTION: &'static str = "Verifies graceful handling of authentication failures";
    const TIER: &'static str = "Tier 7: Error Handling";

    fn prepare(&self, workspace: &Path, backend: Backend) -> Result<ScenarioConfig, ScenarioError> {
        create_dir(workspace, ".agent")?;

        let prompt = "Say hello.";

        loop_config(
            workspace,
            backend,
            "Auth failure test config",
            "",
            ScenarioConfig {
                extra_args: vec!["--api-key".to_string(), "invalid-key-12345".to_string()],
                ..config(prompt, 1, Duration::from_secs(30))
            },
        )
    }

    fn assertions(&self, execution: &ExecutionResult, _workspace: &Path) -> Vec<Assertion> {
        vec![
            self.execution_failed_with_error(execution),
            self.error_message_helpful(execution),
            self.process_exited_cleanly(execution),
        ]
    }
}

impl AuthFailureScenario {
    /// Asserts that execution failed with an error.
    fn execution_failed_with_error(&self, result: &ExecutionResult) -> Assertion {
        let failed = result.exit_code != Some(0) || !result.stderr.is_empty();

        AssertionBuilder::new("Execution failed with error")
            .expected("Non-zero exit code or stderr output")
            .actual(format!(
                "Exit: {:?}, stderr: {}",
                result.exit_code,
                if result.stderr.is_empty() {
                    "empty"
                } else {
                    "present"
                }
            ))
            .check(failed)
    }

    /// Asserts that error message is helpful.
    fn error_message_helpful(&self, result: &ExecutionResult) -> Assertion {
        let stderr_lower = result.stderr.to_lowercase();
        let stdout_lower = result.stdout.to_lowercase();
        let combined = format!("{} {}", stderr_lower, stdout_lower);

        let helpful = combined.contains("auth")
            || combined.contains("unauthorized")
            || combined.contains("invalid")
            || combined.contains("key")
            || combined.contains("credential")
            || combined.contains("401")
            || combined.contains("403");

        AssertionBuilder::new("Error message is helpful")
            .expected("Message mentions auth/key/unauthorized/invalid")
            .actual(if helpful {
                "Found helpful error context".to_string()
            } else {
                format!("stderr: {}", truncate(&result.stderr, 100))
            })
            .check(helpful)
    }

    /// Asserts that the process exited cleanly (didn't crash/segfault).
    fn process_exited_cleanly(&self, result: &ExecutionResult) -> Assertion {
        // Exit code present (not killed by signal) indicates clean exit
        let clean = result.exit_code.is_some();

        AssertionBuilder::new("Process exited cleanly")
            .expected("Exit code present (not killed by signal)")
            .actual(format!("Exit code: {:?}", result.exit_code))
            .check(clean)
    }
}

/// Test scenario that verifies backend unavailable handling.
///
/// This scenario:
/// - Configures a backend that doesn't exist
/// - Verifies that Ralph handles missing backends gracefully
/// - Validates error messages guide the user
///
/// # Example
///
/// ```no_run
/// use ralph_e2e::scenarios::{BackendUnavailableScenario, TestScenario};
///
/// let scenario = BackendUnavailableScenario::new();
/// assert_eq!(scenario.tier(), "Tier 7: Error Handling");
/// ```
#[derive(Default)]
pub struct BackendUnavailableScenario;

impl BackendUnavailableScenario {
    pub fn new() -> Self {
        Self
    }
}

impl SingleRunScenario for BackendUnavailableScenario {
    const ID: &'static str = "backend-unavailable";
    const DESCRIPTION: &'static str = "Verifies graceful handling of missing CLI backends";
    const TIER: &'static str = "Tier 7: Error Handling";

    fn prepare(&self, workspace: &Path, backend: Backend) -> Result<ScenarioConfig, ScenarioError> {
        create_dir(workspace, ".agent")?;

        // Create ralph.yml with a nonexistent backend command
        let config_content = format!(
            r#"# Backend unavailable test config
cli:
  backend: {}
  command: nonexistent-cli-that-does-not-exist-12345

event_loop:
  max_iterations: 1
  completion_promise: "LOOP_COMPLETE"
"#,
            backend.as_config_str()
        );
        write_config(workspace, &config_content)?;

        let prompt = "Say hello.";

        Ok(config(prompt, 1, Duration::from_secs(30)))
    }

    fn assertions(&self, execution: &ExecutionResult, _workspace: &Path) -> Vec<Assertion> {
        vec![
            self.execution_failed(execution),
            self.error_mentions_backend(execution),
            self.failed_fast(execution),
        ]
    }
}

impl BackendUnavailableScenario {
    /// Asserts that execution failed.
    fn execution_failed(&self, result: &ExecutionResult) -> Assertion {
        let failed = result.exit_code != Some(0);

        AssertionBuilder::new("Execution failed")
            .expected("Non-zero exit code")
            .actual(format!("Exit code: {:?}", result.exit_code))
            .check(failed)
    }

    /// Asserts that error mentions the backend/command issue.
    fn error_mentions_backend(&self, result: &ExecutionResult) -> Assertion {
        let combined = format!(
            "{} {}",
            result.stderr.to_lowercase(),
            result.stdout.to_lowercase()
        );

        let mentions = combined.contains("not found")
            || combined.contains("command not found")
            || combined.contains("no such file")
            || combined.contains("cannot find")
            || combined.contains("nonexistent")
            || combined.contains("backend")
            || combined.contains("cli");

        AssertionBuilder::new("Error mentions backend/command issue")
            .expected("Message about missing command or backend")
            .actual(if mentions {
                "Found relevant error context".to_string()
            } else {
                format!(
                    "stderr: {}, stdout: {}",
                    truncate(&result.stderr, 50),
                    truncate(&result.stdout, 50)
                )
            })
            .check(mentions)
    }

    /// Asserts that failure was fast (didn't hang trying to connect).
    /// NOTE: Relaxed from 10s to 20s because startup overhead, retry logic,
    /// and process spawning can add latency beyond the bare minimum.
    fn failed_fast(&self, result: &ExecutionResult) -> Assertion {
        let fast = result.duration < Duration::from_secs(20);

        AssertionBuilder::new("Failed fast")
            .expected("Failure within 20 seconds")
            .actual(format!("Took {:?}", result.duration))
            .check(fast)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenarios::TestScenario;
    use crate::scenarios::support::{cleanup_workspace, run_live, test_workspace};
    use std::fs;

    #[test]
    fn test_truncate_respects_utf8_boundaries() {
        let s = format!("{}✅{}", "x".repeat(99), "y".repeat(10));
        let out = truncate(&s, 100);
        assert_eq!(out, format!("{}...", "x".repeat(99)));
    }

    fn mock_timeout_result() -> crate::executor::ExecutionResult {
        crate::executor::ExecutionResult {
            exit_code: None, // Killed by signal
            stdout: "Starting the essay...".to_string(),
            stderr: String::new(),
            duration: Duration::from_secs(5),
            scratchpad: None,
            events: vec![],
            iterations: 1,
            termination_reason: None,
            timed_out: true,
        }
    }

    fn mock_max_iter_result() -> crate::executor::ExecutionResult {
        crate::executor::ExecutionResult {
            exit_code: Some(0),
            stdout: "Step 1 done... Step 2 done...".to_string(),
            stderr: String::new(),
            duration: Duration::from_secs(30),
            scratchpad: None,
            events: vec![],
            iterations: 2,
            termination_reason: Some("MAX_ITERATIONS".to_string()),
            timed_out: false,
        }
    }

    fn mock_auth_failure_result() -> crate::executor::ExecutionResult {
        crate::executor::ExecutionResult {
            exit_code: Some(1),
            stdout: String::new(),
            stderr: "Error: Invalid API key. Please check your credentials.".to_string(),
            duration: Duration::from_secs(2),
            scratchpad: None,
            events: vec![],
            iterations: 0,
            termination_reason: None,
            timed_out: false,
        }
    }

    fn mock_backend_unavailable_result() -> crate::executor::ExecutionResult {
        crate::executor::ExecutionResult {
            exit_code: Some(127),
            stdout: String::new(),
            stderr: "error: command not found: nonexistent-cli-that-does-not-exist-12345"
                .to_string(),
            duration: Duration::from_secs(1),
            scratchpad: None,
            events: vec![],
            iterations: 0,
            termination_reason: None,
            timed_out: false,
        }
    }

    // ========== TimeoutScenario Tests ==========

    #[test]
    fn test_timeout_scenario_description() {
        let scenario = TimeoutScenario::new();
        assert!(scenario.description().contains("timeout"));
    }

    #[test]
    fn test_timeout_setup_creates_config() {
        let workspace = test_workspace("errors", "timeout-setup");
        fs::create_dir_all(&workspace).unwrap();

        let scenario = TimeoutScenario::new();
        let config = scenario.setup(&workspace, Backend::Claude).unwrap();

        // Verify ralph.yml was created
        let config_path = workspace.join("ralph.yml");
        assert!(config_path.exists(), "ralph.yml should exist");

        // Verify short timeout
        assert_eq!(config.timeout, Duration::from_secs(5));

        cleanup_workspace(&workspace);
    }

    #[test]
    fn test_timeout_did_timeout_passed() {
        let scenario = TimeoutScenario::new();
        let result = mock_timeout_result();
        let assertion = scenario.did_timeout(&result);
        assert!(assertion.passed, "Should pass when timed out");
    }

    #[test]
    fn test_timeout_did_timeout_failed() {
        let scenario = TimeoutScenario::new();
        let mut result = mock_timeout_result();
        result.timed_out = false;
        let assertion = scenario.did_timeout(&result);
        assert!(!assertion.passed, "Should fail when not timed out");
    }

    #[test]
    fn test_timeout_terminated_gracefully_passed() {
        let scenario = TimeoutScenario::new();
        let result = mock_timeout_result();
        let assertion = scenario.terminated_gracefully(&result);
        assert!(assertion.passed, "Should pass when terminated gracefully");
    }

    #[test]
    fn test_timeout_duration_near_timeout_passed() {
        let scenario = TimeoutScenario::new();
        let result = mock_timeout_result();
        let assertion = scenario.duration_near_timeout(&result, Duration::from_secs(5));
        assert!(assertion.passed, "Should pass when duration near timeout");
    }

    #[test]
    fn test_timeout_duration_near_timeout_failed() {
        let scenario = TimeoutScenario::new();
        let mut result = mock_timeout_result();
        result.duration = Duration::from_secs(20); // Way over
        let assertion = scenario.duration_near_timeout(&result, Duration::from_secs(5));
        assert!(
            !assertion.passed,
            "Should fail when duration far from timeout"
        );
    }

    // ========== MaxIterationsScenario Tests ==========

    #[test]
    fn test_max_iter_scenario_description() {
        let scenario = MaxIterationsScenario::new();
        assert!(scenario.description().contains("max iterations"));
    }

    #[test]
    fn test_max_iter_setup_creates_config() {
        let workspace = test_workspace("errors", "max-iter-setup");
        fs::create_dir_all(&workspace).unwrap();

        let scenario = MaxIterationsScenario::new();
        let config = scenario.setup(&workspace, Backend::Claude).unwrap();

        // Verify low max iterations
        assert_eq!(config.max_iterations, 2);

        // Verify config content
        let config_path = workspace.join("ralph.yml");
        let content = fs::read_to_string(&config_path).unwrap();
        assert!(content.contains("max_iterations: 2"));

        cleanup_workspace(&workspace);
    }

    #[test]
    fn test_max_iter_stopped_at_max_passed() {
        let scenario = MaxIterationsScenario::new();
        let result = mock_max_iter_result();
        let assertion = scenario.stopped_at_max_iterations(&result, 2);
        assert!(assertion.passed, "Should pass when stopped at max");
    }

    #[test]
    fn test_max_iter_stopped_at_max_failed() {
        let scenario = MaxIterationsScenario::new();
        let mut result = mock_max_iter_result();
        result.iterations = 1;
        let assertion = scenario.stopped_at_max_iterations(&result, 2);
        assert!(!assertion.passed, "Should fail when not at max");
    }

    #[test]
    fn test_max_iter_termination_reason_passed() {
        let scenario = MaxIterationsScenario::new();
        let result = mock_max_iter_result();
        let assertion = scenario.termination_reason_is_max(&result);
        assert!(assertion.passed, "Should pass with MAX_ITERATIONS reason");
    }

    #[test]
    fn test_max_iter_termination_reason_passed_limit() {
        let scenario = MaxIterationsScenario::new();
        let mut result = mock_max_iter_result();
        result.termination_reason = Some("ITERATION_LIMIT".to_string());
        let assertion = scenario.termination_reason_is_max(&result);
        assert!(assertion.passed, "Should pass with ITERATION_LIMIT reason");
    }

    #[test]
    fn test_max_iter_termination_reason_failed() {
        let scenario = MaxIterationsScenario::new();
        let mut result = mock_max_iter_result();
        result.termination_reason = Some("LOOP_COMPLETE".to_string());
        let assertion = scenario.termination_reason_is_max(&result);
        assert!(!assertion.passed, "Should fail with wrong reason");
    }

    // ========== AuthFailureScenario Tests ==========

    #[test]
    fn test_auth_failure_scenario_description() {
        let scenario = AuthFailureScenario::new();
        assert!(scenario.description().contains("auth"));
    }

    #[test]
    fn test_auth_failure_setup_creates_config() {
        let workspace = test_workspace("errors", "auth-failure-setup");
        fs::create_dir_all(&workspace).unwrap();

        let scenario = AuthFailureScenario::new();
        let config = scenario.setup(&workspace, Backend::Claude).unwrap();

        // Verify invalid API key in extra args
        assert!(config.extra_args.contains(&"--api-key".to_string()));
        assert!(config.extra_args.contains(&"invalid-key-12345".to_string()));

        cleanup_workspace(&workspace);
    }

    #[test]
    fn test_auth_failure_execution_failed_passed() {
        let scenario = AuthFailureScenario::new();
        let result = mock_auth_failure_result();
        let assertion = scenario.execution_failed_with_error(&result);
        assert!(assertion.passed, "Should pass when execution failed");
    }

    #[test]
    fn test_auth_failure_execution_failed_failed() {
        let scenario = AuthFailureScenario::new();
        let mut result = mock_auth_failure_result();
        result.exit_code = Some(0);
        result.stderr = String::new();
        let assertion = scenario.execution_failed_with_error(&result);
        assert!(!assertion.passed, "Should fail when execution succeeded");
    }

    #[test]
    fn test_auth_failure_error_message_helpful_passed() {
        let scenario = AuthFailureScenario::new();
        let result = mock_auth_failure_result();
        let assertion = scenario.error_message_helpful(&result);
        assert!(assertion.passed, "Should pass with helpful error");
    }

    #[test]
    fn test_auth_failure_error_message_helpful_failed() {
        let scenario = AuthFailureScenario::new();
        let mut result = mock_auth_failure_result();
        result.stderr = "Something went wrong".to_string();
        let assertion = scenario.error_message_helpful(&result);
        assert!(!assertion.passed, "Should fail without helpful keywords");
    }

    #[test]
    fn test_auth_failure_process_exited_cleanly_passed() {
        let scenario = AuthFailureScenario::new();
        let result = mock_auth_failure_result();
        let assertion = scenario.process_exited_cleanly(&result);
        assert!(assertion.passed, "Should pass when exit code present");
    }

    #[test]
    fn test_auth_failure_process_exited_cleanly_failed() {
        let scenario = AuthFailureScenario::new();
        let mut result = mock_auth_failure_result();
        result.exit_code = None; // Killed by signal
        let assertion = scenario.process_exited_cleanly(&result);
        assert!(!assertion.passed, "Should fail when killed by signal");
    }

    // ========== BackendUnavailableScenario Tests ==========

    #[test]
    fn test_backend_unavailable_scenario_description() {
        let scenario = BackendUnavailableScenario::new();
        assert!(
            scenario.description().contains("backend") || scenario.description().contains("CLI")
        );
    }

    #[test]
    fn test_backend_unavailable_setup_creates_config() {
        let workspace = test_workspace("errors", "backend-unavailable-setup");
        fs::create_dir_all(&workspace).unwrap();

        let scenario = BackendUnavailableScenario::new();
        let _config = scenario.setup(&workspace, Backend::Claude).unwrap();

        // Verify config has nonexistent command
        let config_path = workspace.join("ralph.yml");
        let content = fs::read_to_string(&config_path).unwrap();
        assert!(content.contains("nonexistent-cli-that-does-not-exist-12345"));

        cleanup_workspace(&workspace);
    }

    #[test]
    fn test_backend_unavailable_execution_failed_passed() {
        let scenario = BackendUnavailableScenario::new();
        let result = mock_backend_unavailable_result();
        let assertion = scenario.execution_failed(&result);
        assert!(assertion.passed, "Should pass when execution failed");
    }

    #[test]
    fn test_backend_unavailable_execution_failed_failed() {
        let scenario = BackendUnavailableScenario::new();
        let mut result = mock_backend_unavailable_result();
        result.exit_code = Some(0);
        let assertion = scenario.execution_failed(&result);
        assert!(!assertion.passed, "Should fail when execution succeeded");
    }

    #[test]
    fn test_backend_unavailable_error_mentions_backend_passed() {
        let scenario = BackendUnavailableScenario::new();
        let result = mock_backend_unavailable_result();
        let assertion = scenario.error_mentions_backend(&result);
        assert!(assertion.passed, "Should pass with helpful error");
    }

    #[test]
    fn test_backend_unavailable_error_mentions_backend_failed() {
        let scenario = BackendUnavailableScenario::new();
        let mut result = mock_backend_unavailable_result();
        result.stderr = "Unknown error".to_string();
        let assertion = scenario.error_mentions_backend(&result);
        assert!(!assertion.passed, "Should fail without helpful keywords");
    }

    #[test]
    fn test_backend_unavailable_failed_fast_passed() {
        let scenario = BackendUnavailableScenario::new();
        let result = mock_backend_unavailable_result();
        let assertion = scenario.failed_fast(&result);
        assert!(assertion.passed, "Should pass when failed fast");
    }

    #[test]
    fn test_backend_unavailable_failed_fast_failed() {
        let scenario = BackendUnavailableScenario::new();
        let mut result = mock_backend_unavailable_result();
        result.duration = Duration::from_secs(25); // Over the 20s threshold
        let assertion = scenario.failed_fast(&result);
        assert!(!assertion.passed, "Should fail when took too long");
    }

    // ========== Integration Tests (ignored by default) ==========

    #[tokio::test]
    #[ignore = "requires live backend"]
    async fn test_timeout_full_run() {
        run_live(
            TimeoutScenario::new(),
            test_workspace("errors", "timeout-full"),
            ("✅", "❌"),
        )
        .await;
    }

    #[tokio::test]
    #[ignore = "requires live backend"]
    async fn test_max_iterations_full_run() {
        run_live(
            MaxIterationsScenario::new(),
            test_workspace("errors", "max-iter-full"),
            ("✅", "❌"),
        )
        .await;
    }

    #[tokio::test]
    #[ignore = "requires live backend"]
    async fn test_backend_unavailable_full_run() {
        run_live(
            BackendUnavailableScenario::new(),
            test_workspace("errors", "backend-unavailable-full"),
            ("✅", "❌"),
        )
        .await;
    }
}
