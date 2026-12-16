//! Antigravity (`agy`) stream event types for parsing `--output-format stream-json` output.
//!
//! When invoked with `--output-format stream-json`, `agy` emits newline-delimited
//! JSON events. This module provides typed Rust structures for deserializing
//! and processing these events, plus dispatch helpers for mapping them to Ralph's
//! [`StreamHandler`].

use crate::stream_handler::{SessionResult, StreamHandler};
use serde::{Deserialize, Serialize};

/// Events emitted by `agy`'s `--output-format stream-json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum AgyStreamEvent {
    /// Session initialization - first event emitted.
    Init {
        #[serde(default)]
        conversation_id: Option<String>,
        #[serde(default)]
        init: Option<AgyInitPayload>,
    },

    /// Step update - contains agent responses, tool invocations, or checkpoints.
    StepUpdate { step_update: AgyStepUpdate },

    /// Session complete - final event with stats and response.
    Result { result: AgyResult },

    /// Forward-compatible fallback for unmodeled event types.
    #[serde(other)]
    Other,
}

/// Initialization payload.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct AgyInitPayload {
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub permission_mode: Option<String>,
}

/// Step update payload.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct AgyStepUpdate {
    #[serde(default)]
    pub conversation_id: Option<String>,
    #[serde(default)]
    pub step_index: Option<u64>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub step_type: Option<String>,
    #[serde(default)]
    pub text_delta: Option<String>,
    #[serde(default)]
    pub tool_name: Option<String>,
    #[serde(default)]
    pub tool_info: Option<AgyToolInfo>,
    #[serde(default)]
    pub duration_seconds: Option<f64>,
    #[serde(default)]
    pub usage: Option<AgyUsage>,
}

/// Tool invocation or result info.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct AgyToolInfo {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub parameters: Option<serde_json::Value>,
    #[serde(default)]
    pub output: Option<String>,
}

/// Final session result.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct AgyResult {
    #[serde(default)]
    pub conversation_id: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub response: Option<String>,
    #[serde(default)]
    pub duration_seconds: Option<f64>,
    #[serde(default)]
    pub num_turns: Option<u32>,
    #[serde(default)]
    pub usage: Option<AgyUsage>,
}

/// Token usage statistics reported by `agy`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct AgyUsage {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub thinking_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
}

/// Session state tracker across streaming events.
#[derive(Debug, Default, Clone)]
pub struct AgySessionState {
    pub peak_input_tokens: u64,
    pub total_output_tokens: u64,
    pub peak_cache_read_tokens: u64,
    pub num_turns: u32,
}

impl AgySessionState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn update_usage(&mut self, usage: &AgyUsage) {
        if usage.input_tokens > self.peak_input_tokens {
            self.peak_input_tokens = usage.input_tokens;
        }
        self.total_output_tokens = usage.output_tokens.max(self.total_output_tokens);
        if usage.cache_read_tokens > self.peak_cache_read_tokens {
            self.peak_cache_read_tokens = usage.cache_read_tokens;
        }
    }
}

/// Parser for NDJSON lines from `agy`'s stream output.
pub struct AgyStreamParser;

impl AgyStreamParser {
    /// Parse a single line of NDJSON output.
    pub fn parse_line(line: &str) -> Option<AgyStreamEvent> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }
        serde_json::from_str(trimmed).ok()
    }

    /// Extracts all readable assistant response text from raw NDJSON stream output.
    pub fn extract_all_text(raw_output: &str) -> String {
        let mut extracted = String::new();
        let mut final_response = None;

        for line in raw_output.lines() {
            let Some(event) = Self::parse_line(line) else {
                continue;
            };

            match event {
                AgyStreamEvent::StepUpdate { step_update } => {
                    if step_update.step_type.as_deref() == Some("agent_response")
                        && let Some(text) = step_update.text_delta
                    {
                        extracted.push_str(&text);
                    }
                }
                AgyStreamEvent::Result { result } => {
                    if let Some(resp) = result.response {
                        final_response = Some(resp);
                    }
                }
                _ => {}
            }
        }

        if let Some(resp) = final_response
            && !resp.trim().is_empty()
        {
            return resp;
        }

        if extracted.is_empty() {
            raw_output.to_string()
        } else {
            extracted
        }
    }
}

/// Dispatches an `AgyStreamEvent` to a [`StreamHandler`].
pub fn dispatch_agy_stream_event<H: StreamHandler>(
    event: AgyStreamEvent,
    handler: &mut H,
    extracted_text: &mut String,
    state: &mut AgySessionState,
    context_window: u64,
) -> Option<SessionResult> {
    match event {
        AgyStreamEvent::Init { .. } => None,
        AgyStreamEvent::StepUpdate { step_update } => {
            if let Some(ref usage) = step_update.usage {
                state.update_usage(usage);
            }

            let step_type = step_update.step_type.as_deref().unwrap_or("");
            let step_state = step_update.state.as_deref().unwrap_or("");

            match step_type {
                "agent_response" => {
                    if let Some(delta) = step_update.text_delta {
                        handler.on_text(&delta);
                        extracted_text.push_str(&delta);
                    }
                }
                "tool" => {
                    let tool_name = step_update
                        .tool_name
                        .or_else(|| step_update.tool_info.as_ref().and_then(|t| t.name.clone()))
                        .unwrap_or_else(|| "unknown_tool".to_string());
                    let tool_id = step_update
                        .step_index
                        .map(|i| i.to_string())
                        .unwrap_or_else(|| "0".to_string());

                    if step_state == "ACTIVE" {
                        let params = step_update
                            .tool_info
                            .as_ref()
                            .and_then(|t| t.parameters.clone())
                            .unwrap_or(serde_json::Value::Null);
                        handler.on_tool_call(&tool_name, &tool_id, &params);
                    } else if step_state == "DONE" {
                        let output = step_update
                            .tool_info
                            .as_ref()
                            .and_then(|t| t.output.clone())
                            .unwrap_or_default();
                        handler.on_tool_result(&tool_id, &output);
                    }
                }
                _ => {}
            }
            None
        }
        AgyStreamEvent::Result { result } => {
            if let Some(ref usage) = result.usage {
                state.update_usage(usage);
            }

            let is_error = result.status.as_deref() == Some("ERROR");
            let num_turns = result.num_turns.unwrap_or(state.num_turns.max(1));
            let duration_ms = (result.duration_seconds.unwrap_or(0.0) * 1000.0) as u64;

            let input_tokens = result
                .usage
                .as_ref()
                .map(|u| u.input_tokens)
                .unwrap_or(state.peak_input_tokens);
            let output_tokens = result
                .usage
                .as_ref()
                .map(|u| u.output_tokens)
                .unwrap_or(state.total_output_tokens);
            let cache_read_tokens = result
                .usage
                .as_ref()
                .map(|u| u.cache_read_tokens)
                .unwrap_or(state.peak_cache_read_tokens);

            let session_result = SessionResult {
                duration_ms,
                total_cost_usd: 0.0,
                num_turns,
                is_error,
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_write_tokens: 0,
                context_window,
            };

            handler.on_complete(&session_result);
            Some(session_result)
        }
        AgyStreamEvent::Other => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockHandler {
        text: String,
        tools: Vec<String>,
        completed: bool,
    }

    impl StreamHandler for MockHandler {
        fn on_text(&mut self, text: &str) {
            self.text.push_str(text);
        }
        fn on_tool_call(&mut self, name: &str, _id: &str, _input: &serde_json::Value) {
            self.tools.push(name.to_string());
        }
        fn on_tool_result(&mut self, _id: &str, _content: &str) {}
        fn on_complete(&mut self, _result: &SessionResult) {
            self.completed = true;
        }
        fn on_error(&mut self, _error: &str) {}
    }

    #[test]
    fn test_parse_init_event() {
        let json = r#"{"event":"init","conversation_id":"c123","init":{"cwd":"/repo","tools":["list_dir","run_command"],"permission_mode":"always-proceed"}}"#;
        let event = AgyStreamParser::parse_line(json).unwrap();
        match event {
            AgyStreamEvent::Init {
                conversation_id,
                init,
            } => {
                assert_eq!(conversation_id.as_deref(), Some("c123"));
                let init = init.unwrap();
                assert_eq!(init.cwd.as_deref(), Some("/repo"));
                assert_eq!(init.tools, vec!["list_dir", "run_command"]);
            }
            _ => panic!("Expected Init event"),
        }
    }

    #[test]
    fn test_parse_step_update_text_delta() {
        let json = r#"{"event":"step_update","step_update":{"conversation_id":"c123","step_index":2,"state":"ACTIVE","step_type":"agent_response","text_delta":"Hello World"}}"#;
        let event = AgyStreamParser::parse_line(json).unwrap();
        match event {
            AgyStreamEvent::StepUpdate { step_update } => {
                assert_eq!(step_update.step_type.as_deref(), Some("agent_response"));
                assert_eq!(step_update.text_delta.as_deref(), Some("Hello World"));
            }
            _ => panic!("Expected StepUpdate event"),
        }
    }

    #[test]
    fn test_parse_tool_call_and_result() {
        let tool_call_json = r#"{"event":"step_update","step_update":{"conversation_id":"c123","step_index":3,"state":"ACTIVE","step_type":"tool","tool_name":"list_dir","tool_info":{"name":"list_dir","parameters":{"DirectoryPath":"/repo"}}}}"#;
        let tool_call_event = AgyStreamParser::parse_line(tool_call_json).unwrap();

        let mut handler = MockHandler {
            text: String::new(),
            tools: Vec::new(),
            completed: false,
        };
        let mut extracted = String::new();
        let mut state = AgySessionState::new();

        dispatch_agy_stream_event(
            tool_call_event,
            &mut handler,
            &mut extracted,
            &mut state,
            1_000_000,
        );
        assert_eq!(handler.tools, vec!["list_dir"]);

        let tool_result_json = r#"{"event":"step_update","step_update":{"conversation_id":"c123","step_index":3,"state":"DONE","step_type":"tool","tool_name":"list_dir","duration_seconds":0.05,"tool_info":{"name":"list_dir","parameters":{"DirectoryPath":"/repo"},"output":"file1.txt\nfile2.txt"}}}"#;
        let tool_result_event = AgyStreamParser::parse_line(tool_result_json).unwrap();
        dispatch_agy_stream_event(
            tool_result_event,
            &mut handler,
            &mut extracted,
            &mut state,
            1_000_000,
        );
    }

    #[test]
    fn test_parse_result_event() {
        let json = r#"{"event":"result","result":{"conversation_id":"c123","status":"SUCCESS","response":"Done!\n","duration_seconds":5.2,"num_turns":2,"usage":{"input_tokens":1000,"output_tokens":150,"thinking_tokens":50,"cache_read_tokens":200,"total_tokens":1150}}}"#;
        let event = AgyStreamParser::parse_line(json).unwrap();

        let mut handler = MockHandler {
            text: String::new(),
            tools: Vec::new(),
            completed: false,
        };
        let mut extracted = String::new();
        let mut state = AgySessionState::new();

        let session =
            dispatch_agy_stream_event(event, &mut handler, &mut extracted, &mut state, 1_000_000)
                .unwrap();
        assert!(handler.completed);
        assert!(!session.is_error);
        assert_eq!(session.duration_ms, 5200);
        assert_eq!(session.input_tokens, 1000);
        assert_eq!(session.output_tokens, 150);
        assert_eq!(session.cache_read_tokens, 200);
        assert_eq!(session.context_window, 1_000_000);
    }

    #[test]
    fn test_extract_all_text() {
        let raw = r#"{"event":"init","conversation_id":"c1"}
{"event":"step_update","step_update":{"step_type":"agent_response","text_delta":"Hello "}}
{"event":"step_update","step_update":{"step_type":"agent_response","text_delta":"World\n"}}
{"event":"result","result":{"status":"SUCCESS","response":"Hello World\n"}}"#;

        let text = AgyStreamParser::extract_all_text(raw);
        assert_eq!(text, "Hello World\n");
    }
}
