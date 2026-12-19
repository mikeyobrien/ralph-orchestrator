//! Test scenarios for E2E testing.
//!
//! This module defines the `TestScenario` trait and provides implementations
//! for various test scenarios across different backends.
//!
//! # Architecture
//!
//! Each scenario follows a setup → run → cleanup lifecycle:
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────┐
//! │                      TestScenario                               │
//! ├─────────────────────────────────────────────────────────────────┤
//! │  1. setup()   → Creates ralph.yml, prompt files in workspace    │
//! │  2. run()     → Executes via RalphExecutor, checks assertions   │
//! │  3. cleanup() → Optional post-test cleanup                      │
//! └─────────────────────────────────────────────────────────────────┘
//! ```
//!
//! # Example
//!
//! ```no_run
//! use ralph_e2e::scenarios::{TestScenario, ConnectivityScenario};
//! use ralph_e2e::executor::RalphExecutor;
//! use ralph_e2e::Backend;
//! use std::path::Path;
//!
//! #[tokio::main]
//! async fn main() {
//!     let scenario = ConnectivityScenario::new();
//!     let workspace = Path::new(".e2e-tests/connect");
//!
//!     // Setup creates config files for the target backend
//!     let config = scenario.setup(workspace, Backend::Claude).unwrap();
//!
//!     // Run executes and validates
//!     let executor = RalphExecutor::new(workspace.to_path_buf());
//!     let result = scenario.run(&executor, &config).await.unwrap();
//!
//!     println!("Test passed: {}", result.passed);
//! }
//! ```

mod capabilities;
mod connectivity;
mod errors;
mod events;
mod hats;
mod incremental;
mod memory;
mod orchestration;
mod tasks;

pub use capabilities::{StreamingScenario, ToolUseScenario};
pub use connectivity::ConnectivityScenario;
pub use errors::{
    AuthFailureScenario, BackendUnavailableScenario, MaxIterationsScenario, TimeoutScenario,
};
pub use events::{BackpressureScenario, EventsScenario};
pub use hats::{
    HatBackendOverrideScenario, HatEventRoutingScenario, HatInstructionsScenario,
    HatMultiWorkflowScenario, HatSingleScenario,
};
pub use incremental::{ChainedLoopScenario, IncrementalFeatureScenario};
pub use memory::{
    MemoryAddScenario, MemoryCorruptedFileScenario, MemoryInjectionScenario,
    MemoryLargeContentScenario, MemoryMissingFileScenario, MemoryPersistenceScenario,
    MemoryRapidWriteScenario, MemorySearchScenario,
};
pub use orchestration::{CompletionScenario, MultiIterScenario, SingleIterScenario};
pub use tasks::{TaskAddScenario, TaskCloseScenario, TaskCompletionScenario, TaskReadyScenario};

use crate::Backend;
use crate::executor::{ExecutionResult, RalphExecutor, ScenarioConfig};
use crate::models::{Assertion, TestResult};
use async_trait::async_trait;
use std::path::Path;
use std::time::Duration;
use thiserror::Error;

/// Errors that can occur during scenario execution.
#[derive(Debug, Error)]
pub enum ScenarioError {
    /// Failed to set up the scenario workspace.
    #[error("setup failed: {0}")]
    SetupError(String),

    /// Failed to execute the scenario.
    #[error("execution failed: {0}")]
    ExecutionError(String),

    /// IO error during setup or cleanup.
    #[error("io error: {0}")]
    IoError(#[from] std::io::Error),
}

/// A test scenario that can be executed against a backend.
///
/// Each scenario is a self-contained test case that knows how to:
/// - Set up the necessary configuration files
/// - Execute against a backend via RalphExecutor
/// - Validate the results with assertions
// async_trait adds #[must_use] to methods returning already-must-use futures.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait TestScenario: Send + Sync {
    /// Unique identifier for the scenario (e.g., "connect").
    ///
    /// Note: This is the base ID without backend suffix. When running for
    /// specific backends, the runner will append the backend name (e.g., "connect-claude").
    fn id(&self) -> &str;

    /// Human-readable description of what the scenario tests.
    fn description(&self) -> &str;

    /// The tier this scenario belongs to (e.g., "Tier 1: Connectivity").
    fn tier(&self) -> &str;

    /// Returns the list of backends this scenario supports.
    ///
    /// Default implementation returns all backends. Override this to restrict
    /// the scenario to specific backends.
    fn supported_backends(&self) -> Vec<Backend> {
        vec![Backend::Claude, Backend::Kiro, Backend::OpenCode]
    }

    /// Sets up the scenario by creating necessary files in the workspace.
    ///
    /// The `backend` parameter specifies which backend to configure for.
    /// Returns the configuration to use when running the scenario.
    fn setup(&self, workspace: &Path, backend: Backend) -> Result<ScenarioConfig, ScenarioError>;

    /// Runs the scenario and returns the test result.
    ///
    /// This method executes the scenario using the provided executor and
    /// validates the results against expected assertions.
    async fn run(
        &self,
        executor: &RalphExecutor,
        config: &ScenarioConfig,
    ) -> Result<TestResult, ScenarioError>;

    /// Cleans up after the scenario (optional).
    ///
    /// The workspace is typically cleaned automatically, but scenarios can
    /// implement custom cleanup logic if needed.
    fn cleanup(&self, _workspace: &Path) -> Result<(), ScenarioError> {
        Ok(())
    }
}

/// Most built-in scenarios run Ralph once. Keep the actual invocation,
/// elapsed time and result accounting identical for all of them.
trait SingleRunScenario: Send + Sync {
    const ID: &'static str;
    const DESCRIPTION: &'static str;
    const TIER: &'static str;

    fn prepare(&self, workspace: &Path, backend: Backend) -> Result<ScenarioConfig, ScenarioError>;
    fn assertions(&self, execution: &ExecutionResult, workspace: &Path) -> Vec<Assertion>;
}

#[async_trait]
impl<S: SingleRunScenario> TestScenario for S {
    fn id(&self) -> &str {
        S::ID
    }
    fn description(&self) -> &str {
        S::DESCRIPTION
    }
    fn tier(&self) -> &str {
        S::TIER
    }

    fn setup(&self, workspace: &Path, backend: Backend) -> Result<ScenarioConfig, ScenarioError> {
        self.prepare(workspace, backend)
    }

    async fn run(
        &self,
        executor: &RalphExecutor,
        config: &ScenarioConfig,
    ) -> Result<TestResult, ScenarioError> {
        let start = std::time::Instant::now();
        let execution = executor
            .run(config)
            .await
            .map_err(|e| ScenarioError::ExecutionError(format!("ralph execution failed: {}", e)))?;
        let duration = start.elapsed();
        let assertions = self.assertions(&execution, executor.workspace());
        Ok(scenario_result(self, duration, assertions))
    }
}

fn scenario_result(
    scenario: &dyn TestScenario,
    duration: Duration,
    assertions: Vec<Assertion>,
) -> TestResult {
    TestResult {
        scenario_id: scenario.id().to_owned(),
        scenario_description: scenario.description().to_owned(),
        backend: String::new(), // The runner sets the selected backend.
        tier: scenario.tier().to_owned(),
        passed: assertions.iter().all(|a| a.passed),
        assertions,
        duration,
    }
}

fn create_dir(workspace: &Path, relative: &str) -> Result<std::path::PathBuf, ScenarioError> {
    let path = workspace.join(relative);
    std::fs::create_dir_all(&path).map_err(|e| {
        ScenarioError::SetupError(format!("failed to create {relative} directory: {e}"))
    })?;
    Ok(path)
}

fn write_config(workspace: &Path, content: &str) -> Result<(), ScenarioError> {
    std::fs::write(workspace.join("ralph.yml"), content)
        .map_err(|e| ScenarioError::SetupError(format!("failed to write ralph.yml: {}", e)))
}

fn config(prompt: impl Into<String>, max_iterations: u32, timeout: Duration) -> ScenarioConfig {
    ScenarioConfig {
        max_iterations,
        timeout,
        ..ScenarioConfig::minimal(prompt)
    }
}

const MANUAL_MEMORIES: &str = "
memories:
  enabled: true
  inject: manual
";
const AUTO_MEMORIES: &str = "
memories:
  enabled: true
  inject: auto
";

/// Keep the on-disk iteration limit in sync with the executor's CLI flag.
fn loop_config(
    workspace: &Path,
    backend: Backend,
    title: impl std::fmt::Display,
    sections: impl std::fmt::Display,
    config: ScenarioConfig,
) -> Result<ScenarioConfig, ScenarioError> {
    let content = format!(
        r#"# {title}
cli:
  backend: {}

event_loop:
  max_iterations: {}
  completion_promise: "LOOP_COMPLETE"
{sections}"#,
        backend.as_config_str(),
        config.max_iterations
    );
    write_config(workspace, &content)?;
    Ok(config)
}

/// The file's existence and its non-empty contents are distinct assertions.
fn read_artifact(workspace: &Path, path: &str) -> (bool, String) {
    let path = workspace.join(path);
    if path.exists() {
        (true, std::fs::read_to_string(path).unwrap_or_default())
    } else {
        (false, String::new())
    }
}

/// Builder for creating assertions with a fluent API.
#[derive(Debug, Clone)]
pub struct AssertionBuilder {
    name: String,
    expected: String,
    actual: String,
    passed: bool,
}

impl AssertionBuilder {
    /// Creates a new assertion with the given name.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            expected: String::new(),
            actual: String::new(),
            passed: false,
        }
    }

    /// Sets the expected value.
    pub fn expected(mut self, expected: impl Into<String>) -> Self {
        self.expected = expected.into();
        self
    }

    /// Sets the actual value.
    pub fn actual(mut self, actual: impl Into<String>) -> Self {
        self.actual = actual.into();
        self
    }

    /// Marks the assertion as passed.
    pub fn passed(mut self) -> Self {
        self.passed = true;
        self
    }

    /// Marks the assertion as failed.
    pub fn failed(mut self) -> Self {
        self.passed = false;
        self
    }

    /// Select the explanation and verdict from the same condition.
    fn outcome(self, passed: bool, success: &str, failure: &str) -> Assertion {
        self.actual(if passed { success } else { failure })
            .check(passed)
    }

    /// Builds the assertion with the outcome of a condition.
    fn check(mut self, passed: bool) -> Assertion {
        self.passed = passed;
        self.build()
    }

    /// Builds the assertion.
    pub fn build(self) -> Assertion {
        Assertion {
            name: self.name,
            passed: self.passed,
            expected: self.expected,
            actual: self.actual,
        }
    }
}

/// Assertion helpers for common validation patterns.
pub struct Assertions;

impl Assertions {
    /// Base checks for functional scenarios where hitting the iteration limit
    /// is a valid exit. Error scenarios define their own expected exit behavior.
    fn functional(
        result: &ExecutionResult,
        checks: impl IntoIterator<Item = Assertion>,
    ) -> Vec<Assertion> {
        let mut assertions = vec![
            Self::response_received(result),
            Self::exit_code_success_or_limit(result),
            Self::no_timeout(result),
        ];
        assertions.extend(checks);
        assertions
    }

    /// Asserts that the execution received a response (non-empty stdout).
    pub fn response_received(result: &ExecutionResult) -> Assertion {
        let has_response = !result.stdout.trim().is_empty();
        AssertionBuilder::new("Response received")
            .expected("Non-empty response from agent")
            .actual(if has_response {
                format!("Received {} bytes", result.stdout.len())
            } else {
                "Empty response".to_string()
            })
            .check(has_response)
    }

    /// Asserts that the exit code matches the expected value.
    pub fn exit_code(result: &ExecutionResult, expected: i32) -> Assertion {
        let actual_code = result.exit_code;
        let passed = actual_code == Some(expected);
        AssertionBuilder::new("Exit code")
            .expected(format!("Exit code {}", expected))
            .actual(match actual_code {
                Some(code) => format!("Exit code {}", code),
                None => "Process killed by signal".to_string(),
            })
            .check(passed)
    }

    /// Asserts that no errors occurred (empty stderr or known-safe warnings).
    pub fn no_errors(result: &ExecutionResult) -> Assertion {
        let stderr = result.stderr.trim();
        // Consider stderr empty or containing only warnings as "no errors"
        let has_error = !stderr.is_empty()
            && !stderr.contains("warning:")
            && !stderr.contains("Compiling")
            && !stderr.contains("Finished");

        AssertionBuilder::new("No errors")
            .expected("Empty stderr (or only warnings)")
            .actual(if stderr.is_empty() {
                "No stderr output".to_string()
            } else if has_error {
                format!("stderr: {}", truncate(stderr, 100))
            } else {
                "Only warnings/build output (OK)".to_string()
            })
            .check(!has_error)
    }

    /// Asserts that stdout contains the expected substring.
    pub fn output_contains(result: &ExecutionResult, expected: &str) -> Assertion {
        let contains = result.stdout.contains(expected);
        AssertionBuilder::new(format!("Output contains '{}'", truncate(expected, 30)))
            .expected(format!("Contains: {}", expected))
            .actual(if contains {
                "Found in output".to_string()
            } else {
                format!("Not found. Output: {}", truncate(&result.stdout, 100))
            })
            .check(contains)
    }

    /// Asserts that a specific event was emitted.
    pub fn event_emitted(result: &ExecutionResult, topic: &str) -> Assertion {
        let found = result.events.iter().any(|e| e.topic == topic);
        AssertionBuilder::new(format!("Event '{}' emitted", topic))
            .expected(format!("Event with topic '{}'", topic))
            .actual(if found {
                "Event found".to_string()
            } else {
                format!(
                    "Not found. Events: {:?}",
                    result.events.iter().map(|e| &e.topic).collect::<Vec<_>>()
                )
            })
            .check(found)
    }

    /// Asserts that the execution completed within the expected iteration count.
    pub fn iterations_within(result: &ExecutionResult, max: u32) -> Assertion {
        let within = result.iterations <= max;
        AssertionBuilder::new(format!("Iterations ≤ {}", max))
            .expected(format!("At most {} iterations", max))
            .actual(format!("{} iterations", result.iterations))
            .check(within)
    }

    /// Asserts that the execution did not time out.
    pub fn no_timeout(result: &ExecutionResult) -> Assertion {
        AssertionBuilder::new("No timeout")
            .expected("Execution completes without timeout")
            .actual(if result.timed_out {
                format!("Timed out after {:?}", result.duration)
            } else {
                format!("Completed in {:?}", result.duration)
            })
            .check(!result.timed_out)
    }

    /// Asserts that the execution completed within the given duration.
    pub fn duration_within(result: &ExecutionResult, max: Duration) -> Assertion {
        let within = result.duration <= max;
        AssertionBuilder::new(format!("Duration ≤ {:?}", max))
            .expected(format!("At most {:?}", max))
            .actual(format!("{:?}", result.duration))
            .check(within)
    }

    /// Asserts that exit code is 0 (completion) or 2 (limit reached).
    ///
    /// Ralph's exit codes:
    /// - **0**: Completion promise detected (success)
    /// - **1**: Consecutive failures, loop thrashing, validation failure (failure)
    /// - **2**: Max iterations, max runtime, or max cost exceeded (limit)
    /// - **130**: User interrupt (SIGINT)
    ///
    /// Use this when the test verifies functional behavior regardless of whether
    /// Ralph completed via the completion promise or hit iteration limits.
    pub fn exit_code_success_or_limit(result: &ExecutionResult) -> Assertion {
        let actual_code = result.exit_code;
        let passed = matches!(actual_code, Some(0 | 2));
        AssertionBuilder::new("Exit code (success or limit)")
            .expected("Exit code 0 or 2")
            .actual(match actual_code {
                Some(code) => format!("Exit code {}", code),
                None => "Process killed by signal".to_string(),
            })
            .check(passed)
    }
}

/// Truncates a string to the given length, adding "..." if truncated.
fn truncate(s: &str, max_len: usize) -> String {
    if s.len() <= max_len {
        s.to_string()
    } else {
        let boundary = ralph_core::floor_char_boundary(s, max_len);
        format!("{}...", &s[..boundary])
    }
}

#[cfg(test)]
mod support {
    use super::{Backend, RalphExecutor, TestScenario};
    use crate::executor::{EventRecord, ExecutionResult};
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    pub(super) fn event(topic: &str, payload: &str) -> EventRecord {
        EventRecord {
            topic: topic.into(),
            payload: payload.into(),
        }
    }

    pub(super) fn completed(stdout: &str, duration_secs: u64) -> ExecutionResult {
        ExecutionResult {
            exit_code: Some(0),
            stdout: stdout.into(),
            stderr: String::new(),
            duration: Duration::from_secs(duration_secs),
            scratchpad: None,
            events: vec![],
            iterations: 1,
            termination_reason: Some("LOOP_COMPLETE".to_string()),
            timed_out: false,
        }
    }

    pub(super) fn test_workspace(suite: &str, name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("ralph-e2e-{suite}-{name}-{}", std::process::id()))
    }

    pub(super) fn cleanup_workspace(path: &Path) {
        if path.exists() {
            std::fs::remove_dir_all(path).ok();
        }
    }

    pub(super) async fn run_live(
        scenario: impl TestScenario,
        workspace: PathBuf,
        (pass, fail): (&str, &str),
    ) {
        std::fs::create_dir_all(&workspace).unwrap();
        let config = scenario.setup(&workspace, Backend::Claude).unwrap();
        let executor = RalphExecutor::new(workspace.clone());
        let result = scenario.run(&executor, &config).await;
        cleanup_workspace(&workspace);

        let result = result.expect("run should succeed");
        println!("Assertions:");
        for a in result.assertions {
            println!(
                "  {} - {}: {} (expected: {})",
                if a.passed { pass } else { fail },
                a.name,
                a.actual,
                a.expected
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenarios::support::{completed, event};

    fn check_metadata<S: TestScenario + Default>(scenario: S, id: &str, tier: &str) {
        for instance in [scenario, S::default()] {
            assert_eq!(instance.id(), id);
            assert_eq!(instance.tier(), tier, "{id}");
            assert!(
                instance.supported_backends().contains(&Backend::Claude),
                "{id}"
            );
        }
    }

    #[test]
    fn connectivity_scenario_metadata() {
        let tier = "Tier 1: Connectivity";
        check_metadata(ConnectivityScenario::new(), "connect", tier);
    }

    #[test]
    fn orchestration_scenario_metadata() {
        let tier = "Tier 2: Orchestration Loop";
        check_metadata(SingleIterScenario::new(), "single-iter", tier);
        check_metadata(MultiIterScenario::new(), "multi-iter", tier);
        check_metadata(CompletionScenario::new(), "completion", tier);
    }

    #[test]
    fn events_scenario_metadata() {
        let tier = "Tier 3: Events";
        check_metadata(EventsScenario::new(), "events", tier);
        check_metadata(BackpressureScenario::new(), "backpressure", tier);
    }

    #[test]
    fn capabilities_scenario_metadata() {
        let tier = "Tier 4: Capabilities";
        check_metadata(ToolUseScenario::new(), "tool-use", tier);
        check_metadata(StreamingScenario::new(), "streaming", tier);
    }

    #[test]
    fn hats_scenario_metadata() {
        let tier = "Tier 5: Hat Collections";
        check_metadata(HatSingleScenario::new(), "hat-single", tier);
        check_metadata(HatMultiWorkflowScenario::new(), "hat-multi-workflow", tier);
        check_metadata(HatInstructionsScenario::new(), "hat-instructions", tier);
        check_metadata(HatEventRoutingScenario::new(), "hat-event-routing", tier);
        check_metadata(
            HatBackendOverrideScenario::new(),
            "hat-backend-override",
            tier,
        );
    }

    #[test]
    fn memory_scenario_metadata() {
        let tier = "Tier 6: Memory System";
        check_metadata(MemoryAddScenario::new(), "memory-add", tier);
        check_metadata(MemorySearchScenario::new(), "memory-search", tier);
        check_metadata(MemoryInjectionScenario::new(), "memory-injection", tier);
        check_metadata(MemoryPersistenceScenario::new(), "memory-persistence", tier);
    }

    #[test]
    fn incremental_scenario_metadata() {
        let tier = "Tier 7: Incremental Development";
        check_metadata(
            IncrementalFeatureScenario::new(),
            "incremental-feature",
            tier,
        );
        check_metadata(ChainedLoopScenario::new(), "chained-loops", tier);
    }

    #[test]
    fn errors_scenario_metadata() {
        let tier = "Tier 7: Error Handling";
        check_metadata(TimeoutScenario::new(), "timeout-handling", tier);
        check_metadata(MaxIterationsScenario::new(), "max-iterations", tier);
        check_metadata(AuthFailureScenario::new(), "auth-failure", tier);
        check_metadata(
            BackendUnavailableScenario::new(),
            "backend-unavailable",
            tier,
        );
    }

    #[test]
    fn test_truncate_respects_utf8_boundaries() {
        assert_eq!(truncate("short", 10), "short");
        assert_eq!(truncate("this is a long string", 10), "this is a ...");
        let s = format!("{}✅{}", "x".repeat(99), "y".repeat(10));
        let out = truncate(&s, 100);
        assert_eq!(out, format!("{}...", "x".repeat(99)));
    }

    fn mock_execution_result() -> ExecutionResult {
        ExecutionResult {
            events: vec![event(
                "build.done",
                "tests: pass, lint: pass, typecheck: pass, audit: pass, coverage: pass",
            )],
            ..completed("Hello, I'm Claude!", 5)
        }
    }

    #[test]
    fn test_assertion_builder() {
        let assertion = AssertionBuilder::new("Test assertion")
            .expected("expected value")
            .actual("actual value")
            .passed()
            .build();

        assert_eq!(assertion.name, "Test assertion");
        assert_eq!(assertion.expected, "expected value");
        assert_eq!(assertion.actual, "actual value");
        assert!(assertion.passed);
    }

    #[test]
    fn test_assertion_builder_failed() {
        let assertion = AssertionBuilder::new("Failed test")
            .expected("foo")
            .actual("bar")
            .failed()
            .build();

        assert!(!assertion.passed);
    }

    #[test]
    fn response_requires_nonempty_stdout() {
        let mut result = mock_execution_result();
        let assertion = Assertions::response_received(&result);
        assert!(assertion.passed);
        assert_eq!(assertion.name, "Response received");

        result.stdout.clear();
        assert!(!Assertions::response_received(&result).passed);
    }

    #[test]
    fn exit_code_matches_expected_status() {
        let mut result = mock_execution_result();
        assert!(Assertions::exit_code(&result, 0).passed);
        result.exit_code = Some(1);
        assert!(!Assertions::exit_code(&result, 0).passed);
    }

    #[test]
    fn no_errors_allows_warnings_but_rejects_errors() {
        let mut result = mock_execution_result();
        assert!(Assertions::no_errors(&result).passed);
        result.stderr = "warning: unused variable".to_string();
        assert!(Assertions::no_errors(&result).passed);
        result.stderr = "Error: something went wrong".to_string();
        assert!(!Assertions::no_errors(&result).passed);
    }

    #[test]
    fn output_contains_requires_matching_text() {
        let result = mock_execution_result();
        assert!(Assertions::output_contains(&result, "Claude").passed);
        assert!(!Assertions::output_contains(&result, "NotPresent").passed);
    }

    #[test]
    fn event_emitted_requires_matching_topic() {
        let result = mock_execution_result();
        assert!(Assertions::event_emitted(&result, "build.done").passed);
        assert!(!Assertions::event_emitted(&result, "nonexistent.event").passed);
    }

    #[test]
    fn iterations_within_checks_limit() {
        let mut result = mock_execution_result();
        assert!(Assertions::iterations_within(&result, 3).passed);
        result.iterations = 5;
        assert!(!Assertions::iterations_within(&result, 3).passed);
    }

    #[test]
    fn no_timeout_rejects_timed_out_results() {
        let mut result = mock_execution_result();
        assert!(Assertions::no_timeout(&result).passed);
        result.timed_out = true;
        assert!(!Assertions::no_timeout(&result).passed);
    }

    #[test]
    fn duration_within_checks_limit() {
        let result = mock_execution_result();
        assert!(Assertions::duration_within(&result, Duration::from_secs(10)).passed);
        assert!(!Assertions::duration_within(&result, Duration::from_secs(1)).passed);
    }

    #[test]
    fn exit_code_success_or_limit_distinguishes_failure_and_signal() {
        let mut result = mock_execution_result();
        for (code, passed) in [
            (Some(0), true),
            (Some(2), true),
            (Some(1), false),
            (None, false),
        ] {
            result.exit_code = code;
            let assertion = Assertions::exit_code_success_or_limit(&result);
            assert_eq!(assertion.passed, passed, "exit code {code:?}");
            assert_eq!(assertion.name, "Exit code (success or limit)");
            if code.is_none() {
                assert!(assertion.actual.contains("signal"));
            }
        }
    }
}
