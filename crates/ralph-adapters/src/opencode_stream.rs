//! OpenCode stream event types for parsing `opencode run --format json` NDJSON output.
//!
//! When invoked with `--format json`, OpenCode emits newline-delimited JSON events
//! including `step_start`, `text`, `tool_use`, `step_finish`, and `error`.
//! `step_finish` carries per-step token usage, prompt cache counts, and USD cost.

use crate::stream_handler::{SessionResult, StreamHandler};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Events emitted by `opencode run --format json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OpenCodeStreamEvent {
    /// Start of a processing step.
    StepStart {
        #[serde(default)]
        timestamp: Option<u64>,
        #[serde(default, rename = "sessionID")]
        session_id: Option<String>,
    },

    /// Assistant text emitted by the model.
    Text {
        #[serde(default)]
        timestamp: Option<u64>,
        #[serde(default, rename = "sessionID")]
        session_id: Option<String>,
        part: OpenCodeTextPart,
    },

    /// Completed or active tool invocation.
    ToolUse {
        #[serde(default)]
        timestamp: Option<u64>,
        #[serde(default, rename = "sessionID")]
        session_id: Option<String>,
        part: OpenCodeToolPart,
    },

    /// End of a processing step, carrying token usage and cost.
    StepFinish {
        #[serde(default)]
        timestamp: Option<u64>,
        #[serde(default, rename = "sessionID")]
        session_id: Option<String>,
        part: OpenCodeStepFinishPart,
    },

    /// Fatal or step error emitted by OpenCode.
    Error {
        #[serde(default)]
        timestamp: Option<u64>,
        #[serde(default, rename = "sessionID")]
        session_id: Option<String>,
        #[serde(default)]
        error: serde_json::Value,
    },

    /// Forward-compatible fallback for unmodeled event types.
    #[serde(other)]
    Other,
}

/// Payload for `text` events.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct OpenCodeTextPart {
    #[serde(default)]
    pub text: String,
}

/// Payload for `tool_use` events.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct OpenCodeToolPart {
    #[serde(default, rename = "callID")]
    pub call_id: Option<String>,
    #[serde(default)]
    pub tool: Option<String>,
    #[serde(default)]
    pub state: Option<OpenCodeToolState>,
}

/// Tool invocation state nested under `tool_use.part.state`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct OpenCodeToolState {
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub input: Option<serde_json::Value>,
    #[serde(default)]
    pub output: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

/// Payload for `step_finish` events.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct OpenCodeStepFinishPart {
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub cost: Option<f64>,
    #[serde(default)]
    pub tokens: Option<OpenCodeTokens>,
}

/// Token counts reported in `step_finish.part.tokens`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct OpenCodeTokens {
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub output: u64,
    #[serde(default)]
    pub reasoning: u64,
    #[serde(default)]
    pub cache: OpenCodeCacheTokens,
}

/// Prompt cache token counts nested under `step_finish.part.tokens.cache`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct OpenCodeCacheTokens {
    #[serde(default)]
    pub read: u64,
    #[serde(default)]
    pub write: u64,
}

/// Accumulates session telemetry across OpenCode `step_finish` and `error` events.
#[derive(Debug, Clone, Default)]
pub struct OpenCodeSessionMetrics {
    /// Peak live input tokens (non-cached input + cache read + cache write).
    peak_input: u64,
    /// Cumulative output tokens (including reasoning tokens when reported).
    total_output: u64,
    /// Peak prompt cache read tokens seen in a single step.
    peak_cache_read: u64,
    /// Peak prompt cache write tokens seen in a single step.
    peak_cache_write: u64,
    /// Cumulative USD cost across steps.
    total_cost_usd: f64,
    /// Number of finished steps observed in the session.
    num_turns: u32,
    /// Whether any `step_finish` event with telemetry was observed.
    saw_step_finish: bool,
    /// Whether any `error` event was observed.
    saw_error: bool,
}

impl OpenCodeSessionMetrics {
    pub fn new() -> Self {
        Self::default()
    }

    /// Folds one OpenCode event into the session totals.
    pub fn observe(&mut self, event: &OpenCodeStreamEvent) {
        match event {
            OpenCodeStreamEvent::StepFinish { part, .. } => {
                self.saw_step_finish = true;
                self.num_turns = self.num_turns.saturating_add(1);

                if let Some(cost) = part.cost
                    && cost.is_finite()
                    && cost >= 0.0
                {
                    self.total_cost_usd += cost;
                }

                if let Some(tokens) = &part.tokens {
                    // OpenCode reports non-cached `input` separately from `cache.{read,write}`.
                    // Mirror ClaudeSessionMetrics so `input_tokens` represents peak live context.
                    let turn_input = tokens
                        .input
                        .saturating_add(tokens.cache.read)
                        .saturating_add(tokens.cache.write);
                    self.peak_input = self.peak_input.max(turn_input);
                    let turn_output = tokens.output.saturating_add(tokens.reasoning);
                    self.total_output = self.total_output.saturating_add(turn_output);
                    self.peak_cache_read = self.peak_cache_read.max(tokens.cache.read);
                    self.peak_cache_write = self.peak_cache_write.max(tokens.cache.write);
                }
            }
            OpenCodeStreamEvent::Error { .. } => {
                self.saw_error = true;
            }
            _ => {}
        }
    }

    /// Produces a [`SessionResult`] when the stream emitted telemetry or an error.
    ///
    /// Returns `None` when no `step_finish` or `error` events were observed so
    /// unavailable telemetry stays distinguishable from real zero usage.
    pub fn finalize(
        &self,
        duration: Duration,
        process_success: bool,
        context_window: u64,
    ) -> Option<SessionResult> {
        if !self.saw_step_finish && !self.saw_error {
            return None;
        }
        Some(SessionResult {
            duration_ms: duration.as_millis() as u64,
            total_cost_usd: self.total_cost_usd,
            num_turns: self.num_turns,
            is_error: !process_success || self.saw_error,
            input_tokens: self.peak_input,
            output_tokens: self.total_output,
            cache_read_tokens: self.peak_cache_read,
            cache_write_tokens: self.peak_cache_write,
            context_window,
        })
    }

    pub fn saw_error(&self) -> bool {
        self.saw_error
    }
}

/// Parser for NDJSON lines from `opencode run --format json`.
pub struct OpenCodeStreamParser;

impl OpenCodeStreamParser {
    /// Parses one NDJSON line. Returns `None` for empty or non-JSON lines.
    pub fn parse_line(line: &str) -> Option<OpenCodeStreamEvent> {
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.starts_with('{') {
            return None;
        }
        serde_json::from_str(trimmed).ok()
    }

    /// Extracts concatenated assistant text from raw OpenCode NDJSON output.
    /// Falls back to `raw_output` when no `text` events were parsed.
    pub fn extract_all_text(raw_output: &str) -> String {
        let mut extracted = String::new();
        for line in raw_output.lines() {
            if let Some(OpenCodeStreamEvent::Text { part, .. }) = Self::parse_line(line) {
                extracted.push_str(&part.text);
            }
        }
        if extracted.is_empty() {
            raw_output.to_string()
        } else {
            extracted
        }
    }
}

/// Dispatches an [`OpenCodeStreamEvent`] to a [`StreamHandler`] and updates
/// extracted text and accumulated metrics.
pub fn dispatch_opencode_stream_event<H: StreamHandler>(
    event: OpenCodeStreamEvent,
    handler: &mut H,
    extracted_text: &mut String,
    metrics: &mut OpenCodeSessionMetrics,
) {
    metrics.observe(&event);

    match event {
        OpenCodeStreamEvent::Text { part, .. } => {
            if !part.text.is_empty() {
                handler.on_text(&part.text);
                extracted_text.push_str(&part.text);
            }
        }
        OpenCodeStreamEvent::ToolUse { part, .. } => {
            let tool_name = part.tool.unwrap_or_else(|| "unknown_tool".to_string());
            let tool_id = part.call_id.unwrap_or_else(|| "0".to_string());
            if let Some(state) = part.state {
                let input = state.input.unwrap_or(serde_json::Value::Null);
                handler.on_tool_call(&tool_name, &tool_id, &input);
                if matches!(state.status.as_deref(), Some("completed" | "error")) {
                    let output = state.output.or(state.error).unwrap_or_default();
                    handler.on_tool_result(&tool_id, &output);
                }
            }
        }
        OpenCodeStreamEvent::Error { error, .. } => {
            let msg = if let Some(s) = error.as_str() {
                s.to_string()
            } else {
                error.to_string()
            };
            handler.on_error(&msg);
        }
        OpenCodeStreamEvent::StepStart { .. }
        | OpenCodeStreamEvent::StepFinish { .. }
        | OpenCodeStreamEvent::Other => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockHandler {
        text: String,
        tools: Vec<String>,
        tool_results: Vec<String>,
        errors: Vec<String>,
    }

    impl MockHandler {
        fn new() -> Self {
            Self {
                text: String::new(),
                tools: Vec::new(),
                tool_results: Vec::new(),
                errors: Vec::new(),
            }
        }
    }

    impl StreamHandler for MockHandler {
        fn on_text(&mut self, text: &str) {
            self.text.push_str(text);
        }
        fn on_tool_call(&mut self, name: &str, _id: &str, _input: &serde_json::Value) {
            self.tools.push(name.to_string());
        }
        fn on_tool_result(&mut self, _id: &str, content: &str) {
            self.tool_results.push(content.to_string());
        }
        fn on_complete(&mut self, _result: &SessionResult) {}
        fn on_error(&mut self, error: &str) {
            self.errors.push(error.to_string());
        }
    }

    #[test]
    fn test_parse_real_issue_441_step_finish_fixture() {
        let line = r#"{"type":"step_finish","part":{"type":"step-finish","reason":"stop","cost":0.089453019,"tokens":{"input":4465,"output":2,"reasoning":0,"cache":{"read":384,"write":0}}}}"#;
        let event = OpenCodeStreamParser::parse_line(line).expect("should parse step_finish");

        let mut handler = MockHandler::new();
        let mut extracted = String::new();
        let mut metrics = OpenCodeSessionMetrics::new();

        dispatch_opencode_stream_event(event, &mut handler, &mut extracted, &mut metrics);
        let result = metrics
            .finalize(Duration::from_millis(1234), true, 1_048_576)
            .expect("should produce SessionResult");

        assert_eq!(result.duration_ms, 1234);
        assert_eq!(result.input_tokens, 4849);
        assert_eq!(result.output_tokens, 2);
        assert_eq!(result.cache_read_tokens, 384);
        assert_eq!(result.cache_write_tokens, 0);
        assert_eq!(result.num_turns, 1);
        assert_eq!(result.context_window, 1_048_576);
        assert!(!result.is_error);
        assert!((result.total_cost_usd - 0.089_453_019).abs() < 1e-12);
    }

    #[test]
    fn test_multi_step_accumulation_peak_context_sum_cost_and_reasoning() {
        let lines = [
            r#"{"type":"step_start","timestamp":1767036059338,"sessionID":"ses_1","part":{"type":"step-start"}}"#,
            r#"{"type":"tool_use","timestamp":1767036061199,"sessionID":"ses_1","part":{"type":"tool","callID":"r1","tool":"bash","state":{"status":"completed","input":{"command":"echo hello"},"output":"hello\n"}}}"#,
            r#"{"type":"step_finish","timestamp":1767036062000,"sessionID":"ses_1","part":{"type":"step-finish","reason":"tool-calls","cost":0.01,"tokens":{"input":209,"output":45,"reasoning":12,"cache":{"read":18944,"write":100}}}}"#,
            r#"{"type":"text","timestamp":1767036064268,"sessionID":"ses_1","part":{"type":"text","text":"Hello, world!\n"}}"#,
            r#"{"type":"step_finish","timestamp":1767036065000,"sessionID":"ses_1","part":{"type":"step-finish","reason":"stop","cost":0.025,"tokens":{"input":500,"output":20,"reasoning":8,"cache":{"read":10000,"write":0}}}}"#,
        ];

        let mut handler = MockHandler::new();
        let mut extracted = String::new();
        let mut metrics = OpenCodeSessionMetrics::new();

        for line in lines {
            let event = OpenCodeStreamParser::parse_line(line).unwrap();
            dispatch_opencode_stream_event(event, &mut handler, &mut extracted, &mut metrics);
        }

        assert_eq!(handler.tools, vec!["bash"]);
        assert_eq!(handler.tool_results, vec!["hello\n"]);
        assert_eq!(handler.text, "Hello, world!\n");
        assert_eq!(extracted, "Hello, world!\n");

        let result = metrics
            .finalize(Duration::from_secs(5), true, 200_000)
            .unwrap();
        // Step 1 live input: 209 + 18944 + 100 = 19253; Step 2: 500 + 10000 + 0 = 10500
        assert_eq!(result.input_tokens, 19_253);
        // Output sums (output + reasoning) across both steps: (45+12) + (20+8) = 85
        assert_eq!(result.output_tokens, 85);
        assert_eq!(result.cache_read_tokens, 18_944);
        assert_eq!(result.cache_write_tokens, 100);
        assert_eq!(result.num_turns, 2);
        assert!((result.total_cost_usd - 0.035).abs() < 1e-12);
    }

    #[test]
    fn test_no_step_finish_returns_none_and_error_sets_is_error() {
        let mut metrics = OpenCodeSessionMetrics::new();
        let text_event = OpenCodeStreamParser::parse_line(
            r#"{"type":"text","part":{"type":"text","text":"hi"}}"#,
        )
        .unwrap();
        metrics.observe(&text_event);
        assert!(
            metrics.finalize(Duration::from_secs(1), true, 0).is_none(),
            "missing telemetry must return None instead of fabricated zeroes"
        );

        let error_event = OpenCodeStreamParser::parse_line(
            r#"{"type":"error","error":{"name":"APIError","message":"rate limited"}}"#,
        )
        .unwrap();
        let mut handler = MockHandler::new();
        let mut extracted = String::new();
        dispatch_opencode_stream_event(error_event, &mut handler, &mut extracted, &mut metrics);
        assert_eq!(handler.errors.len(), 1);
        let result = metrics.finalize(Duration::from_secs(1), true, 0).unwrap();
        assert!(result.is_error);
    }

    #[test]
    fn test_extract_all_text_falls_back_for_plain_text() {
        assert_eq!(
            OpenCodeStreamParser::extract_all_text("plain text output"),
            "plain text output"
        );
        let ndjson = concat!(
            r#"{"type":"step_start","part":{"type":"step-start"}}"#,
            "\n",
            r#"{"type":"text","part":{"type":"text","text":"part 1 "}}"#,
            "\n",
            r#"{"type":"text","part":{"type":"text","text":"part 2"}}"#,
        );
        assert_eq!(
            OpenCodeStreamParser::extract_all_text(ndjson),
            "part 1 part 2"
        );
    }
}
