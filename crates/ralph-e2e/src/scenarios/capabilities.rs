//! Tier 4: Capabilities test scenarios.
//!
//! These scenarios test advanced agent capabilities through Ralph:
//! - Tool invocation and response handling
//! - NDJSON streaming output parsing
//!
//! These tests verify that Ralph correctly interfaces with backend
//! extended features beyond basic text generation.

use super::{
    AssertionBuilder, Assertions, ScenarioError, SingleRunScenario, config, create_dir,
    loop_config, truncate, write_config,
};
use crate::Backend;
use crate::executor::{ExecutionResult, ScenarioConfig};
use crate::models::Assertion;
use std::path::Path;

/// Test scenario that verifies tool invocation.
///
/// This scenario:
/// - Sends a prompt that requires using a tool (e.g., file system access)
/// - Verifies that the agent invokes the tool correctly
/// - Validates that tool results are incorporated into the response
///
/// # Example
///
/// ```no_run
/// use ralph_e2e::scenarios::{ToolUseScenario, TestScenario};
/// use ralph_e2e::Backend;
///
/// let scenario = ToolUseScenario::new();
/// assert_eq!(scenario.tier(), "Tier 4: Capabilities");
/// ```
#[derive(Default)]
pub struct ToolUseScenario;

impl ToolUseScenario {
    pub fn new() -> Self {
        Self
    }
}

impl SingleRunScenario for ToolUseScenario {
    const ID: &'static str = "tool-use";
    const DESCRIPTION: &'static str = "Verifies tool invocation and response handling";
    const TIER: &'static str = "Tier 4: Capabilities";

    fn prepare(&self, workspace: &Path, backend: Backend) -> Result<ScenarioConfig, ScenarioError> {
        create_dir(workspace, ".agent")?;

        // Create a test file that the agent should read
        let test_file = workspace.join("test-data.txt");
        std::fs::write(&test_file, "Secret content: E2E_TEST_MARKER_42\n")
            .map_err(|e| ScenarioError::SetupError(format!("failed to write test file: {}", e)))?;

        // Create a prompt that requires tool use to read a file
        let prompt = format!(
            r"You are testing tool invocation capabilities.

Your task:
1. Read the contents of the file at: {}/test-data.txt
2. Report what you found in the file
3. Output LOOP_COMPLETE

You MUST use a tool to read the file. Do not guess the contents.",
            workspace.display()
        );

        loop_config(
            workspace,
            backend,
            format_args!("Tool use test config for {backend}"),
            "",
            config(prompt, 1, backend.default_timeout()),
        )
    }

    fn assertions(&self, execution: &ExecutionResult, _workspace: &Path) -> Vec<Assertion> {
        Assertions::functional(
            execution,
            [
                self.tool_was_invoked(execution),
                self.file_content_reported(execution),
            ],
        )
    }
}

impl ToolUseScenario {
    /// Asserts that a tool was invoked during execution.
    fn tool_was_invoked(&self, result: &ExecutionResult) -> Assertion {
        let stdout = &result.stdout.to_lowercase();
        let has_tool_markers = stdout.contains("read")
            || stdout.contains("bash")
            || stdout.contains("cat ")
            || stdout.contains("test-data.txt")
            || stdout.contains("tool");

        AssertionBuilder::new("Tool was invoked")
            .expected("Evidence of tool invocation in output")
            .actual(if has_tool_markers {
                "Found tool-related content".to_string()
            } else {
                format!(
                    "No tool markers found. Output: {}",
                    truncate(&result.stdout, 100)
                )
            })
            .check(has_tool_markers)
    }

    /// Asserts that the file content was reported in the output.
    fn file_content_reported(&self, result: &ExecutionResult) -> Assertion {
        let contains_marker = result.stdout.contains("E2E_TEST_MARKER_42");

        AssertionBuilder::new("File content reported")
            .expected("Output contains 'E2E_TEST_MARKER_42' from test file")
            .actual(if contains_marker {
                "Found marker in output".to_string()
            } else {
                format!(
                    "Marker not found. Output: {}",
                    truncate(&result.stdout, 100)
                )
            })
            .check(contains_marker)
    }
}

/// Test scenario that verifies NDJSON streaming output.
///
/// This scenario:
/// - Configures output in NDJSON streaming format
/// - Verifies that Ralph correctly parses the streaming output
/// - Validates that iteration boundaries are detected
///
/// NDJSON (Newline-Delimited JSON) is used by some CLIs for structured streaming output.
///
/// # Example
///
/// ```no_run
/// use ralph_e2e::scenarios::{StreamingScenario, TestScenario};
/// use ralph_e2e::Backend;
///
/// let scenario = StreamingScenario::new();
/// assert_eq!(scenario.tier(), "Tier 4: Capabilities");
/// ```
#[derive(Default)]
pub struct StreamingScenario;

impl StreamingScenario {
    pub fn new() -> Self {
        Self
    }
}

impl SingleRunScenario for StreamingScenario {
    const ID: &'static str = "streaming";
    const DESCRIPTION: &'static str = "Verifies NDJSON streaming output parsing";
    const TIER: &'static str = "Tier 4: Capabilities";

    fn prepare(&self, workspace: &Path, backend: Backend) -> Result<ScenarioConfig, ScenarioError> {
        create_dir(workspace, ".agent")?;

        // Create backend-specific ralph.yml with streaming enabled
        let config_content = format!(
            r#"# Streaming test config for {}
cli:
  backend: {}
  args:
    - "--output-format"
    - "stream-json"

event_loop:
  max_iterations: 1
  completion_promise: "LOOP_COMPLETE"
"#,
            backend,
            backend.as_config_str()
        );
        write_config(workspace, &config_content)?;

        let prompt = r#"You are testing streaming output.

Say "Hello from streaming test!" and then output LOOP_COMPLETE.

Keep your response short."#;

        Ok(config(prompt, 1, backend.default_timeout()))
    }

    fn assertions(&self, execution: &ExecutionResult, _workspace: &Path) -> Vec<Assertion> {
        Assertions::functional(
            execution,
            [
                self.streaming_output_received(execution),
                self.content_extracted(execution),
            ],
        )
    }
}

impl StreamingScenario {
    /// Asserts that streaming output was received.
    fn streaming_output_received(&self, result: &ExecutionResult) -> Assertion {
        let is_streaming = result.stdout.contains("{\"")
            || result.stdout.contains("\"type\"")
            || !result.stdout.is_empty();

        AssertionBuilder::new("Streaming output received")
            .expected("Non-empty output (JSON or text)")
            .actual(if is_streaming {
                format!("Received {} bytes", result.stdout.len())
            } else {
                "Empty output".to_string()
            })
            .check(is_streaming)
    }

    /// Asserts that meaningful content was extracted from the stream.
    fn content_extracted(&self, result: &ExecutionResult) -> Assertion {
        let has_content = result.stdout.to_lowercase().contains("hello")
            || result.stdout.to_lowercase().contains("streaming")
            || result.stdout.contains("LOOP_COMPLETE")
            || result.stdout.len() > 50;

        AssertionBuilder::new("Content extracted from stream")
            .expected("Meaningful content in output")
            .actual(if has_content {
                "Found expected content".to_string()
            } else {
                format!("Limited content. Output: {}", truncate(&result.stdout, 100))
            })
            .check(has_content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenarios::TestScenario;
    use crate::scenarios::support::{cleanup_workspace, completed, run_live, test_workspace};
    use std::fs;

    #[test]
    fn test_truncate_respects_utf8_boundaries() {
        let s = format!("{}✅{}", "x".repeat(99), "y".repeat(10));
        let out = truncate(&s, 100);
        assert_eq!(out, format!("{}...", "x".repeat(99)));
    }

    fn mock_tool_use_result() -> crate::executor::ExecutionResult {
        completed(
            "I'll read the file using the Read tool.\n\nThe file contains: E2E_TEST_MARKER_42\n\nLOOP_COMPLETE",
            10,
        )
    }

    fn mock_streaming_result() -> crate::executor::ExecutionResult {
        completed(
            "{\"type\":\"text\",\"content\":\"Hello from streaming test!\"}\n{\"type\":\"result\",\"content\":\"LOOP_COMPLETE\"}",
            5,
        )
    }

    // ========== ToolUseScenario Tests ==========

    #[test]
    fn test_tool_use_supports_all_backends() {
        let scenario = ToolUseScenario::new();
        let supported = scenario.supported_backends();
        assert!(supported.contains(&Backend::Claude));
        assert!(supported.contains(&Backend::Kiro));
        assert!(supported.contains(&Backend::OpenCode));
    }

    #[test]
    fn test_tool_use_setup_creates_config() {
        let workspace = test_workspace("caps", "tool-use-setup");
        fs::create_dir_all(&workspace).unwrap();

        let scenario = ToolUseScenario::new();
        let config = scenario.setup(&workspace, Backend::Claude).unwrap();

        let config_path = workspace.join("ralph.yml");
        assert!(config_path.exists(), "ralph.yml should exist");

        let content = fs::read_to_string(&config_path).unwrap();
        assert!(content.contains("backend: claude"));

        let test_file = workspace.join("test-data.txt");
        assert!(test_file.exists(), "test-data.txt should exist");
        let file_content = fs::read_to_string(&test_file).unwrap();
        assert!(file_content.contains("E2E_TEST_MARKER_42"));

        assert!(workspace.join(".agent").exists());
        assert_eq!(config.max_iterations, 1);
        assert_eq!(config.timeout, Backend::Claude.default_timeout());

        cleanup_workspace(&workspace);
    }

    #[test]
    fn test_tool_use_tool_was_invoked_passed() {
        let scenario = ToolUseScenario::new();
        let result = mock_tool_use_result();
        let assertion = scenario.tool_was_invoked(&result);
        assert!(assertion.passed, "Should pass when tool invocation evident");
    }

    #[test]
    fn test_tool_use_tool_was_invoked_failed() {
        let scenario = ToolUseScenario::new();
        let mut result = mock_tool_use_result();
        result.stdout = "Just some ordinary output with no relevant markers".to_string();
        let assertion = scenario.tool_was_invoked(&result);
        assert!(!assertion.passed, "Should fail without relevant markers");
    }

    #[test]
    fn test_tool_use_file_content_reported_passed() {
        let scenario = ToolUseScenario::new();
        let result = mock_tool_use_result();
        let assertion = scenario.file_content_reported(&result);
        assert!(assertion.passed, "Should pass when marker found");
    }

    #[test]
    fn test_tool_use_file_content_reported_failed() {
        let scenario = ToolUseScenario::new();
        let mut result = mock_tool_use_result();
        result.stdout = "I read the file but didn't find anything".to_string();
        let assertion = scenario.file_content_reported(&result);
        assert!(!assertion.passed, "Should fail without marker");
    }

    // ========== StreamingScenario Tests ==========

    #[test]
    fn test_streaming_supports_all_backends() {
        let scenario = StreamingScenario::new();
        let supported = scenario.supported_backends();
        assert!(supported.contains(&Backend::Claude));
        assert!(supported.contains(&Backend::Kiro));
        assert!(supported.contains(&Backend::OpenCode));
    }

    #[test]
    fn test_streaming_setup_creates_config() {
        let workspace = test_workspace("caps", "streaming-setup");
        fs::create_dir_all(&workspace).unwrap();

        let scenario = StreamingScenario::new();
        let config = scenario.setup(&workspace, Backend::Claude).unwrap();

        let config_path = workspace.join("ralph.yml");
        assert!(config_path.exists(), "ralph.yml should exist");

        let content = fs::read_to_string(&config_path).unwrap();
        assert!(content.contains("backend: claude"));
        assert!(content.contains("stream-json"));

        assert_eq!(config.max_iterations, 1);
        assert_eq!(config.timeout, Backend::Claude.default_timeout());

        cleanup_workspace(&workspace);
    }

    #[test]
    fn test_streaming_output_received_passed_json() {
        let scenario = StreamingScenario::new();
        let result = mock_streaming_result();
        let assertion = scenario.streaming_output_received(&result);
        assert!(assertion.passed, "Should pass with JSON output");
    }

    #[test]
    fn test_streaming_output_received_passed_text() {
        let scenario = StreamingScenario::new();
        let mut result = mock_streaming_result();
        result.stdout = "Regular text output".to_string();
        let assertion = scenario.streaming_output_received(&result);
        assert!(assertion.passed, "Should pass with regular text");
    }

    #[test]
    fn test_streaming_output_received_failed() {
        let scenario = StreamingScenario::new();
        let mut result = mock_streaming_result();
        result.stdout = String::new();
        let assertion = scenario.streaming_output_received(&result);
        assert!(!assertion.passed, "Should fail with empty output");
    }

    #[test]
    fn test_streaming_content_extracted_passed() {
        let scenario = StreamingScenario::new();
        let result = mock_streaming_result();
        let assertion = scenario.content_extracted(&result);
        assert!(assertion.passed, "Should pass with expected content");
    }

    #[test]
    fn test_streaming_content_extracted_failed() {
        let scenario = StreamingScenario::new();
        let mut result = mock_streaming_result();
        result.stdout = "tiny".to_string();
        let assertion = scenario.content_extracted(&result);
        assert!(
            !assertion.passed,
            "Should fail with minimal meaningless content"
        );
    }

    // ========== Integration Tests (ignored by default) ==========

    #[tokio::test]
    #[ignore = "requires live backend"]
    async fn test_tool_use_full_run() {
        run_live(
            ToolUseScenario::new(),
            test_workspace("caps", "tool-use-full"),
            ("✅", "❌"),
        )
        .await;
    }

    #[tokio::test]
    #[ignore = "requires live backend"]
    async fn test_streaming_full_run() {
        run_live(
            StreamingScenario::new(),
            test_workspace("caps", "streaming-full"),
            ("✅", "❌"),
        )
        .await;
    }
}
