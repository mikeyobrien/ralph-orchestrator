//! Tier 2: Orchestration Loop test scenarios (backend-agnostic).
//!
//! These scenarios test the full Ralph orchestration loop, including:
//! - Single iteration completion
//! - Multi-iteration workflows
//! - LOOP_COMPLETE detection
//!
//! These scenarios are backend-agnostic and support all configured backends.
//! They are more complex than Tier 1 connectivity tests and require prompts
//! designed to trigger specific orchestration behaviors.

use super::{
    AssertionBuilder, Assertions, ScenarioError, SingleRunScenario, config, create_dir, loop_config,
};
use crate::Backend;
use crate::executor::{ExecutionResult, ScenarioConfig};
use crate::models::Assertion;
use std::path::Path;

/// Test scenario that verifies a single iteration completes successfully.
///
/// This scenario is backend-agnostic and:
/// - Configures max_iterations to 1
/// - Sends a simple task that completes in one turn
/// - Verifies exactly 1 iteration completed
/// - Verifies the completion signal was emitted
///
/// # Example
///
/// ```no_run
/// use ralph_e2e::scenarios::{SingleIterScenario, TestScenario};
/// use ralph_e2e::executor::RalphExecutor;
/// use std::path::Path;
///
/// #[tokio::main]
/// async fn main() {
///     let scenario = SingleIterScenario::new();
///     assert_eq!(scenario.tier(), "Tier 2: Orchestration Loop");
/// }
/// ```
#[derive(Default)]
pub struct SingleIterScenario;

impl SingleIterScenario {
    pub fn new() -> Self {
        Self
    }
}

impl SingleRunScenario for SingleIterScenario {
    const ID: &'static str = "single-iter";
    const DESCRIPTION: &'static str = "Verifies single iteration completion signal";
    const TIER: &'static str = "Tier 2: Orchestration Loop";

    fn prepare(&self, workspace: &Path, backend: Backend) -> Result<ScenarioConfig, ScenarioError> {
        create_dir(workspace, ".agent")?;

        // Create a prompt that completes in a single iteration
        let prompt = r"You are testing Ralph orchestration.
Complete this task in a single iteration:
1. Do the requested work
2. Output LOOP_COMPLETE to signal completion

Output LOOP_COMPLETE when the work is complete.";

        loop_config(
            workspace,
            backend,
            "Single iteration test config",
            "",
            config(prompt, 1, backend.default_timeout()),
        )
    }

    fn assertions(&self, execution: &ExecutionResult, _workspace: &Path) -> Vec<Assertion> {
        Assertions::functional(
            execution,
            [
                Assertions::iterations_within(execution, 1),
                self.completion_signal_emitted(execution),
            ],
        )
    }
}

impl SingleIterScenario {
    /// Asserts that the backend emitted the configured completion signal.
    fn completion_signal_emitted(&self, result: &ExecutionResult) -> Assertion {
        let emitted = result.stdout.contains("LOOP_COMPLETE")
            || result.termination_reason.as_deref() == Some("LOOP_COMPLETE");
        AssertionBuilder::new("Completion signal emitted")
            .expected("Output or termination reason contains LOOP_COMPLETE")
            .actual(if emitted {
                "LOOP_COMPLETE observed".to_string()
            } else {
                format!(
                    "No LOOP_COMPLETE observed; termination reason: {:?}",
                    result.termination_reason
                )
            })
            .check(emitted)
    }
}

/// Test scenario that verifies multi-iteration workflow.
///
/// This scenario is backend-agnostic and:
/// - Configures max_iterations to 3
/// - Sends a task requiring multiple steps
/// - Verifies iteration count progression
/// - Verifies events emitted between iterations
///
/// # Example
///
/// ```no_run
/// use ralph_e2e::scenarios::{MultiIterScenario, TestScenario};
///
/// let scenario = MultiIterScenario::new();
/// assert_eq!(scenario.id(), "multi-iter");
/// ```
#[derive(Default)]
pub struct MultiIterScenario;

impl MultiIterScenario {
    pub fn new() -> Self {
        Self
    }
}

impl SingleRunScenario for MultiIterScenario {
    const ID: &'static str = "multi-iter";
    const DESCRIPTION: &'static str = "Verifies multi-iteration workflow with event progression";
    const TIER: &'static str = "Tier 2: Orchestration Loop";

    fn prepare(&self, workspace: &Path, backend: Backend) -> Result<ScenarioConfig, ScenarioError> {
        create_dir(workspace, ".agent")?;

        // Create a prompt designed to require multiple iterations
        // NOTE: The prompt must emphasize the exact XML format since LLMs may paraphrase.
        // We also need to be explicit about emitting events in the agent's text output.
        let prompt = r#"You are testing Ralph orchestration with multiple iterations.

Your task requires emitting events using this EXACT XML format in your text output:

<event topic="TOPIC_NAME">
payload content here
</event>

Complete these phases:
1. First, emit: <event topic="phase.init">Starting phase 1</event>
2. Then emit: <event topic="phase.process">Processing in phase 2</event>
3. Finally emit: <event topic="phase.complete">Done</event>

IMPORTANT: You MUST include the literal XML tags above in your response text.
After all events are emitted, output LOOP_COMPLETE on its own line."#;

        loop_config(
            workspace,
            backend,
            "Multi-iteration test config",
            "",
            config(prompt, 3, backend.default_timeout()),
        )
    }

    fn assertions(&self, execution: &ExecutionResult, _workspace: &Path) -> Vec<Assertion> {
        Assertions::functional(
            execution,
            [
                self.iterations_match(execution, 3),
                self.events_progressed(execution),
            ],
        )
    }
}

impl MultiIterScenario {
    /// Asserts that exactly the expected number of iterations occurred.
    fn iterations_match(&self, result: &ExecutionResult, expected: u32) -> Assertion {
        let matched = result.iterations == expected;
        AssertionBuilder::new(format!("Completed in {} iterations", expected))
            .expected(format!("{} iterations", expected))
            .actual(format!("{} iterations", result.iterations))
            .check(matched)
    }

    /// Asserts that multiple events were emitted showing progression.
    fn events_progressed(&self, result: &ExecutionResult) -> Assertion {
        // We expect at least 2 events (init, process, and/or complete)
        let event_count = result.events.len();
        let progressed = event_count >= 2;
        AssertionBuilder::new("Events show progression")
            .expected("At least 2 events emitted")
            .actual(format!(
                "{} events emitted: {:?}",
                event_count,
                result.events.iter().map(|e| &e.topic).collect::<Vec<_>>()
            ))
            .check(progressed)
    }
}

/// Test scenario that verifies LOOP_COMPLETE detection.
///
/// This scenario is backend-agnostic and:
/// - Sends a task that explicitly outputs LOOP_COMPLETE
/// - Verifies the termination reason is detected correctly
///
/// # Example
///
/// ```no_run
/// use ralph_e2e::scenarios::{CompletionScenario, TestScenario};
///
/// let scenario = CompletionScenario::new();
/// assert_eq!(scenario.id(), "completion");
/// ```
#[derive(Default)]
pub struct CompletionScenario;

impl CompletionScenario {
    pub fn new() -> Self {
        Self
    }
}

impl SingleRunScenario for CompletionScenario {
    const ID: &'static str = "completion";
    const DESCRIPTION: &'static str = "Verifies LOOP_COMPLETE detection terminates orchestration";
    const TIER: &'static str = "Tier 2: Orchestration Loop";

    fn prepare(&self, workspace: &Path, backend: Backend) -> Result<ScenarioConfig, ScenarioError> {
        create_dir(workspace, ".agent")?;

        // Create a prompt that outputs completion signal quickly
        // NOTE: Ralph uses a dual-confirmation pattern that requires the completion promise
        // to appear in two consecutive iterations. To speed this up, we make it very clear
        // that the agent should output LOOP_COMPLETE multiple times.
        let prompt = r"You are testing Ralph's completion detection.

Your ONLY task is to output the completion signal LOOP_COMPLETE.

IMPORTANT: Ralph uses dual-confirmation. You MUST output LOOP_COMPLETE in this response
and in any subsequent responses until the loop terminates.

Output LOOP_COMPLETE now:
LOOP_COMPLETE

Keep outputting LOOP_COMPLETE until the orchestration ends.";

        loop_config(
            workspace,
            backend,
            "Completion detection test config",
            "",
            config(prompt, 5, backend.default_timeout()),
        )
    }

    fn assertions(&self, execution: &ExecutionResult, _workspace: &Path) -> Vec<Assertion> {
        Assertions::functional(
            execution,
            [
                self.loop_complete_detected(execution),
                self.terminated_early(execution),
            ],
        )
    }
}

impl CompletionScenario {
    /// Asserts that LOOP_COMPLETE was detected as the termination reason.
    fn loop_complete_detected(&self, result: &ExecutionResult) -> Assertion {
        let detected = result.termination_reason.as_ref() == Some(&"LOOP_COMPLETE".to_string());
        AssertionBuilder::new("LOOP_COMPLETE detected")
            .expected("Termination reason: LOOP_COMPLETE")
            .actual(format!(
                "Termination reason: {:?}",
                result.termination_reason
            ))
            .check(detected)
    }

    /// Asserts that the loop terminated before max iterations.
    fn terminated_early(&self, result: &ExecutionResult) -> Assertion {
        // Should complete in fewer than max_iterations (5)
        let early = result.iterations < 5 && result.iterations > 0;
        AssertionBuilder::new("Terminated before max iterations")
            .expected("1-4 iterations (early termination)")
            .actual(format!("{} iterations", result.iterations))
            .check(early)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenarios::TestScenario;
    use crate::scenarios::support::{
        cleanup_workspace, completed, event, run_live, test_workspace,
    };
    use std::fs;

    fn mock_execution_result() -> crate::executor::ExecutionResult {
        crate::executor::ExecutionResult {
            scratchpad: Some("## Tasks\n- [x] Test task".to_string()),
            ..completed("[Iteration 1] Working...", 5)
        }
    }

    // ========== SingleIterScenario Tests ==========

    #[test]
    fn test_single_iter_setup_creates_config() {
        let workspace = test_workspace("orch", "single-iter-setup");
        fs::create_dir_all(&workspace).unwrap();

        let scenario = SingleIterScenario::new();
        let config = scenario.setup(&workspace, Backend::Claude).unwrap();

        // Verify ralph.yml was created
        let config_path = workspace.join("ralph.yml");
        assert!(config_path.exists(), "ralph.yml should exist");

        // Verify content includes backend and iterations
        let content = fs::read_to_string(&config_path).unwrap();
        assert!(content.contains("backend: claude"));
        assert!(content.contains("max_iterations: 1"));
        assert!(content.contains("completion_promise:"));

        // Verify .agent directory was created
        assert!(workspace.join(".agent").exists());

        // Verify config struct
        assert_eq!(config.max_iterations, 1);
        assert_eq!(config.timeout, Backend::Claude.default_timeout());

        cleanup_workspace(&workspace);
    }

    #[test]
    fn test_single_iter_completion_signal_assertion_passed() {
        let scenario = SingleIterScenario::new();
        let mut result = mock_execution_result();
        result.stdout = "Work complete\nLOOP_COMPLETE".to_string();
        let assertion = scenario.completion_signal_emitted(&result);
        assert!(
            assertion.passed,
            "Should pass when LOOP_COMPLETE is emitted"
        );
    }

    #[test]
    fn test_single_iter_completion_signal_assertion_passed_from_reason() {
        let scenario = SingleIterScenario::new();
        let mut result = mock_execution_result();
        result.stdout = "Work complete".to_string();
        result.termination_reason = Some("LOOP_COMPLETE".to_string());
        let assertion = scenario.completion_signal_emitted(&result);
        assert!(
            assertion.passed,
            "Should pass when LOOP_COMPLETE is the termination reason"
        );
    }

    #[test]
    fn test_single_iter_completion_signal_assertion_failed() {
        let scenario = SingleIterScenario::new();
        let mut result = mock_execution_result();
        result.stdout = "Work complete".to_string();
        result.termination_reason = Some("MAX_ITERATIONS".to_string());
        let assertion = scenario.completion_signal_emitted(&result);
        assert!(
            !assertion.passed,
            "Should fail when no completion signal is observed"
        );
    }

    #[test]
    fn test_single_iter_description() {
        let scenario = SingleIterScenario::new();
        assert!(scenario.description().contains("single iteration"));
    }

    // ========== MultiIterScenario Tests ==========

    #[test]
    fn test_multi_iter_setup_creates_config() {
        let workspace = test_workspace("orch", "multi-iter-setup");
        fs::create_dir_all(&workspace).unwrap();

        let scenario = MultiIterScenario::new();
        let config = scenario.setup(&workspace, Backend::Claude).unwrap();

        // Verify ralph.yml was created
        let config_path = workspace.join("ralph.yml");
        assert!(config_path.exists(), "ralph.yml should exist");

        // Verify content includes multi-iteration config
        let content = fs::read_to_string(&config_path).unwrap();
        assert!(content.contains("backend: claude"));
        assert!(content.contains("max_iterations: 3"));

        // Verify config struct
        assert_eq!(config.max_iterations, 3);
        assert_eq!(config.timeout, Backend::Claude.default_timeout());

        cleanup_workspace(&workspace);
    }

    #[test]
    fn test_multi_iter_iterations_match_passed() {
        let scenario = MultiIterScenario::new();
        let mut result = mock_execution_result();
        result.iterations = 3;
        let assertion = scenario.iterations_match(&result, 3);
        assert!(
            assertion.passed,
            "Should pass when iterations match expected"
        );
    }

    #[test]
    fn test_multi_iter_iterations_match_failed() {
        let scenario = MultiIterScenario::new();
        let mut result = mock_execution_result();
        result.iterations = 2;
        let assertion = scenario.iterations_match(&result, 3);
        assert!(!assertion.passed, "Should fail when iterations don't match");
    }

    #[test]
    fn test_multi_iter_events_progressed_passed() {
        let scenario = MultiIterScenario::new();
        let mut result = mock_execution_result();
        result.events = vec![
            event("phase.init", "Starting"),
            event("phase.process", "Processing"),
            event("phase.complete", "Done"),
        ];
        let assertion = scenario.events_progressed(&result);
        assert!(assertion.passed, "Should pass when multiple events emitted");
    }

    #[test]
    fn test_multi_iter_events_progressed_failed() {
        let scenario = MultiIterScenario::new();
        let mut result = mock_execution_result();
        result.events = vec![event("single.event", "Only one")];
        let assertion = scenario.events_progressed(&result);
        assert!(!assertion.passed, "Should fail when only one event emitted");
    }

    #[test]
    fn test_multi_iter_description() {
        let scenario = MultiIterScenario::new();
        assert!(scenario.description().contains("multi-iteration"));
    }

    // ========== CompletionScenario Tests ==========

    #[test]
    fn test_completion_setup_creates_config() {
        let workspace = test_workspace("orch", "completion-setup");
        fs::create_dir_all(&workspace).unwrap();

        let scenario = CompletionScenario::new();
        let config = scenario.setup(&workspace, Backend::Claude).unwrap();

        // Verify ralph.yml was created
        let config_path = workspace.join("ralph.yml");
        assert!(config_path.exists(), "ralph.yml should exist");

        // Verify content includes higher max iterations (to test early termination)
        let content = fs::read_to_string(&config_path).unwrap();
        assert!(content.contains("backend: claude"));
        assert!(content.contains("max_iterations: 5"));
        assert!(content.contains("completion_promise: \"LOOP_COMPLETE\""));

        // Verify config struct
        assert_eq!(config.max_iterations, 5);

        cleanup_workspace(&workspace);
    }

    #[test]
    fn test_completion_loop_complete_detected_passed() {
        let scenario = CompletionScenario::new();
        let result = mock_execution_result(); // Has LOOP_COMPLETE
        let assertion = scenario.loop_complete_detected(&result);
        assert!(assertion.passed, "Should pass when LOOP_COMPLETE detected");
    }

    #[test]
    fn test_completion_loop_complete_detected_failed() {
        let scenario = CompletionScenario::new();
        let mut result = mock_execution_result();
        result.termination_reason = Some("MAX_ITERATIONS".to_string());
        let assertion = scenario.loop_complete_detected(&result);
        assert!(
            !assertion.passed,
            "Should fail when termination reason is not LOOP_COMPLETE"
        );
    }

    #[test]
    fn test_completion_loop_complete_detected_failed_none() {
        let scenario = CompletionScenario::new();
        let mut result = mock_execution_result();
        result.termination_reason = None;
        let assertion = scenario.loop_complete_detected(&result);
        assert!(!assertion.passed, "Should fail when no termination reason");
    }

    #[test]
    fn test_completion_terminated_early_passed() {
        let scenario = CompletionScenario::new();
        let mut result = mock_execution_result();
        result.iterations = 2; // Less than max 5
        let assertion = scenario.terminated_early(&result);
        assert!(
            assertion.passed,
            "Should pass when terminated before max iterations"
        );
    }

    #[test]
    fn test_completion_terminated_early_failed_at_max() {
        let scenario = CompletionScenario::new();
        let mut result = mock_execution_result();
        result.iterations = 5; // Equals max
        let assertion = scenario.terminated_early(&result);
        assert!(!assertion.passed, "Should fail when ran all max iterations");
    }

    #[test]
    fn test_completion_terminated_early_failed_zero() {
        let scenario = CompletionScenario::new();
        let mut result = mock_execution_result();
        result.iterations = 0; // No iterations
        let assertion = scenario.terminated_early(&result);
        assert!(!assertion.passed, "Should fail when no iterations ran");
    }

    #[test]
    fn test_completion_description() {
        let scenario = CompletionScenario::new();
        assert!(scenario.description().contains("LOOP_COMPLETE"));
    }

    // ========== Integration Test (ignored by default) ==========

    #[tokio::test]
    #[ignore = "requires live backend"]
    async fn test_single_iter_full_run() {
        run_live(
            SingleIterScenario::new(),
            test_workspace("orch", "single-iter-full"),
            ("✅", "❌"),
        )
        .await;
    }

    #[tokio::test]
    #[ignore = "requires live backend"]
    async fn test_multi_iter_full_run() {
        run_live(
            MultiIterScenario::new(),
            test_workspace("orch", "multi-iter-full"),
            ("✅", "❌"),
        )
        .await;
    }

    #[tokio::test]
    #[ignore = "requires live backend"]
    async fn test_completion_full_run() {
        run_live(
            CompletionScenario::new(),
            test_workspace("orch", "completion-full"),
            ("✅", "❌"),
        )
        .await;
    }
}
