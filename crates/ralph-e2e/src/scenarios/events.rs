//! Tier 3: Event System test scenarios.
//!
//! These scenarios test Ralph's event handling capabilities:
//! - Event XML parsing from agent output
//! - Backpressure verification (build.done evidence)
//!
//! Events are the primary communication mechanism between the agent and Ralph,
//! so reliable parsing is critical for orchestration correctness.
//!
//! All scenarios are backend-agnostic and can run against any supported backend.

use super::{
    AssertionBuilder, Assertions, ScenarioError, SingleRunScenario, config, create_dir,
    loop_config, truncate,
};
use crate::Backend;
use crate::executor::{ExecutionResult, ScenarioConfig};
use crate::models::Assertion;
use std::path::Path;

/// Test scenario that verifies event XML parsing.
///
/// This scenario:
/// - Sends a prompt that instructs the agent to emit specific events
/// - Verifies that Ralph correctly parses the `<event topic="...">` XML format
/// - Validates that event topics and payloads are captured accurately
///
/// # Example
///
/// ```no_run
/// use ralph_e2e::scenarios::{EventsScenario, TestScenario};
///
/// let scenario = EventsScenario::new();
/// assert_eq!(scenario.tier(), "Tier 3: Events");
/// ```
#[derive(Default)]
pub struct EventsScenario;

impl EventsScenario {
    pub fn new() -> Self {
        Self
    }
}

impl SingleRunScenario for EventsScenario {
    const ID: &'static str = "events";
    const DESCRIPTION: &'static str = "Verifies event XML parsing from agent output";
    const TIER: &'static str = "Tier 3: Events";

    fn prepare(&self, workspace: &Path, backend: Backend) -> Result<ScenarioConfig, ScenarioError> {
        create_dir(workspace, ".agent")?;

        // Create a prompt that instructs the agent to emit specific events
        let prompt = r#"You are testing Ralph's event parsing system.

Your task is to emit a specific event using the XML format:
<event topic="test.event">Test payload data</event>

After emitting the event, output LOOP_COMPLETE to signal completion.

Do exactly this:
1. Output the event XML above
2. Output LOOP_COMPLETE

Nothing else."#;

        loop_config(
            workspace,
            backend,
            "Event parsing test config",
            "",
            config(prompt, 1, backend.default_timeout()),
        )
    }

    fn assertions(&self, execution: &ExecutionResult, _workspace: &Path) -> Vec<Assertion> {
        Assertions::functional(
            execution,
            [
                Assertions::event_emitted(execution, "test.event"),
                self.event_has_payload(execution, "test.event", "Test payload"),
            ],
        )
    }
}

impl EventsScenario {
    /// Asserts that an event has the expected payload substring.
    fn event_has_payload(
        &self,
        result: &ExecutionResult,
        topic: &str,
        expected_substring: &str,
    ) -> Assertion {
        let event = result.events.iter().find(|e| e.topic == topic);
        let has_payload = event
            .map(|e| e.payload.contains(expected_substring))
            .unwrap_or(false);

        AssertionBuilder::new(format!(
            "Event '{}' payload contains '{}'",
            topic, expected_substring
        ))
        .expected(format!("Payload containing '{}'", expected_substring))
        .actual(match event {
            Some(e) => format!("Payload: {}", truncate(&e.payload, 50)),
            None => "Event not found".to_string(),
        })
        .check(has_payload)
    }
}

/// Test scenario that verifies backpressure mechanism.
///
/// This scenario:
/// - Sends a prompt that requires passing tests before completion
/// - Verifies that `build.done` event provides evidence of backpressure checks
/// - Validates that the agent follows the backpressure protocol
///
/// Backpressure is Ralph's mechanism for ensuring code quality gates are passed
/// before work is considered complete.
///
/// # Example
///
/// ```no_run
/// use ralph_e2e::scenarios::{BackpressureScenario, TestScenario};
///
/// let scenario = BackpressureScenario::new();
/// assert_eq!(scenario.tier(), "Tier 3: Events");
/// ```
#[derive(Default)]
pub struct BackpressureScenario;

impl BackpressureScenario {
    pub fn new() -> Self {
        Self
    }
}

impl SingleRunScenario for BackpressureScenario {
    const ID: &'static str = "backpressure";
    const DESCRIPTION: &'static str = "Verifies backpressure mechanism with build.done evidence";
    const TIER: &'static str = "Tier 3: Events";

    fn prepare(&self, workspace: &Path, backend: Backend) -> Result<ScenarioConfig, ScenarioError> {
        create_dir(workspace, ".agent")?;

        // Create a prompt that exercises the backpressure protocol
        // NOTE: Must be explicit about including literal XML tags in output
        let prompt = r#"You are testing Ralph's backpressure mechanism.

Backpressure is Ralph's quality gate system. You must emit a build.done event.

IMPORTANT: You MUST include this EXACT XML in your response text:

<event topic="build.done">
tests: pass
lint: pass
typecheck: pass
audit: pass
coverage: pass
</event>

After emitting the event above, output LOOP_COMPLETE on its own line.

Now emit the event:"#;

        loop_config(
            workspace,
            backend,
            "Backpressure test config",
            "",
            config(prompt, 2, backend.default_timeout()),
        )
    }

    fn assertions(&self, execution: &ExecutionResult, _workspace: &Path) -> Vec<Assertion> {
        Assertions::functional(
            execution,
            [
                Assertions::event_emitted(execution, "build.done"),
                self.build_done_has_evidence(execution),
            ],
        )
    }
}

impl BackpressureScenario {
    /// Asserts that build.done event contains verification evidence.
    fn build_done_has_evidence(&self, result: &ExecutionResult) -> Assertion {
        let event = result.events.iter().find(|e| e.topic == "build.done");
        let has_evidence = event
            .map(|e| {
                // Look for common verification keywords
                let payload = e.payload.to_lowercase();
                payload.contains("pass") || payload.contains("tests") || payload.contains("lint")
            })
            .unwrap_or(false);

        AssertionBuilder::new("build.done has verification evidence")
            .expected("Payload with test/lint/pass keywords")
            .actual(match event {
                Some(e) => format!("Payload: {}", truncate(&e.payload, 50)),
                None => "Event not found".to_string(),
            })
            .check(has_evidence)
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

    #[test]
    fn test_truncate_respects_utf8_boundaries() {
        let s = format!("{}✅{}", "x".repeat(49), "y".repeat(10));
        let out = truncate(&s, 50);
        assert_eq!(out, format!("{}...", "x".repeat(49)));
    }

    fn mock_execution_result() -> crate::executor::ExecutionResult {
        crate::executor::ExecutionResult {
            events: vec![event("test.event", "Test payload data")],
            ..completed(
                "<event topic=\"test.event\">Test payload data</event>\nLOOP_COMPLETE",
                5,
            )
        }
    }

    fn mock_backpressure_result() -> crate::executor::ExecutionResult {
        crate::executor::ExecutionResult {
            events: vec![event(
                "build.done",
                "tests: pass, lint: pass, typecheck: pass, audit: pass, coverage: pass",
            )],
            ..completed(
                "<event topic=\"build.done\">tests: pass, lint: pass, typecheck: pass, audit: pass, coverage: pass</event>\nLOOP_COMPLETE",
                8,
            )
        }
    }

    // ========== EventsScenario Tests ==========

    #[test]
    fn test_events_scenario_description() {
        let scenario = EventsScenario::new();
        assert!(scenario.description().contains("event"));
    }

    #[test]
    fn test_events_setup_creates_config() {
        let workspace = test_workspace("events", "events-setup");
        fs::create_dir_all(&workspace).unwrap();

        let scenario = EventsScenario::new();
        let config = scenario.setup(&workspace, Backend::Claude).unwrap();

        // Verify ralph.yml was created
        let config_path = workspace.join("ralph.yml");
        assert!(config_path.exists(), "ralph.yml should exist");

        // Verify content
        let content = fs::read_to_string(&config_path).unwrap();
        assert!(content.contains("backend: claude"));
        assert!(content.contains("max_iterations: 1"));

        // Verify .agent directory was created
        assert!(workspace.join(".agent").exists());

        // Verify config struct
        assert_eq!(config.max_iterations, 1);

        cleanup_workspace(&workspace);
    }

    #[test]
    fn test_events_event_has_payload_passed() {
        let scenario = EventsScenario::new();
        let result = mock_execution_result();
        let assertion = scenario.event_has_payload(&result, "test.event", "Test payload");
        assert!(
            assertion.passed,
            "Should pass when payload contains expected substring"
        );
    }

    #[test]
    fn test_events_event_has_payload_failed_wrong_substring() {
        let scenario = EventsScenario::new();
        let result = mock_execution_result();
        let assertion = scenario.event_has_payload(&result, "test.event", "nonexistent");
        assert!(
            !assertion.passed,
            "Should fail when payload doesn't contain substring"
        );
    }

    #[test]
    fn test_events_event_has_payload_failed_wrong_topic() {
        let scenario = EventsScenario::new();
        let result = mock_execution_result();
        let assertion = scenario.event_has_payload(&result, "wrong.topic", "Test payload");
        assert!(!assertion.passed, "Should fail when event topic not found");
    }

    #[test]
    fn test_events_event_has_payload_failed_no_events() {
        let scenario = EventsScenario::new();
        let mut result = mock_execution_result();
        result.events = vec![];
        let assertion = scenario.event_has_payload(&result, "test.event", "Test payload");
        assert!(!assertion.passed, "Should fail when no events present");
    }

    // ========== BackpressureScenario Tests ==========

    #[test]
    fn test_backpressure_scenario_description() {
        let scenario = BackpressureScenario::new();
        assert!(scenario.description().contains("backpressure"));
    }

    #[test]
    fn test_backpressure_setup_creates_config() {
        let workspace = test_workspace("events", "backpressure-setup");
        fs::create_dir_all(&workspace).unwrap();

        let scenario = BackpressureScenario::new();
        let config = scenario.setup(&workspace, Backend::Claude).unwrap();

        // Verify ralph.yml was created
        let config_path = workspace.join("ralph.yml");
        assert!(config_path.exists(), "ralph.yml should exist");

        // Verify content
        let content = fs::read_to_string(&config_path).unwrap();
        assert!(content.contains("backend: claude"));
        assert!(content.contains("max_iterations: 2"));

        // Verify config struct
        assert_eq!(config.max_iterations, 2);

        cleanup_workspace(&workspace);
    }

    #[test]
    fn test_backpressure_build_done_has_evidence_passed() {
        let scenario = BackpressureScenario::new();
        let result = mock_backpressure_result();
        let assertion = scenario.build_done_has_evidence(&result);
        assert!(
            assertion.passed,
            "Should pass when build.done has verification evidence"
        );
    }

    #[test]
    fn test_backpressure_build_done_has_evidence_passed_tests_keyword() {
        let scenario = BackpressureScenario::new();
        let mut result = mock_backpressure_result();
        result.events = vec![event("build.done", "all tests passed")];
        let assertion = scenario.build_done_has_evidence(&result);
        assert!(assertion.passed, "Should pass with 'tests' keyword");
    }

    #[test]
    fn test_backpressure_build_done_has_evidence_passed_lint_keyword() {
        let scenario = BackpressureScenario::new();
        let mut result = mock_backpressure_result();
        result.events = vec![event("build.done", "lint clean")];
        let assertion = scenario.build_done_has_evidence(&result);
        assert!(assertion.passed, "Should pass with 'lint' keyword");
    }

    #[test]
    fn test_backpressure_build_done_has_evidence_failed_no_keywords() {
        let scenario = BackpressureScenario::new();
        let mut result = mock_backpressure_result();
        result.events = vec![event("build.done", "completed successfully")];
        let assertion = scenario.build_done_has_evidence(&result);
        assert!(
            !assertion.passed,
            "Should fail without verification keywords"
        );
    }

    #[test]
    fn test_backpressure_build_done_has_evidence_failed_no_event() {
        let scenario = BackpressureScenario::new();
        let mut result = mock_backpressure_result();
        result.events = vec![];
        let assertion = scenario.build_done_has_evidence(&result);
        assert!(
            !assertion.passed,
            "Should fail when build.done event missing"
        );
    }

    #[test]
    fn test_backpressure_build_done_has_evidence_failed_wrong_topic() {
        let scenario = BackpressureScenario::new();
        let mut result = mock_backpressure_result();
        result.events = vec![event("other.event", "tests: pass")];
        let assertion = scenario.build_done_has_evidence(&result);
        assert!(
            !assertion.passed,
            "Should fail when build.done topic not found"
        );
    }

    // ========== Integration Tests (ignored by default) ==========

    #[tokio::test]
    #[ignore = "requires live backend"]
    async fn test_events_full_run() {
        run_live(
            EventsScenario::new(),
            test_workspace("events", "events-full"),
            ("✅", "❌"),
        )
        .await;
    }

    #[tokio::test]
    #[ignore = "requires live backend"]
    async fn test_backpressure_full_run() {
        run_live(
            BackpressureScenario::new(),
            test_workspace("events", "backpressure-full"),
            ("✅", "❌"),
        )
        .await;
    }
}
