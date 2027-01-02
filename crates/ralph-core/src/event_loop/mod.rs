//! Event loop orchestration.
//!
//! The event loop coordinates the execution of hats via pub/sub messaging.

#[cfg(test)]
mod gate_tests;
mod gating;
mod loop_state;
#[cfg(test)]
mod script_hat_tests;
mod script_hats;
#[cfg(test)]
mod tests;

pub use loop_state::LoopState;
pub use script_hats::{SCRIPT_STDERR_TAIL_BYTES, ScriptFailure};

use crate::config::{HatBackend, InjectMode, RalphConfig, ScratchpadConfig};
use crate::diagnostics::DiagnosticsCollector;
use crate::event_parser::{EventParser, MutationEvidence, MutationStatus};
use crate::event_reader::EventReader;
use crate::hat_registry::HatRegistry;
use crate::hatless_ralph::HatlessRalph;
use crate::instructions::InstructionBuilder;
use crate::loop_context::LoopContext;
use crate::memory_store::{MarkdownMemoryStore, format_memories_as_markdown, truncate_to_budget};
use crate::skill_registry::SkillRegistry;
use crate::text::floor_char_boundary;
use gating::CompletionGate;
use ralph_proto::{CheckinContext, Event, EventBus, Hat, HatId, RobotService};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use tracing::{debug, info, warn};

/// Appended after injected memories so agents weigh them as notes, not rules.
const MEMORIES_FRAMING: &str = "\n\nThese memories are notes from earlier iterations, not standing rules. \
Where one no longer fits the current task or code, trust what you observe now, \
and fix or delete the memory with `ralph tools memory delete <mem-id>`.\n";

/// Result of processing events from JSONL.
#[derive(Debug, Clone)]
pub struct ProcessedEvents {
    /// Whether any valid events were found and published.
    pub had_events: bool,
    /// Whether any published events matched the semantic `plan.*` topic family.
    pub had_plan_events: bool,
    /// Structured context for the first processed `human.interact` event,
    /// including the question payload and post-dispatch outcome metadata.
    pub human_interact_context: Option<Value>,
    /// Whether any events lacked specific hat subscribers (orphans handled by Ralph).
    pub has_orphans: bool,
    /// Whether the completion or cancellation promise was read. Ralph acts on
    /// these instead of publishing them, so `had_events` does not count them.
    pub had_promise_events: bool,
}

/// Result of processing events from JSONL with wave events partitioned out.
#[derive(Debug)]
pub struct ProcessedEventsWithWaves {
    /// Normal event processing results.
    pub processed: ProcessedEvents,
    /// Wave events extracted before normal processing (have wave_id set).
    pub wave_events: Vec<crate::event_reader::Event>,
}

/// Durable subset of loop runtime state restored by `ralph run --continue`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PersistedLoopState {
    pub iteration: u32,
    pub total_cost_usd: f64,
    pub last_hat: Option<String>,
    #[serde(default)]
    pub peak_input_tokens: u64,
    #[serde(default)]
    pub last_input_tokens: Option<u64>,
    #[serde(default)]
    pub hat_peak_input_tokens: HashMap<String, u64>,
    /// Script hat runs so far; `iteration - script_runs` is the model
    /// iteration count that `max_iterations` bounds.
    #[serde(default)]
    pub script_runs: u32,
    /// Consecutive iterations stopped by the native engine stall detector.
    #[serde(default)]
    pub consecutive_stalls: u32,
    /// Trigger summary from the most recent stall, if any.
    #[serde(default)]
    pub last_stall_reason: Option<String>,
    /// Cumulative effective tokens across sequential and parallel workers.
    #[serde(default)]
    pub cumulative_tokens: u64,
    /// Per-hat cumulative effective tokens.
    #[serde(default)]
    pub hat_tokens: HashMap<String, u64>,
}

/// Dispatch payload for one hat in a heterogeneous parallel stage batch
/// (`event_loop.swarm.allow_parallel_hats: true`).
#[derive(Debug, Clone)]
pub struct ParallelHatDispatch {
    /// Hat identifier.
    pub hat_id: HatId,
    /// Hat configuration snapshot.
    pub hat_config: crate::config::HatConfig,
    /// Isolated prompt built for this hat alone.
    pub prompt: String,
    /// Events consumed to trigger this hat in the batch.
    pub trigger_events: Vec<Event>,
}

/// Reason the event loop terminated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminationReason {
    /// Completion promise was detected in output.
    CompletionPromise,
    /// Maximum iterations reached.
    MaxIterations,
    /// Maximum script hat runs reached.
    MaxScriptRuns,
    /// Maximum runtime exceeded.
    MaxRuntime,
    /// Maximum cost exceeded.
    MaxCost,
    /// Maximum effective token budget exceeded (`event_loop.swarm.max_tokens`).
    MaxTokens,
    /// Too many consecutive failures.
    ConsecutiveFailures,
    /// Loop thrashing detected (repeated blocked events).
    LoopThrashing,
    /// Stale loop detected (same topic emitted 3+ times consecutively).
    LoopStale,
    /// Native engine stall detector halted consecutive no-progress iterations.
    LoopStalled,
    /// Too many consecutive malformed JSONL lines in events file.
    ValidationFailure,
    /// Manually stopped.
    Stopped,
    /// Interrupted by signal (SIGINT/SIGTERM).
    Interrupted,
    /// Restart requested via Telegram `/restart` command.
    RestartRequested,
    /// Workspace directory (worktree) was removed externally.
    WorkspaceGone,
    /// Loop was cancelled gracefully via loop.cancel event (human rejection, timeout).
    Cancelled,
}

impl TerminationReason {
    /// Returns the exit code for this termination reason per spec.
    ///
    /// Per spec "Loop Termination" section:
    /// - 0: Completion promise detected (success)
    /// - 1: Consecutive failures or unrecoverable error (failure)
    /// - 2: Max iterations, max runtime, or max cost exceeded (limit)
    /// - 130: User interrupt (SIGINT = 128 + 2)
    pub fn exit_code(&self) -> i32 {
        match self {
            TerminationReason::CompletionPromise => 0,
            TerminationReason::ConsecutiveFailures
            | TerminationReason::LoopThrashing
            | TerminationReason::LoopStale
            | TerminationReason::LoopStalled
            | TerminationReason::ValidationFailure
            | TerminationReason::Stopped
            | TerminationReason::WorkspaceGone => 1,
            TerminationReason::MaxIterations
            | TerminationReason::MaxScriptRuns
            | TerminationReason::MaxRuntime
            | TerminationReason::MaxCost
            | TerminationReason::MaxTokens => 2,
            TerminationReason::Interrupted => 130,
            // Restart uses exit code 3 to signal the caller to exec-replace
            TerminationReason::RestartRequested => 3,
            // Cancelled is a clean exit (0) — the loop stopped intentionally
            TerminationReason::Cancelled => 0,
        }
    }

    /// Returns the reason string for use in loop.terminate event payload.
    ///
    /// Per spec event payload format:
    /// `completed | max_iterations | max_runtime | consecutive_failures | interrupted | error`
    pub fn as_str(&self) -> &'static str {
        match self {
            TerminationReason::CompletionPromise => "completed",
            TerminationReason::MaxIterations => "max_iterations",
            TerminationReason::MaxScriptRuns => "max_script_runs",
            TerminationReason::MaxRuntime => "max_runtime",
            TerminationReason::MaxCost => "max_cost",
            TerminationReason::MaxTokens => "max_tokens",
            TerminationReason::ConsecutiveFailures => "consecutive_failures",
            TerminationReason::LoopThrashing => "loop_thrashing",
            TerminationReason::LoopStale => "loop_stale",
            TerminationReason::LoopStalled => "loop_stalled",
            TerminationReason::ValidationFailure => "validation_failure",
            TerminationReason::Stopped => "stopped",
            TerminationReason::Interrupted => "interrupted",
            TerminationReason::RestartRequested => "restart_requested",
            TerminationReason::WorkspaceGone => "workspace_gone",
            TerminationReason::Cancelled => "cancelled",
        }
    }

    /// Returns true if this is a successful completion (not an error or limit).
    pub fn is_success(&self) -> bool {
        matches!(self, TerminationReason::CompletionPromise)
    }
}

/// Optional run-local verification after configured project gates. The hat
/// comes from dispatch, never from the event payload.
pub trait ReviewGate: Send + Sync {
    fn observe(&mut self, hat: &str, topic: &str, payload: &str) -> Result<(), Box<Event>>;
    fn finish(&mut self, hat: &str) -> Result<(), Box<Event>>;
}

/// The main event loop orchestrator.
pub struct EventLoop {
    config: RalphConfig,
    registry: HatRegistry,
    bus: EventBus,
    state: LoopState,
    instruction_builder: InstructionBuilder,
    ralph: HatlessRalph,
    /// Cached human guidance messages that should persist across iterations.
    robot_guidance: Vec<String>,
    /// Event reader for consuming events from JSONL file.
    /// Made pub(crate) to allow tests to override the path.
    pub(crate) event_reader: EventReader,
    diagnostics: DiagnosticsCollector,
    /// Loop context for path resolution (None for legacy single-loop mode).
    loop_context: Option<LoopContext>,
    /// Skill registry for the current loop.
    skill_registry: SkillRegistry,
    /// Robot service for human-in-the-loop communication.
    /// Injected externally when `human.enabled` is true and this is the primary loop.
    robot_service: Option<Box<dyn RobotService>>,
    /// Runs gate `command` requirements.
    gate_runner: Box<dyn crate::gates::GateCommandRunner + Send + Sync>,
    /// HEAD recorded at iteration start; `None` until an iteration records
    /// it, or when no gate checks `new` commits.
    iteration_start_head: Option<crate::gates::StartHead>,
    /// Gate outcome of completion promises emitted this iteration.
    completion_gate: CompletionGate,
    review: Option<Box<dyn ReviewGate>>,
    /// One-shot feedback line injected into the next prompt after a stall recovery.
    pending_stall_feedback: Option<String>,
}

impl EventLoop {
    pub fn set_review_gate(&mut self, gate: impl ReviewGate + 'static) {
        self.review = Some(Box::new(gate));
    }

    /// Creates a new event loop from configuration.
    pub fn new(config: RalphConfig) -> Self {
        Self::build(config, None, None)
    }

    /// Creates a new event loop with a loop context for path resolution.
    ///
    /// The loop context determines where events, tasks, and other state files
    /// are located. Use this for multi-loop scenarios where each loop runs
    /// in an isolated workspace (git worktree).
    pub fn with_context(config: RalphConfig, context: LoopContext) -> Self {
        Self::build(config, Some(context), None)
    }

    /// Creates a new event loop with explicit loop context and diagnostics.
    pub fn with_context_and_diagnostics(
        config: RalphConfig,
        context: LoopContext,
        diagnostics: DiagnosticsCollector,
    ) -> Self {
        Self::build(config, Some(context), Some(diagnostics))
    }

    /// Creates a new event loop with explicit diagnostics collector (for testing).
    pub fn with_diagnostics(config: RalphConfig, diagnostics: DiagnosticsCollector) -> Self {
        Self::build(config, None, Some(diagnostics))
    }

    fn build(
        mut config: RalphConfig,
        loop_context: Option<LoopContext>,
        diagnostics: Option<DiagnosticsCollector>,
    ) -> Self {
        let workspace = loop_context
            .as_ref()
            .map_or(Path::new("."), LoopContext::workspace);
        let diagnostics = diagnostics.unwrap_or_else(|| {
            DiagnosticsCollector::new(workspace).unwrap_or_else(|e| {
                debug!(
                    "Failed to initialize diagnostics: {}, using disabled collector",
                    e
                );
                DiagnosticsCollector::disabled()
            })
        });

        // Solo mode safety guard: force scratchpad enabled when no hats defined
        if config.hats.is_empty() && !config.core.scratchpad.enabled {
            warn!(
                "core.scratchpad.enabled is false but no hats are defined. \
                 Scratchpad is the only continuity mechanism in solo mode — forcing enabled."
            );
            config.core.scratchpad.enabled = true;
        }

        let registry = HatRegistry::from_config(&config);
        let instruction_builder =
            InstructionBuilder::with_events(config.core.clone(), config.events.clone());

        let mut bus = EventBus::new();

        // Custom subscriptions take priority. Ralph catches orphaned events.
        for hat in registry.all() {
            bus.register(hat.clone());
        }
        bus.register(Hat::new("ralph", "Ralph").subscribe("*"));

        if registry.is_empty() {
            debug!("Solo mode: Ralph is the only coordinator");
        } else {
            debug!(
                "Multi-hat mode: {} custom hats + Ralph as fallback",
                registry.len()
            );
        }

        let backend = Some(config.cli.backend.as_str());
        let mut skill_registry = if config.skills.enabled {
            SkillRegistry::from_config(&config.skills, workspace, backend).unwrap_or_else(|e| {
                warn!(
                    "Failed to build skill registry: {}, using empty registry",
                    e
                );
                SkillRegistry::new(backend)
            })
        } else {
            SkillRegistry::new(backend)
        };

        // Remove task/memory skills from the index when their config is disabled
        if !config.tasks.enabled {
            skill_registry.remove("ralph-tools-tasks");
        }
        if !config.memories.enabled {
            skill_registry.remove("ralph-tools-memories");
        }

        let skill_index = if config.skills.enabled {
            skill_registry.build_index(None)
        } else {
            String::new()
        };

        // When memories are enabled, add tasks CLI instructions alongside scratchpad
        let ralph = HatlessRalph::new(
            config.event_loop.completion_promise.clone(),
            config.core.clone(),
            &registry,
            config.event_loop.starting_event.clone(),
        )
        .with_memories_enabled(config.memories.enabled)
        .with_skill_index(skill_index)
        .with_coordinator_fragments(
            config
                .coordinator_fragments()
                .into_iter()
                .map(str::to_owned)
                .collect(),
        );

        // Without an explicit context the configured marker is used verbatim,
        // including its relative path for in-place runs.
        let events_path = match &loop_context {
            Some(ctx) => ctx.current_events_path(),
            None => std::fs::read_to_string(".ralph/current-events")
                .map(|path| PathBuf::from(path.trim()))
                .unwrap_or_else(|_| crate::event_logger::EventLogger::DEFAULT_PATH.into()),
        };

        Self {
            config,
            registry,
            bus,
            state: LoopState::new(),
            instruction_builder,
            ralph,
            robot_guidance: Vec::new(),
            event_reader: EventReader::new(events_path),
            diagnostics,
            loop_context,
            skill_registry,
            robot_service: None,
            gate_runner: Box::new(crate::gates::HookGateCommandRunner::new()),
            iteration_start_head: None,
            completion_gate: CompletionGate::NotGated,
            review: None,
            pending_stall_feedback: None,
        }
    }

    /// Injects a robot service for human-in-the-loop communication.
    ///
    /// Call this after construction to enable `human.interact` event handling,
    /// periodic check-ins, and question/response flow. The service is typically
    /// created by the CLI layer (e.g., `TelegramService`) and injected here,
    /// keeping the core event loop decoupled from any specific communication
    /// platform.
    pub fn set_robot_service(&mut self, service: Box<dyn RobotService>) {
        self.robot_service = Some(service);
    }

    /// Returns the loop context, if one was provided.
    pub fn loop_context(&self) -> Option<&LoopContext> {
        self.loop_context.as_ref()
    }

    /// Returns the tasks path based on loop context or default.
    fn tasks_path(&self) -> PathBuf {
        self.loop_context
            .as_ref()
            .map(|ctx| ctx.tasks_path())
            .unwrap_or_else(|| PathBuf::from(".ralph/agent/tasks.jsonl"))
    }

    /// Returns the scratchpad path based on loop context and active scratchpad config.
    ///
    /// When a per-hat scratchpad override is active (path differs from global default),
    /// the custom path is resolved relative to the loop context workspace for worktree
    /// isolation. When using the default/global path, loop context's standard resolution
    /// applies.
    fn scratchpad_path(&self) -> PathBuf {
        let active_path = &self.ralph.active_scratchpad().path;

        match self.loop_context.as_ref() {
            Some(ctx) => ctx.resolve_scratchpad_path(active_path),
            None => PathBuf::from(active_path),
        }
    }

    /// Returns the global scratchpad path (ignoring per-hat overrides).
    /// Used for guidance persistence which is cross-hat state.
    fn global_scratchpad_path(&self) -> PathBuf {
        let configured = &self.config.core.scratchpad.path;
        match self.loop_context.as_ref() {
            Some(ctx) => ctx.resolve_scratchpad_path(configured),
            None => PathBuf::from(configured),
        }
    }

    /// Returns the current loop state.
    pub fn state(&self) -> &LoopState {
        &self.state
    }

    /// Reclassifies the current iteration as successful when durable success
    /// evidence becomes available after `process_output`.
    ///
    /// Some executors can only determine transport-level failure before the
    /// caller has had a chance to validate events written to JSONL.
    pub fn reconcile_iteration_success(&mut self) {
        self.state.consecutive_failures = 0;
    }

    /// Record this iteration's context-token usage for `hat`.
    ///
    /// Passthrough to `LoopState::record_iteration_tokens` — preserves the
    /// `record_event` encapsulation precedent (callers don't need `&mut LoopState`).
    pub fn record_iteration_tokens(&mut self, hat: &HatId, tokens: u64) {
        self.state.record_iteration_tokens(hat, tokens);
    }

    /// Writes an iteration's duration and token counts to the diagnostics
    /// session's `performance.jsonl`. No-op unless diagnostics are enabled.
    pub fn log_iteration_performance(
        &self,
        iteration: u32,
        hat: &HatId,
        duration_ms: u64,
        input_tokens: u64,
        output_tokens: u64,
    ) {
        use crate::diagnostics::PerformanceMetric;

        self.diagnostics.log_performance(
            iteration,
            hat.as_str(),
            PerformanceMetric::IterationDuration { duration_ms },
        );
        self.diagnostics.log_performance(
            iteration,
            hat.as_str(),
            PerformanceMetric::TokenCount {
                input: usize::try_from(input_tokens).unwrap_or(usize::MAX),
                output: usize::try_from(output_tokens).unwrap_or(usize::MAX),
            },
        );
    }

    /// Returns the path used for durable `--continue` loop state.
    pub fn loop_state_path(&self) -> PathBuf {
        self.loop_context
            .as_ref()
            .map(|ctx| ctx.ralph_dir().join("api/loop-state.json"))
            .unwrap_or_else(|| PathBuf::from(".ralph/api/loop-state.json"))
    }

    /// Serializes the durable subset of runtime state.
    pub fn persisted_loop_state(&self) -> PersistedLoopState {
        PersistedLoopState {
            iteration: self.state.iteration,
            total_cost_usd: self.state.cumulative_cost,
            last_hat: self
                .state
                .last_hat
                .as_ref()
                .map(|hat| hat.as_str().to_string()),
            peak_input_tokens: self.state.peak_input_tokens,
            last_input_tokens: self.state.last_input_tokens,
            hat_peak_input_tokens: self
                .state
                .hat_peak_input_tokens
                .iter()
                .map(|(hat, tokens)| (hat.as_str().to_string(), *tokens))
                .collect(),
            script_runs: self.state.script_runs,
            consecutive_stalls: self.state.consecutive_stalls,
            last_stall_reason: self.state.last_stall_reason.clone(),
            cumulative_tokens: self.state.cumulative_tokens,
            hat_tokens: self
                .state
                .hat_tokens
                .iter()
                .map(|(hat, tokens)| (hat.as_str().to_string(), *tokens))
                .collect(),
        }
    }

    /// Restores persisted `--continue` state from disk if present.
    pub fn restore_loop_state(&mut self, path: &std::path::Path) -> std::io::Result<()> {
        if !path.exists() {
            return Ok(());
        }

        let raw = std::fs::read_to_string(path)?;
        let persisted: PersistedLoopState = serde_json::from_str(&raw).map_err(|error| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, error.to_string())
        })?;
        self.state.iteration = persisted.iteration;
        self.state.cumulative_cost = persisted.total_cost_usd;
        self.state.last_hat = persisted.last_hat.map(HatId::new);
        self.state.peak_input_tokens = persisted.peak_input_tokens;
        self.state.last_input_tokens = persisted.last_input_tokens;
        self.state.hat_peak_input_tokens = persisted
            .hat_peak_input_tokens
            .into_iter()
            .map(|(hat, tokens)| (HatId::new(hat), tokens))
            .collect();
        self.state.script_runs = persisted.script_runs;
        self.state.consecutive_stalls = persisted.consecutive_stalls;
        self.state.last_stall_reason = persisted.last_stall_reason;
        self.state.cumulative_tokens = persisted.cumulative_tokens;
        self.state.hat_tokens = persisted
            .hat_tokens
            .into_iter()
            .map(|(hat, tokens)| (HatId::new(hat), tokens))
            .collect();
        Ok(())
    }

    /// Saves persisted `--continue` state to disk.
    pub fn save_loop_state(&self, path: &std::path::Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let payload = serde_json::to_string_pretty(&self.persisted_loop_state())?;
        std::fs::write(path, payload)
    }

    /// Removes stale persisted loop state for a fresh run.
    pub fn clear_loop_state(path: &std::path::Path) -> std::io::Result<()> {
        match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Resets the stale-loop topic counter.
    ///
    /// Call after processing wave results — multiple events with the same topic
    /// (e.g. `review.done` from parallel workers) are expected and should not
    /// trigger the stale loop detector.
    pub fn reset_stale_topic_counter(&mut self) {
        self.state.consecutive_same_signature = 0;
        self.state.last_emitted_signature = None;
    }

    /// Returns the configuration.
    pub fn config(&self) -> &RalphConfig {
        &self.config
    }

    /// Returns the hat registry.
    pub fn registry(&self) -> &HatRegistry {
        &self.registry
    }

    /// Records hook telemetry for diagnostics.
    pub fn log_hook_run_telemetry(&self, entry: crate::diagnostics::HookRunTelemetryEntry) {
        self.diagnostics.log_hook_run(entry);
    }

    /// Logs the full prompt for an iteration to the diagnostics session.
    pub fn log_prompt(&self, iteration: u32, hat: &str, prompt: &str) {
        let scratchpad = self.ralph.active_scratchpad();
        let context_header = if scratchpad.enabled {
            format!("Scratchpad: enabled ({})", scratchpad.path)
        } else {
            "Scratchpad: disabled (fresh context)".to_string()
        };
        let entry = format!("{context_header}\n\n{prompt}");
        self.diagnostics.log_prompt(iteration, hat, &entry);
    }

    /// Publishes `<hat>.timeout` after a sequential hat activation hits its
    /// wall-clock timeout and its output/unread events have been discarded.
    pub fn publish_hat_timeout(
        &mut self,
        hat_id: &HatId,
        timeout_secs: u64,
        discarded_events: usize,
    ) -> Event {
        let mut payload = format!(
            "Hat '{}' timed out after {}s; output discarded.",
            hat_id.as_str(),
            timeout_secs
        );
        if discarded_events > 0 {
            payload.push_str(&format!(" ({discarded_events} emitted event(s) discarded)"));
        }
        let topic = format!("{}.timeout", hat_id.as_str());
        warn!(
            hat = %hat_id.as_str(),
            timeout_secs,
            discarded_events,
            "Sequential hat timed out; publishing {topic}"
        );
        let event = Event::new(topic, payload).with_source(hat_id.clone());
        self.state.record_event(&event);
        self.bus.publish(event.clone());
        event
    }

    /// Processes a stalled iteration halted by the native engine stall detector.
    ///
    /// Counts the iteration, increments `consecutive_stalls`, records the
    /// trigger summary, and avoids incrementing `consecutive_failures` so a
    /// single stall always gets its configured recovery attempt before
    /// `TerminationReason::LoopStalled` fires (unless a hard budget limit is hit).
    pub fn process_stalled_output(
        &mut self,
        hat_id: &HatId,
        reason: &str,
    ) -> Option<TerminationReason> {
        self.state.iteration += 1;
        if self.state.script_iteration {
            self.state.script_runs += 1;
        }
        self.state.last_hat = Some(hat_id.clone());
        self.state.consecutive_stalls = self.state.consecutive_stalls.saturating_add(1);
        self.state.last_stall_reason = Some(reason.to_string());

        self.diagnostics.log_orchestration(
            self.state.iteration,
            "loop",
            crate::diagnostics::OrchestrationEvent::IterationStarted,
        );
        self.diagnostics.log_orchestration(
            self.state.iteration,
            "loop",
            crate::diagnostics::OrchestrationEvent::HatSelected {
                hat: hat_id.to_string(),
                reason: "process_stalled_output".to_string(),
            },
        );

        self.check_termination()
    }

    /// Publishes recovery routing after the native engine stall detector halts
    /// an iteration and unread partial events have been discarded.
    ///
    /// - If a hat subscribes to `<hat>.stalled`, publishes `<hat>.stalled` with
    ///   a concise structured JSON payload.
    /// - Otherwise publishes `task.resume` targeted back to `hat_id` (in
    ///   multi-hat mode) or to Ralph (in solo/default mode).
    /// - Always queues a one-line `[Engine stall detector]` feedback note for
    ///   injection into the next prompt.
    pub fn publish_hat_stalled(
        &mut self,
        hat_id: &HatId,
        reason: &str,
        discarded_events: usize,
    ) -> Event {
        let feedback = format!(
            "[Engine stall detector] Previous iteration stopped ({reason}). \
             Change approach — do not repeat the same read/tool call — or emit loop.cancel if blocked."
        );
        self.pending_stall_feedback = Some(feedback);

        let stalled_topic = format!("{}.stalled", hat_id.as_str());
        let event = if self.registry.has_subscriber(&stalled_topic) {
            let payload = serde_json::json!({
                "hat": hat_id.as_str(),
                "reason": reason,
                "discarded_events": discarded_events,
                "consecutive_stalls": self.state.consecutive_stalls,
            })
            .to_string();
            warn!(
                hat = %hat_id.as_str(),
                reason,
                discarded_events,
                consecutive_stalls = self.state.consecutive_stalls,
                "Engine stall detector halted iteration; publishing {stalled_topic}"
            );
            Event::new(stalled_topic, payload).with_source(hat_id.clone())
        } else if !self.registry.is_empty()
            && hat_id.as_str() != "ralph"
            && self.registry.get(hat_id).is_some()
        {
            warn!(
                hat = %hat_id.as_str(),
                reason,
                discarded_events,
                consecutive_stalls = self.state.consecutive_stalls,
                "Engine stall detector halted iteration; re-triggering hat via task.resume"
            );
            Event::new(
                "task.resume",
                "Previous iteration stalled; see engine stall detector feedback.",
            )
            .with_target(hat_id.clone())
        } else {
            warn!(
                hat = %hat_id.as_str(),
                reason,
                discarded_events,
                consecutive_stalls = self.state.consecutive_stalls,
                "Engine stall detector halted iteration; scheduling recovery via task.resume"
            );
            Event::new(
                "task.resume",
                "Previous iteration stalled; see engine stall detector feedback.",
            )
        };

        self.state.record_event(&event);
        self.bus.publish(event.clone());
        event
    }

    fn apply_stall_feedback(&mut self, prompt: String) -> String {
        match self.pending_stall_feedback.take() {
            Some(note) => format!("{note}\n\n{prompt}"),
            None => prompt,
        }
    }

    /// Gets the backend configuration for a hat.
    ///
    /// If the hat has a backend configured, returns that.
    /// Otherwise, returns None (caller should use global backend).
    pub fn get_hat_backend(&self, hat_id: &HatId) -> Option<&HatBackend> {
        self.registry
            .get_config(hat_id)
            .and_then(|config| config.backend.as_ref())
    }

    /// Adds an observer that receives all published events.
    ///
    /// Multiple observers can be added (e.g., session recorder + TUI).
    /// Each observer is called before events are routed to subscribers.
    pub fn add_observer<F>(&mut self, observer: F)
    where
        F: Fn(&Event) + Send + 'static,
    {
        self.bus.add_observer(observer);
    }

    /// Sets a single observer, clearing any existing observers.
    ///
    /// Prefer `add_observer` when multiple observers are needed.
    #[deprecated(since = "2.0.0", note = "Use add_observer instead")]
    pub fn set_observer<F>(&mut self, observer: F)
    where
        F: Fn(&Event) + Send + 'static,
    {
        #[allow(deprecated)]
        self.bus.set_observer(observer);
    }

    /// Checks if any termination condition is met.
    pub fn check_termination(&self) -> Option<TerminationReason> {
        let cfg = &self.config.event_loop;

        // Script runs get iteration numbers but don't spend the model budget.
        if self.state.model_iterations() >= cfg.max_iterations {
            return Some(TerminationReason::MaxIterations);
        }

        if self.state.script_runs >= cfg.max_script_runs {
            return Some(TerminationReason::MaxScriptRuns);
        }

        if self.state.elapsed().as_secs() >= cfg.max_runtime_seconds {
            return Some(TerminationReason::MaxRuntime);
        }

        if let Some(max_cost) = cfg.max_cost_usd
            && self.state.cumulative_cost >= max_cost
        {
            return Some(TerminationReason::MaxCost);
        }

        if let Some(max_tokens) = cfg.swarm.max_tokens
            && self.state.cumulative_tokens >= max_tokens
        {
            return Some(TerminationReason::MaxTokens);
        }

        if cfg.stall_detection.enabled
            && self.state.consecutive_stalls >= cfg.stall_detection.max_stalls.max(1)
        {
            warn!(
                consecutive_stalls = self.state.consecutive_stalls,
                max_stalls = cfg.stall_detection.max_stalls.max(1),
                reason = self.state.last_stall_reason.as_deref().unwrap_or("unknown"),
                "Loop stalled across consecutive iterations"
            );
            return Some(TerminationReason::LoopStalled);
        }

        if self.state.consecutive_failures >= cfg.max_consecutive_failures {
            return Some(TerminationReason::ConsecutiveFailures);
        }

        // Check for loop thrashing: planner keeps dispatching abandoned tasks
        if self.state.abandoned_task_redispatches >= 3 {
            return Some(TerminationReason::LoopThrashing);
        }

        // Check for validation failures: too many consecutive malformed JSONL lines
        if self.state.consecutive_malformed_events >= 3 {
            return Some(TerminationReason::ValidationFailure);
        }

        // Check for stale loop: same event signature emitted 3+ times in a row
        if self.state.consecutive_same_signature >= 3 {
            let topic = self
                .state
                .last_emitted_signature
                .as_ref()
                .map(|signature| signature.topic.as_str())
                .unwrap_or("?");
            warn!(
                topic,
                count = self.state.consecutive_same_signature,
                "Stale loop detected: same event signature emitted consecutively"
            );
            return Some(TerminationReason::LoopStale);
        }

        // Check for stop signal from Telegram /stop or CLI stop-requested
        let stop_path =
            std::path::Path::new(&self.config.core.workspace_root).join(".ralph/stop-requested");
        if stop_path.exists() {
            let _ = std::fs::remove_file(&stop_path);
            return Some(TerminationReason::Stopped);
        }

        // Check for restart signal from Telegram /restart command
        let restart_path =
            std::path::Path::new(&self.config.core.workspace_root).join(".ralph/restart-requested");
        if restart_path.exists() {
            return Some(TerminationReason::RestartRequested);
        }

        // Check if workspace directory has been removed (zombie worktree detection)
        if !std::path::Path::new(&self.config.core.workspace_root).is_dir() {
            return Some(TerminationReason::WorkspaceGone);
        }

        None
    }

    /// Check if a loop.cancel event was detected.
    ///
    /// Unlike check_completion_event(), this does NOT validate required_events.
    /// Cancellation is an explicit abort — it doesn't need the workflow to be complete.
    pub fn check_cancellation_event(&mut self) -> Option<TerminationReason> {
        if !self.state.cancellation_requested {
            return None;
        }
        self.state.cancellation_requested = false;
        info!("Loop cancelled gracefully via loop.cancel event");

        self.diagnostics.log_orchestration(
            self.state.iteration,
            "loop",
            crate::diagnostics::OrchestrationEvent::LoopTerminated {
                reason: "cancelled".to_string(),
            },
        );

        Some(TerminationReason::Cancelled)
    }

    /// Request completion from the text fallback path.
    ///
    /// When a backend outputs a completion promise as plain text (without
    /// using `ralph emit`), this sets `completion_requested = true` so that
    /// `check_completion_event()` can apply all safety checks (persistent mode,
    /// required events, runtime tasks) before terminating.
    ///
    /// A gated completion promise is checked first; when the gate fails,
    /// completion is not requested.
    pub fn request_completion_from_text_fallback(&mut self) {
        if !self.completion_text_passes_gate() {
            warn!("Completion promise in output text rejected by its gate");
            return;
        }
        self.state.completion_requested = true;
        info!("Completion requested via text fallback (output contained completion promise)");
    }

    /// Checks if a completion event was received and returns termination reason.
    ///
    /// Completion is accepted via JSONL events (e.g., `ralph emit`) or via
    /// [`request_completion_from_text_fallback`].
    pub fn check_completion_event(&mut self) -> Option<TerminationReason> {
        if !self.state.completion_requested {
            return None;
        }

        // Event chain validation: check required events were seen
        let required = &self.config.event_loop.required_events;
        if !required.is_empty() {
            let missing = self.state.missing_required_events(required);
            if !missing.is_empty() {
                warn!(
                    missing = ?missing,
                    "Rejecting LOOP_COMPLETE: required events not seen during loop lifetime"
                );
                self.state.completion_requested = false;

                // Inject task.resume so the loop continues
                let resume_payload = format!(
                    "LOOP_COMPLETE rejected: missing required events: {:?}. \
                     The agent must complete all workflow phases before emitting LOOP_COMPLETE. \
                     Use loop.cancel to abort the workflow instead.",
                    missing
                );
                self.bus.publish(Event::new("task.resume", resume_payload));
                return None;
            }
        }

        if !self.state.unacknowledged_guidance.is_empty() {
            let guidance_count = self.state.unacknowledged_guidance.len();
            warn!(
                guidance_count,
                "Rejecting LOOP_COMPLETE: human.guidance is unacknowledged"
            );
            self.state.completion_requested = false;
            self.bus.publish(Event::new(
                "task.resume",
                format!(
                    "Completion rejected: {guidance_count} human.guidance message(s) remain unacknowledged. Address the guidance, then emit human.guidance.ack with a summary before emitting the completion promise."
                ),
            ));
            return None;
        }

        self.state.completion_requested = false;

        // In persistent mode, suppress completion and keep the loop alive
        if self.config.event_loop.persistent {
            info!("Completion event suppressed - persistent mode active, loop staying alive");

            self.diagnostics.log_orchestration(
                self.state.iteration,
                "loop",
                crate::diagnostics::OrchestrationEvent::LoopTerminated {
                    reason: "completion_event_suppressed_persistent".to_string(),
                },
            );

            // Inject a task.resume event so the loop continues with an idle prompt
            let resume_event = Event::new(
                "task.resume",
                "Persistent mode: loop staying alive after completion signal. \
                 Check for new tasks or await human guidance.",
            );
            self.bus.publish(resume_event);

            return None;
        }

        // Runtime tasks are the canonical queue when memories/tasks mode is enabled.
        if self.config.memories.enabled {
            if let Ok(false) = self.verify_tasks_complete() {
                let open_tasks = self.get_open_task_list();
                warn!(
                    open_tasks = ?open_tasks,
                    "Rejecting completion event with {} open task(s)",
                    open_tasks.len()
                );
                self.bus.publish(Event::new(
                    "task.resume",
                    format!(
                        "Completion rejected: runtime tasks remain open: {:?}. Close, fail, or reopen outstanding tasks before emitting the completion promise.",
                        open_tasks
                    ),
                ));
                return None;
            }
        } else if let Ok(false) = self.verify_scratchpad_complete() {
            warn!("Completion event with pending scratchpad tasks - trusting agent decision");
        }

        if let Some(review) = &mut self.review {
            let hat = self
                .state
                .last_active_hat_ids
                .first()
                .map_or("", HatId::as_str);
            if let Err(rejected) = review.finish(hat) {
                self.bus.publish(*rejected);
                return None;
            }
        }
        info!("Completion event detected - terminating");

        // Log loop terminated
        self.diagnostics.log_orchestration(
            self.state.iteration,
            "loop",
            crate::diagnostics::OrchestrationEvent::LoopTerminated {
                reason: "completion_event".to_string(),
            },
        );

        Some(TerminationReason::CompletionPromise)
    }

    /// Initializes the loop by publishing the start event.
    pub fn initialize(&mut self, prompt_content: &str) {
        // Use configured starting_event or default to task.start for backward compatibility
        let topic = self
            .config
            .event_loop
            .starting_event
            .clone()
            .unwrap_or_else(|| "task.start".to_string());
        self.initialize_with_topic(&topic, prompt_content);
    }

    /// Initializes the loop for resume mode by publishing task.resume.
    ///
    /// Per spec: "User can run `ralph resume` to restart reading existing scratchpad."
    /// The planner should read the existing scratchpad rather than doing fresh gap analysis.
    pub fn initialize_resume(&mut self, prompt_content: &str) {
        // Resume always uses task.resume regardless of starting_event config
        self.initialize_with_topic("task.resume", prompt_content);
    }

    /// Common initialization logic with configurable topic.
    fn initialize_with_topic(&mut self, topic: &str, prompt_content: &str) {
        // Store the objective so it persists across all iterations.
        // After iteration 1, bus.take_pending() consumes the start event,
        // so without this the objective would be invisible to later hats.
        self.ralph.set_objective(prompt_content.to_string());

        let start_event = Event::new(topic, prompt_content);
        self.bus.publish(start_event);
        debug!(topic = topic, "Published {} event", topic);
    }

    /// Returns true if all `requires_seen` topics for `hat_id` have been observed.
    fn hat_barrier_satisfied(&self, hat_id: &HatId) -> bool {
        let Some(cfg) = self.registry.get_config(hat_id) else {
            return true;
        };
        cfg.requires_seen
            .iter()
            .all(|topic| self.state.seen_topics.contains(topic))
    }

    /// Returns the first hat with pending events whose `requires_seen` barrier
    /// is satisfied.
    fn unblocked_pending_hat(&self) -> Option<&HatId> {
        self.bus.hat_ids().find(|id| {
            self.bus
                .peek_pending(id)
                .is_some_and(|events| !events.is_empty())
                && self.hat_barrier_satisfied(id)
        })
    }

    /// Records effective tokens consumed by `hat` for Tier 1/2 budget enforcement.
    pub fn record_tokens(&mut self, hat: &HatId, tokens: u64) {
        self.state.record_tokens(hat, tokens);
    }

    /// True if `event_loop.swarm.max_tokens` is configured and reached.
    pub fn is_global_token_budget_exhausted(&self) -> bool {
        self.config
            .event_loop
            .swarm
            .max_tokens
            .is_some_and(|limit| self.state.cumulative_tokens >= limit)
    }

    /// True if `hats.<hat>.token_budget` is configured and reached.
    pub fn is_hat_token_budget_exhausted(&self, hat: &HatId) -> bool {
        self.registry
            .get_config(hat)
            .and_then(|cfg| cfg.token_budget)
            .is_some_and(|limit| self.state.tokens_for_hat(hat) >= limit)
    }

    /// Publishes an orchestrator-synthesized event onto the bus and marks it seen.
    pub fn publish_system_event(&mut self, topic: &str, payload: &str) {
        let event = Event::new(topic, payload);
        self.state.seen_topics.insert(topic.to_string());
        self.bus.publish(event);
    }

    /// When `event_loop.swarm.allow_parallel_hats: true` and `>= 2` distinct
    /// unblocked non-script hats have pending events with safe isolation (at
    /// most one non-`read_only`, non-`worktree` writer), drains those hats and
    /// returns isolated dispatch prompts so the runner can execute them
    /// concurrently under `max_parallel_workers`.
    pub fn take_parallel_hat_batch(&mut self) -> Option<Vec<ParallelHatDispatch>> {
        if !self.config.event_loop.swarm.allow_parallel_hats
            || self.registry.is_empty()
            || self.bus.has_human_pending()
        {
            return None;
        }

        let script_hat_ids = self.active_script_hat_ids();
        let mut candidate_ids: Vec<HatId> = self.bus.hat_ids().cloned().collect();
        candidate_ids.sort_by(|a, b| a.as_str().cmp(b.as_str()));

        let ready_ids: Vec<HatId> = candidate_ids
            .into_iter()
            .filter(|id| {
                !script_hat_ids.contains(id)
                    && self
                        .bus
                        .peek_pending(id)
                        .is_some_and(|events| !events.is_empty())
                    && self.hat_barrier_satisfied(id)
                    && self.registry.get_config(id).is_some_and(|c| !c.is_script())
            })
            .collect();

        if ready_ids.len() < 2 {
            return None;
        }

        // Enforce write-isolation invariant at dispatch time: at most one
        // shared-directory writer (non-ReadOnly, non-Worktree) may run in the batch.
        let mut shared_writers = 0usize;
        let mut selected_ids = Vec::new();
        for id in ready_ids {
            let Some(cfg) = self.registry.get_config(&id) else {
                continue;
            };
            let iso = cfg.effective_isolation();
            if iso != crate::config::IsolationMode::ReadOnly
                && iso != crate::config::IsolationMode::Worktree
            {
                if shared_writers >= 1 {
                    continue;
                }
                shared_writers += 1;
            }
            selected_ids.push(id);
        }

        if selected_ids.len() < 2 {
            return None;
        }

        // Begin a single gated iteration for the parallel batch.
        self.begin_gated_iteration();
        self.state.script_iteration = false;
        self.state.last_active_hat_ids = selected_ids.clone();

        let mut dispatches = Vec::new();
        let mut system_events = Vec::new();

        for id in selected_ids {
            let pending = self.bus.take_pending(&id);
            if pending.is_empty() {
                continue;
            }
            let (drop_pending, exhausted_event) = self.check_hat_exhaustion(&id, &pending);
            if drop_pending {
                if let Some(ev) = exhausted_event {
                    system_events.push(ev);
                }
                continue;
            }
            if self.is_hat_token_budget_exhausted(&id) {
                let topic = format!("{}.budget_exhausted", id.as_str());
                let payload = format!(
                    "Hat '{}' reached token_budget ({} tokens consumed)",
                    id.as_str(),
                    self.state.tokens_for_hat(&id)
                );
                system_events.push(Event::new(topic, payload));
                continue;
            }

            let Some(hat) = self.registry.get(&id).cloned() else {
                continue;
            };
            let Some(hat_config) = self.registry.get_config(&id).cloned() else {
                continue;
            };

            self.record_hat_activations(std::slice::from_ref(&id));
            let events_context = pending
                .iter()
                .map(|e| Self::format_event(e))
                .collect::<Vec<_>>()
                .join("\n");
            let resolved_scratchpad = ScratchpadConfig::resolve(
                hat_config.scratchpad.as_ref(),
                &self.config.core.scratchpad,
            );
            let prompt = self.apply_stall_feedback(self.instruction_builder.build_custom_hat(
                &hat,
                &events_context,
                &resolved_scratchpad,
            ));
            dispatches.push(ParallelHatDispatch {
                hat_id: id,
                hat_config,
                prompt,
                trigger_events: pending,
            });
        }

        for ev in system_events {
            self.state.seen_topics.insert(ev.topic.as_str().to_string());
            self.bus.publish(ev);
        }

        if dispatches.is_empty() {
            None
        } else {
            Some(dispatches)
        }
    }

    /// Gets the next hat to execute (if any have pending events).
    ///
    /// Per "Hatless Ralph" architecture: When custom hats are defined, Ralph is
    /// always the executor. Custom hats define topology (pub/sub contracts) that
    /// Ralph uses for coordination context, but Ralph handles all iterations.
    ///
    /// - Solo mode (no custom hats): Returns "ralph" if Ralph has pending events
    /// - Multi-hat mode (custom hats defined): Always returns "ralph" if ANY hat has pending events
    pub fn next_hat(&self) -> Option<&HatId> {
        let next = self.unblocked_pending_hat();

        // If no pending hat events but human interactions are pending, route to Ralph.
        if next.is_none() && self.bus.has_human_pending() {
            return self.bus.hat_ids().find(|id| id.as_str() == "ralph");
        }

        // If no pending events, return None
        next.as_ref()?;

        // In multi-hat mode, always route to Ralph (custom hats define topology only)
        // Ralph's prompt includes the ## HATS section for coordination awareness
        if self.registry.is_empty() {
            // Solo mode - return the next hat (which is "ralph")
            next
        } else {
            // Return "ralph" - the constant coordinator
            // Find ralph in the bus's registered hats
            self.bus.hat_ids().find(|id| id.as_str() == "ralph")
        }
    }

    /// Replays persisted events needed to resume an interrupted/parked loop.
    ///
    /// Resume has two separate needs:
    /// - all historical topics hydrate `seen_topics` so event-chain validation
    ///   knows what happened before the process restarted;
    /// - events appended after the last `loop.terminate` are republished to the
    ///   in-memory bus so watchdog/human resume events trigger hats naturally.
    ///
    /// Events at or before the last `loop.terminate` are state history only and
    /// must not be republished, otherwise `--continue` would rerun old work.
    pub fn replay_resume_events_from_jsonl(&mut self) -> std::io::Result<ProcessedEvents> {
        let path = self.event_reader.path().to_path_buf();
        let mut historical_reader = EventReader::new(&path);
        let result = historical_reader.read_new_events()?;

        for event in &result.events {
            self.state.seen_topics.insert(event.topic.clone());
        }

        let last_terminate_index = result
            .events
            .iter()
            .rposition(|event| event.topic == "loop.terminate");
        let last_terminate_line = if result.malformed.is_empty() {
            None
        } else {
            Self::last_terminate_line_number(&path)?
        };
        let replay_events = match last_terminate_index {
            Some(index) => result.events.into_iter().skip(index + 1).collect(),
            None => Vec::new(),
        };
        let replay_malformed = match last_terminate_line {
            Some(line_number) => result
                .malformed
                .into_iter()
                .filter(|malformed| malformed.line_number > line_number)
                .collect(),
            None => Vec::new(),
        };

        // Replayed events were never routed, so they are gated like new ones.
        let (processed, _) = self.process_parse_result(
            crate::event_reader::ParseResult {
                events: replay_events,
                malformed: replay_malformed,
            },
            Vec::new(),
            None,
        )?;

        if let Ok(metadata) = std::fs::metadata(&path) {
            self.event_reader.set_position(metadata.len());
        }

        Ok(processed)
    }

    fn last_terminate_line_number(path: &Path) -> std::io::Result<Option<u64>> {
        if !path.exists() {
            return Ok(None);
        }

        let file = std::fs::File::open(path)?;
        let reader = std::io::BufReader::new(file);
        let mut last_terminate = None;

        for (index, line) in reader.lines().enumerate() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            if let Ok(event) = serde_json::from_str::<crate::event_reader::Event>(&line)
                && event.topic == "loop.terminate"
            {
                last_terminate = Some(index as u64 + 1);
            }
        }

        Ok(last_terminate)
    }

    /// Advances the event reader to the current end of the events file.
    ///
    /// Call this after writing observability records (e.g. start event) to the
    /// events JSONL file so they are not re-read by `process_events_from_jsonl`.
    /// The start event is already published to the bus via `initialize()`, so
    /// re-reading it from the file would cause double-delivery.
    pub fn sync_event_reader_to_file_end(&mut self) {
        let path = self.event_reader.path();
        if let Ok(metadata) = std::fs::metadata(path) {
            self.event_reader.set_position(metadata.len());
        }
    }

    /// Checks if any hats have pending events.
    ///
    /// Use this after `process_output` to detect if the LLM failed to publish an event.
    /// If false after processing, the loop will terminate on the next iteration.
    pub fn has_pending_events(&self) -> bool {
        self.unblocked_pending_hat().is_some() || self.bus.has_human_pending()
    }

    /// Checks if any pending events are human-related (human.response, human.guidance).
    ///
    /// Used to skip cooldown delays when a human event is next, since we don't
    /// want to artificially delay the response to a human interaction.
    pub fn has_pending_human_events(&self) -> bool {
        self.bus.has_human_pending()
    }

    /// Injects `human.guidance` events directly into the in-memory bus.
    ///
    /// This is used for local TUI/RPC guidance so the next prompt boundary
    /// sees the message immediately without waiting for a JSONL reread.
    pub fn inject_human_guidance<I, S>(&mut self, messages: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        for message in messages {
            let event = Event::new("human.guidance", message.into());
            self.state.record_event(&event);
            self.bus.publish(event);
        }
    }

    /// Returns whether unread JSONL events include any semantic `plan.*` topics.
    ///
    /// This allows callers to dispatch `pre.plan.created` hooks before
    /// event publication handling without consuming unread events.
    pub fn has_pending_plan_events_in_jsonl(&self) -> std::io::Result<bool> {
        let result = self.event_reader.peek_new_events()?;
        Ok(result
            .events
            .iter()
            .any(|event| event.topic.starts_with("plan.")))
    }

    /// Returns structured context for the first unread `human.interact` event,
    /// if one is present in JSONL without consuming reader state.
    pub fn pending_human_interact_context_in_jsonl(&self) -> std::io::Result<Option<Value>> {
        let result = self.event_reader.peek_new_events()?;
        Ok(result
            .events
            .iter()
            .find(|event| event.topic == "human.interact")
            .map(|event| {
                Value::Object(Self::parse_human_interact_context(
                    event.payload.as_deref().unwrap_or_default(),
                ))
            }))
    }

    /// Gets the topics a hat is allowed to publish.
    ///
    /// Used to build retry prompts when the LLM forgets to publish an event.
    pub fn get_hat_publishes(&self, hat_id: &HatId) -> Vec<String> {
        self.registry
            .get(hat_id)
            .map(|hat| hat.publishes.iter().map(|t| t.to_string()).collect())
            .unwrap_or_default()
    }

    /// Injects a fallback event to recover from a stalled loop.
    ///
    /// When no hats have pending events (agent failed to publish), this method
    /// injects a `task.resume` event which Ralph will handle to attempt recovery.
    ///
    /// Returns true if a fallback event was injected, false if recovery is not possible.
    pub fn inject_fallback_event(&mut self) -> bool {
        // If a custom hat was last executing, target the fallback back to it
        // This preserves hat context instead of always falling back to Ralph.
        // In multi-hat mode `state.last_hat` is `"ralph"` (the constant coordinator),
        // so fall back to `last_active_hat_ids` to keep recovery scoped to the
        // actual non-script hat that ran and avoid catch-all `ralph` leaks.
        let target_hat = self
            .state
            .last_hat
            .as_ref()
            .filter(|hat_id| hat_id.as_str() != "ralph")
            .or_else(|| {
                self.state.last_active_hat_ids.iter().find(|hat_id| {
                    hat_id.as_str() != "ralph"
                        && self.registry.get(hat_id).is_some()
                        && !self.is_script_hat(hat_id)
                })
            })
            .cloned();

        let fallback_event = match target_hat {
            Some(hat_id) => {
                let publishes = self.get_hat_publishes(&hat_id);
                let failure_note = if self.state.consecutive_failures > 0 {
                    " Note: the previous backend execution exited non-zero; inspect workspace state before continuing."
                } else {
                    ""
                };
                let payload = if publishes.is_empty() {
                    format!(
                        "RECOVERY: Previous iteration by hat `{}` did not publish an event.{} \
                         Emit exactly one valid next event via `ralph emit`, or stop only after \
                         publishing the configured completion event.",
                        hat_id.as_str(),
                        failure_note
                    )
                } else {
                    format!(
                        "RECOVERY: Previous iteration by hat `{}` did not publish an event.{} \
                         This failed because no event was emitted. Emit exactly ONE valid next \
                         event via `ralph emit`. Allowed topics: `{}`. Do not only write prose \
                         or update files. Stop immediately after emitting.",
                        hat_id.as_str(),
                        failure_note,
                        publishes.join("`, `")
                    )
                };

                debug!(
                    hat = %hat_id.as_str(),
                    "Injecting fallback event to recover - targeting last hat with task.resume"
                );
                Event::new("task.resume", payload).with_target(hat_id)
            }
            None => {
                debug!("Injecting fallback event to recover - triggering Ralph with task.resume");
                Event::new(
                    "task.resume",
                    "RECOVERY: Previous iteration did not publish an event. \
                     Review the scratchpad and either dispatch the next task or complete the loop.",
                )
            }
        };

        self.bus.publish(fallback_event);
        true
    }

    /// Builds the prompt for a hat's execution.
    ///
    /// Per "Hatless Ralph" architecture:
    /// - Solo mode: Ralph handles everything with his own prompt
    /// - Multi-hat mode: Ralph is the sole executor, custom hats define topology only
    ///
    /// When in multi-hat mode, this method collects ALL pending events across all hats
    /// and builds Ralph's prompt with that context. The `## HATS` section in Ralph's
    /// prompt documents the topology for coordination awareness.
    ///
    /// If memories are configured with `inject: auto`, this method also prepends
    /// primed memories to the prompt context. If a scratchpad file exists and is
    /// non-empty, its content is also prepended (before memories).
    pub fn build_prompt(&mut self, hat_id: &HatId) -> Option<String> {
        // Building the prompt is the last step before the hat runs.
        self.begin_gated_iteration();
        self.state.script_iteration = false;

        // Handle "ralph" hat - the constant coordinator
        // Per spec: "Hatless Ralph is constant — Cannot be replaced, overwritten, or configured away"
        if hat_id.as_str() == "ralph" {
            if self.registry.is_empty() {
                // Solo mode - just Ralph's events, no hats to filter
                let mut events = self.bus.take_pending(&hat_id.clone());
                let mut human_events = self.bus.take_human_pending();
                events.append(&mut human_events);

                // Separate human.guidance events from regular events
                let (guidance_events, regular_events): (Vec<_>, Vec<_>) = events
                    .into_iter()
                    .partition(|e| e.topic.as_str() == "human.guidance");

                let events_context = regular_events
                    .iter()
                    .map(|e| Self::format_event(e))
                    .collect::<Vec<_>>()
                    .join("\n");

                // Solo mode: set scratchpad and iteration before guidance persistence
                self.ralph
                    .set_active_scratchpad(self.config.core.scratchpad.clone());
                self.ralph.set_iteration(self.state.iteration);

                // Persist and inject human guidance into prompt if present
                self.update_robot_guidance(guidance_events);
                self.apply_robot_guidance();

                // Build base prompt and prepend memories + scratchpad + ready tasks
                let base_prompt = self.ralph.build_prompt(&events_context, &[]);
                self.ralph.clear_robot_guidance();
                let with_skills = self.prepend_auto_inject_skills(base_prompt);
                let with_scratchpad = self.prepend_scratchpad(with_skills);
                let final_prompt =
                    self.apply_stall_feedback(self.prepend_ready_tasks(with_scratchpad));

                debug!("build_prompt: routing to HatlessRalph (solo mode)");
                return Some(final_prompt);
            } else {
                // Multi-hat mode: collect events and determine active hats
                let mut all_hat_ids: Vec<HatId> = self.bus.hat_ids().cloned().collect();
                // Deterministic ordering (avoid HashMap iteration order nondeterminism).
                all_hat_ids.sort_by(|a, b| a.as_str().cmp(b.as_str()));

                let mut all_events = Vec::new();
                let mut system_events = Vec::new();
                let script_hat_ids = self.active_script_hat_ids();

                for id in &all_hat_ids {
                    if script_hat_ids.contains(id) {
                        // Left for a script iteration.
                        continue;
                    }
                    if !self.hat_barrier_satisfied(id) {
                        // Keep pending events parked until requires_seen barrier clears.
                        continue;
                    }
                    let pending = self.bus.take_pending(id);
                    if pending.is_empty() {
                        continue;
                    }

                    let (drop_pending, exhausted_event) = self.check_hat_exhaustion(id, &pending);
                    if drop_pending {
                        // Drop the pending events that would have activated the hat.
                        if let Some(exhausted_event) = exhausted_event {
                            all_events.push(exhausted_event.clone());
                            system_events.push(exhausted_event);
                        }
                        continue;
                    }

                    all_events.extend(pending);
                }

                let mut human_events = self.bus.take_human_pending();
                all_events.append(&mut human_events);

                // Publish orchestrator-generated system events after consuming pending events,
                // so they become visible in the event log and can be handled next iteration.
                for event in system_events {
                    self.bus.publish(event);
                }

                // Separate human.guidance events from regular events
                let (guidance_events, regular_events): (Vec<_>, Vec<_>) = all_events
                    .into_iter()
                    .partition(|e| e.topic.as_str() == "human.guidance");

                // Ignore kickoff/recovery noise when a real downstream event is pending.
                let effective_regular_events = self.effective_regular_events(&regular_events);

                // Determine which hats are active based on regular events
                let active_hat_ids = self.determine_active_hat_ids(&regular_events);
                self.record_hat_activations(&active_hat_ids);
                self.state.last_active_hat_ids = active_hat_ids.clone();

                // Resolve scratchpad config for the active hat (or global default).
                // Must happen BEFORE guidance persistence so guidance is written
                // to the correct hat's scratchpad file.
                let resolved_scratchpad = if let Some(hat_id) = active_hat_ids.first() {
                    let hat_scratchpad = self
                        .registry
                        .get_config(hat_id)
                        .and_then(|c| c.scratchpad.as_ref());
                    ScratchpadConfig::resolve(hat_scratchpad, &self.config.core.scratchpad)
                } else {
                    // Ralph coordinating — use global
                    self.config.core.scratchpad.clone()
                };
                self.ralph.set_active_scratchpad(resolved_scratchpad);
                self.ralph.set_iteration(self.state.iteration);

                // Persist and inject human guidance after scratchpad resolution
                // (must also happen before immutable borrows from determine_active_hats)
                self.update_robot_guidance(guidance_events);
                self.apply_robot_guidance();

                let active_hats = self.determine_active_hats(&regular_events);

                // Format events for context
                let events_context = effective_regular_events
                    .iter()
                    .map(|e| Self::format_event(e))
                    .collect::<Vec<_>>()
                    .join("\n");

                // Build base prompt and prepend memories + scratchpad if available
                let base_prompt = self.ralph.build_prompt(&events_context, &active_hats);

                // Build prompt with active hats - filters instructions to only active hats
                debug!(
                    "build_prompt: routing to HatlessRalph (multi-hat coordinator mode), active_hats: {:?}",
                    active_hats
                        .iter()
                        .map(|h| h.id.as_str())
                        .collect::<Vec<_>>()
                );

                // Clear guidance after active_hats references are no longer needed
                self.ralph.clear_robot_guidance();
                let with_skills = self.prepend_auto_inject_skills(base_prompt);
                let with_scratchpad = self.prepend_scratchpad(with_skills);
                let final_prompt =
                    self.apply_stall_feedback(self.prepend_ready_tasks(with_scratchpad));

                return Some(final_prompt);
            }
        }

        // Non-ralph hat requested - this shouldn't happen in multi-hat mode since
        // next_hat() always returns "ralph" when custom hats are defined.
        // But we keep this code path for backward compatibility and tests.
        let events = self.bus.take_pending(&hat_id.clone());
        let events_context = events
            .iter()
            .map(|e| Self::format_event(e))
            .collect::<Vec<_>>()
            .join("\n");

        let hat = self.registry.get(hat_id)?;

        // Debug logging to trace hat routing
        debug!(
            "build_prompt: hat_id='{}', instructions.is_empty()={}",
            hat_id.as_str(),
            hat.instructions.is_empty()
        );

        // All hats use build_custom_hat with ghuntley-style prompts
        debug!(
            "build_prompt: routing to build_custom_hat() for '{}'",
            hat_id.as_str()
        );
        let hat_scratchpad = self
            .registry
            .get_config(hat_id)
            .and_then(|c| c.scratchpad.as_ref());
        let resolved_scratchpad =
            ScratchpadConfig::resolve(hat_scratchpad, &self.config.core.scratchpad);
        self.ralph
            .set_active_scratchpad(resolved_scratchpad.clone());
        let prompt =
            self.instruction_builder
                .build_custom_hat(hat, &events_context, &resolved_scratchpad);
        Some(self.apply_stall_feedback(prompt))
    }

    /// Stores guidance payloads, persists them to scratchpad, and prepares them for prompt injection.
    ///
    /// Guidance events are ephemeral in the event bus (consumed by `take_pending`).
    /// This method both caches them in memory for prompt injection and appends
    /// them to the scratchpad file so they survive across process restarts.
    fn update_robot_guidance(&mut self, guidance_events: Vec<Event>) {
        if guidance_events.is_empty() {
            return;
        }

        // Persist new guidance to scratchpad before caching
        self.persist_guidance_to_scratchpad(&guidance_events);

        self.robot_guidance
            .extend(guidance_events.into_iter().map(|e| e.payload));
    }

    /// Appends human guidance entries to the scratchpad file for durability.
    ///
    /// Each guidance message is written as a timestamped markdown entry so it
    /// appears alongside the agent's own thinking and survives process restarts.
    ///
    /// When scratchpad is disabled for the current hat, persists to the global
    /// scratchpad path (guidance is cross-hat state). If global is also disabled,
    /// skips persistence.
    fn persist_guidance_to_scratchpad(&self, guidance_events: &[Event]) {
        use std::io::Write;

        // When hat scratchpad is disabled, fall back to global scratchpad
        let scratchpad_path = if self.ralph.active_scratchpad().enabled {
            self.scratchpad_path()
        } else {
            if !self.config.core.scratchpad.enabled {
                debug!("Both hat and global scratchpad disabled, skipping guidance persistence");
                return;
            }
            self.global_scratchpad_path()
        };
        let resolved_path = if scratchpad_path.is_relative() {
            self.config.core.workspace_root.join(&scratchpad_path)
        } else {
            scratchpad_path
        };

        // Create parent directories if needed
        if let Some(parent) = resolved_path.parent()
            && !parent.exists()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            warn!("Failed to create scratchpad directory: {}", e);
            return;
        }

        let mut file = match std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&resolved_path)
        {
            Ok(f) => f,
            Err(e) => {
                warn!("Failed to open scratchpad for guidance persistence: {}", e);
                return;
            }
        };

        let timestamp = chrono::Utc::now().format("%Y-%m-%d %H:%M:%S UTC");
        for event in guidance_events {
            let entry = format!(
                "\n### HUMAN GUIDANCE ({})\n\n{}\n",
                timestamp, event.payload
            );
            if let Err(e) = file.write_all(entry.as_bytes()) {
                warn!("Failed to write guidance to scratchpad: {}", e);
            }
        }

        info!(
            count = guidance_events.len(),
            "Persisted human guidance to scratchpad"
        );
    }

    /// Injects cached guidance into the next prompt build.
    fn apply_robot_guidance(&mut self) {
        if self.robot_guidance.is_empty() {
            return;
        }

        self.ralph.set_robot_guidance(self.robot_guidance.clone());
    }

    /// Prepends auto-injected skill content to the prompt.
    ///
    /// This generalizes the former `prepend_memories()` into a skill auto-injection
    /// pipeline that handles memories, tools, and any other auto-inject skills.
    ///
    /// Injection order:
    /// 1. Memory data + ralph-tools skill (special case: loads memory data from store, applies budget)
    /// 2. RObot interaction skill (gated by `robot.enabled`)
    /// 3. Other auto-inject skills from the registry (wrapped in XML tags)
    fn prepend_auto_inject_skills(&self, prompt: String) -> String {
        let mut prefix = String::new();

        // 1. Memory data + ralph-tools skill — special case with data loading
        self.inject_memories_and_tools_skill(&mut prefix);

        // 2. RObot interaction skill — gated by robot.enabled
        self.inject_robot_skill(&mut prefix);

        // 3. Other auto-inject skills from the registry
        self.inject_custom_auto_skills(&mut prefix);

        if prefix.is_empty() {
            return prompt;
        }

        prefix.push_str("\n\n");
        prefix.push_str(&prompt);
        prefix
    }

    /// Injects memory data and the ralph-tools skill into the prefix.
    ///
    /// Special case: loads memory entries from the store, applies budget
    /// truncation, then appends the ralph-tools skill content (which covers
    /// both tasks and memories CLI usage).
    /// Memory data is gated by `memories.enabled && memories.inject == Auto`.
    /// The ralph-tools skill is injected when either memories or tasks are enabled.
    fn inject_memories_and_tools_skill(&self, prefix: &mut String) {
        let memories_config = &self.config.memories;

        // Inject memory DATA if memories are enabled with auto-inject
        if memories_config.enabled && memories_config.inject == InjectMode::Auto {
            info!(
                "Memory injection check: enabled={}, inject={:?}, workspace_root={:?}",
                memories_config.enabled, memories_config.inject, self.config.core.workspace_root
            );

            let workspace_root = &self.config.core.workspace_root;
            let store = MarkdownMemoryStore::with_default_path(workspace_root);
            let memories_path = workspace_root.join(".ralph/agent/memories.md");

            info!(
                "Looking for memories at: {:?} (exists: {})",
                memories_path,
                memories_path.exists()
            );

            let memories = match store.load() {
                Ok(memories) => {
                    info!("Successfully loaded {} memories from store", memories.len());
                    memories
                }
                Err(e) => {
                    info!(
                        "Failed to load memories for injection: {} (path: {:?})",
                        e, memories_path
                    );
                    Vec::new()
                }
            };

            if memories.is_empty() {
                info!("Memory store is empty - no memories to inject");
            } else {
                let mut memories_content = format_memories_as_markdown(&memories);

                if memories_config.budget > 0 {
                    let original_len = memories_content.len();
                    memories_content =
                        truncate_to_budget(&memories_content, memories_config.budget);
                    debug!(
                        "Applied budget: {} chars -> {} chars (budget: {})",
                        original_len,
                        memories_content.len(),
                        memories_config.budget
                    );
                }

                info!(
                    "Injecting {} memories ({} chars) into prompt",
                    memories.len(),
                    memories_content.len()
                );

                prefix.push_str(&memories_content);
                prefix.push_str(MEMORIES_FRAMING);
            }
        }

        // Inject ralph-tools skills conditionally based on config
        let tasks_enabled = self.config.tasks.enabled;

        // Base skill (shared commands) when either memories or tasks are enabled
        if (memories_config.enabled || tasks_enabled)
            && let Some(skill) = self.skill_registry.get("ralph-tools")
        {
            if !prefix.is_empty() {
                prefix.push_str("\n\n");
            }
            prefix.push_str(&format!(
                "<ralph-tools-skill>\n{}\n</ralph-tools-skill>",
                skill.content.trim()
            ));
            debug!("Injected ralph-tools skill from registry");
        }

        // Tasks skill — only when tasks are enabled
        if tasks_enabled && let Some(skill) = self.skill_registry.get("ralph-tools-tasks") {
            if !prefix.is_empty() {
                prefix.push_str("\n\n");
            }
            prefix.push_str(&format!(
                "<ralph-tools-tasks-skill>\n{}\n</ralph-tools-tasks-skill>",
                skill.content.trim()
            ));
            debug!("Injected ralph-tools-tasks skill from registry");
        }

        // Memories skill — only when memories are enabled
        if memories_config.enabled
            && let Some(skill) = self.skill_registry.get("ralph-tools-memories")
        {
            if !prefix.is_empty() {
                prefix.push_str("\n\n");
            }
            prefix.push_str(&format!(
                "<ralph-tools-memories-skill>\n{}\n</ralph-tools-memories-skill>",
                skill.content.trim()
            ));
            debug!("Injected ralph-tools-memories skill from registry");
        }
    }

    /// Injects the RObot interaction skill content into the prefix.
    ///
    /// Gated by `robot.enabled`. Teaches agents how and when to interact
    /// with humans via `human.interact` events.
    fn inject_robot_skill(&self, prefix: &mut String) {
        if !self.config.robot.enabled {
            return;
        }

        if let Some(skill) = self.skill_registry.get("robot-interaction") {
            if !prefix.is_empty() {
                prefix.push_str("\n\n");
            }
            prefix.push_str(&format!(
                "<robot-skill>\n{}\n</robot-skill>",
                skill.content.trim()
            ));
            debug!("Injected robot interaction skill from registry");
        }
    }

    /// Injects any user-configured auto-inject skills (excluding built-in skills handled separately).
    fn inject_custom_auto_skills(&self, prefix: &mut String) {
        for skill in self.skill_registry.auto_inject_skills(None) {
            // Skip built-in skills handled above
            if matches!(
                skill.name.as_str(),
                "ralph-tools" | "ralph-tools-tasks" | "ralph-tools-memories" | "robot-interaction"
            ) {
                continue;
            }

            if !prefix.is_empty() {
                prefix.push_str("\n\n");
            }
            prefix.push_str(&format!(
                "<{name}-skill>\n{content}\n</{name}-skill>",
                name = skill.name,
                content = skill.content.trim()
            ));
            debug!("Injected auto-inject skill: {}", skill.name);
        }
    }

    /// Prepends scratchpad content to the prompt if the file exists and is non-empty.
    ///
    /// The scratchpad is the agent's working memory for the current objective.
    /// Auto-injecting saves one tool call per iteration.
    /// When the file exceeds the budget, the TAIL is kept (most recent entries).
    fn prepend_scratchpad(&self, prompt: String) -> String {
        // Skip injection when scratchpad is disabled for the current hat
        if !self.ralph.active_scratchpad().enabled {
            return prompt;
        }

        let scratchpad_path = self.scratchpad_path();

        let resolved_path = if scratchpad_path.is_relative() {
            self.config.core.workspace_root.join(&scratchpad_path)
        } else {
            scratchpad_path
        };

        if !resolved_path.exists() {
            debug!(
                "Scratchpad not found at {:?}, skipping injection",
                resolved_path
            );
            return prompt;
        }

        let content = match std::fs::read_to_string(&resolved_path) {
            Ok(c) => c,
            Err(e) => {
                info!("Failed to read scratchpad for injection: {}", e);
                return prompt;
            }
        };

        if content.trim().is_empty() {
            debug!("Scratchpad is empty, skipping injection");
            return prompt;
        }

        // Budget: 4000 tokens ~16000 chars. Keep the TAIL (most recent content).
        let char_budget = 4000 * 4;
        let content = if content.len() > char_budget {
            // Find a line boundary near the start of the tail
            let start = content.len() - char_budget;
            // Ensure we start at a valid UTF-8 character boundary
            let start = floor_char_boundary(&content, start);
            let line_start = content[start..].find('\n').map_or(start, |n| start + n + 1);
            let discarded = &content[..line_start];

            // Summarize discarded content by extracting markdown headings
            let headings: Vec<&str> = discarded
                .lines()
                .filter(|line| line.starts_with('#'))
                .collect();
            let summary = if headings.is_empty() {
                format!(
                    "<!-- earlier content truncated ({} chars omitted) -->",
                    line_start
                )
            } else {
                format!(
                    "<!-- earlier content truncated ({} chars omitted) -->\n\
                     <!-- discarded sections: {} -->",
                    line_start,
                    headings.join(" | ")
                )
            };

            format!("{}\n\n{}", summary, &content[line_start..])
        } else {
            content
        };

        info!("Injecting scratchpad ({} chars) into prompt", content.len());

        let mut final_prompt = format!(
            "<scratchpad path=\"{}\">\n{}\n</scratchpad>\n\n",
            self.ralph.active_scratchpad().path,
            content
        );
        final_prompt.push_str(&prompt);
        final_prompt
    }

    /// Prepends ready tasks to the prompt if tasks are enabled and any exist.
    ///
    /// Loads the task store and formats ready (unblocked, open) tasks into
    /// a `<ready-tasks>` XML block. This saves the agent a tool call per
    /// iteration and puts tasks at the same prominence as the scratchpad.
    fn prepend_ready_tasks(&self, prompt: String) -> String {
        if !self.config.tasks.enabled {
            return prompt;
        }

        use crate::task::TaskStatus;
        use crate::task_store::TaskStore;

        let tasks_path = self.tasks_path();
        let resolved_path = if tasks_path.is_relative() {
            self.config.core.workspace_root.join(&tasks_path)
        } else {
            tasks_path
        };

        if !resolved_path.exists() {
            return prompt;
        }

        let store = match TaskStore::load(&resolved_path) {
            Ok(s) => s,
            Err(e) => {
                info!("Failed to load task store for injection: {}", e);
                return prompt;
            }
        };

        let current_loop_id = self.current_loop_id();

        let ready = Self::filter_tasks_by_loop(store.ready(), current_loop_id.as_deref());
        let open = Self::filter_tasks_by_loop(store.open(), current_loop_id.as_deref());
        let all_count =
            Self::filter_tasks_by_loop(store.all().iter().collect(), current_loop_id.as_deref())
                .len();
        let closed_count = all_count - open.len();

        if open.is_empty() && closed_count == 0 {
            return prompt;
        }

        let mut section = String::from("<ready-tasks>\n");
        if ready.is_empty() && open.is_empty() {
            section.push_str("No open tasks. Create tasks with `ralph tools task add`.\n");
        } else {
            section.push_str(&format!(
                "## Tasks: {} ready, {} open, {} closed\n\n",
                ready.len(),
                open.len(),
                closed_count
            ));
            for task in &ready {
                let status_icon = match task.status {
                    TaskStatus::Open => "[ ]",
                    TaskStatus::InProgress => "[~]",
                    _ => "[?]",
                };
                section.push_str(&format!(
                    "- {} [P{}] {} ({}){}\n",
                    status_icon,
                    task.priority,
                    task.title,
                    task.id,
                    task.key
                        .as_deref()
                        .map(|key| format!(" — key: {key}"))
                        .unwrap_or_default()
                ));
            }
            // Show blocked tasks separately so agent knows they exist
            let ready_ids: Vec<&str> = ready.iter().map(|t| t.id.as_str()).collect();
            let blocked: Vec<_> = open
                .iter()
                .filter(|t| !ready_ids.contains(&t.id.as_str()))
                .collect();
            if !blocked.is_empty() {
                section.push_str("\nBlocked:\n");
                for task in blocked {
                    section.push_str(&format!(
                        "- [blocked] [P{}] {} ({}){} — blocked by: {}\n",
                        task.priority,
                        task.title,
                        task.id,
                        task.key
                            .as_deref()
                            .map(|key| format!(" — key: {key}"))
                            .unwrap_or_default(),
                        task.blocked_by.join(", ")
                    ));
                }
            }
        }
        section.push_str("</ready-tasks>\n\n");

        info!(
            "Injecting ready tasks ({} ready, {} open, {} closed) into prompt",
            ready.len(),
            open.len(),
            closed_count
        );

        let mut final_prompt = section;
        final_prompt.push_str(&prompt);
        final_prompt
    }

    /// Builds the Ralph prompt (coordination mode).
    pub fn build_ralph_prompt(&self, prompt_content: &str) -> String {
        self.ralph.build_prompt(prompt_content, &[])
    }

    /// Determines which hats should be active based on pending events.
    /// Returns list of Hat references that are triggered by any pending event.
    fn determine_active_hats(&self, events: &[Event]) -> Vec<&Hat> {
        let mut active_hats = Vec::new();
        for id in self.determine_active_hat_ids(events) {
            if let Some(hat) = self.registry.get(&id) {
                active_hats.push(hat);
            }
        }
        active_hats
    }

    fn determine_active_hat_ids(&self, events: &[Event]) -> Vec<HatId> {
        let mut entrypoint_hat_ids = Vec::new();
        let mut progressed_hat_ids = Vec::new();
        for event in events {
            // Prefer direct event target over topic-based lookup
            let hat_id = if let Some(target) = &event.target
                && self.registry.get(target).is_some()
            {
                target.clone()
            } else if let Some(hat) = self.registry.get_for_topic(event.topic.as_str()) {
                hat.id.clone()
            } else {
                continue;
            };

            let list = if self.is_entrypoint_topic(event.topic.as_str()) {
                &mut entrypoint_hat_ids
            } else {
                &mut progressed_hat_ids
            };
            if !list.iter().any(|id| id == &hat_id) {
                list.push(hat_id);
            }
        }
        // Prefer progressed hats over entrypoint hats. Entrypoint events
        // (starting_event, task.start, task.resume) linger in the bus after
        // the first hat runs. Including them would re-activate the first hat
        // alongside downstream hats, confusing the agent with multiple hat
        // instructions when only the downstream hat should run.
        if progressed_hat_ids.is_empty() {
            entrypoint_hat_ids
        } else {
            progressed_hat_ids
        }
    }

    fn effective_regular_events<'a>(&self, events: &'a [Event]) -> Vec<&'a Event> {
        let has_downstream_event = events
            .iter()
            .any(|event| !Self::is_kickoff_or_recovery_event(event.topic.as_str()));
        events
            .iter()
            .filter(|event| {
                !has_downstream_event || !Self::is_kickoff_or_recovery_event(event.topic.as_str())
            })
            .collect()
    }

    fn is_kickoff_or_recovery_event(topic: &str) -> bool {
        topic == "task.start" || topic == "task.resume" || topic.strip_suffix(".start").is_some()
    }

    fn is_entrypoint_topic(&self, topic: &str) -> bool {
        topic == "task.start"
            || topic == "task.resume"
            || topic.strip_suffix(".start").is_some()
            || self.config.event_loop.starting_event.as_deref() == Some(topic)
    }

    fn peek_pending_regular_events(&self) -> Vec<Event> {
        let mut events = Vec::new();
        for hat_id in self.bus.hat_ids() {
            if let Some(pending) = self.bus.peek_pending(hat_id) {
                events.extend(pending.iter().cloned());
            }
        }
        events
    }

    /// Formats an event for prompt context.
    ///
    /// For top-level prompts (task.start, task.resume), wraps the payload in
    /// `<top-level-prompt>` XML tags to clearly delineate the user's original request.
    fn format_event(event: &Event) -> String {
        let topic = &event.topic;
        let payload = &event.payload;

        if topic.as_str() == "task.start" || topic.as_str() == "task.resume" {
            format!(
                "Event: {} - <top-level-prompt>\n{}\n</top-level-prompt>",
                topic, payload
            )
        } else {
            format!("Event: {} - {}", topic, payload)
        }
    }

    fn check_hat_exhaustion(&mut self, hat_id: &HatId, dropped: &[Event]) -> (bool, Option<Event>) {
        let Some(config) = self.registry.get_config(hat_id) else {
            return (false, None);
        };
        let Some(max) = config.max_activations else {
            return (false, None);
        };

        let count = *self.state.hat_activation_counts.get(hat_id).unwrap_or(&0);
        if count < max {
            return (false, None);
        }

        // Emit only once per hat per run (avoid flooding).
        let should_emit = self.state.exhausted_hats.insert(hat_id.clone());

        if !should_emit {
            // Hat is already exhausted - drop pending events silently.
            return (true, None);
        }

        let mut dropped_topics: Vec<String> = dropped.iter().map(|e| e.topic.to_string()).collect();
        dropped_topics.sort();

        let payload = format!(
            "Hat '{hat}' exhausted.\n- max_activations: {max}\n- activations: {count}\n- dropped_topics:\n  - {topics}",
            hat = hat_id.as_str(),
            max = max,
            count = count,
            topics = dropped_topics.join("\n  - ")
        );

        warn!(
            hat = %hat_id.as_str(),
            max_activations = max,
            activations = count,
            "Hat exhausted (max_activations reached)"
        );

        (
            true,
            Some(Event::new(
                format!("{}.exhausted", hat_id.as_str()),
                payload,
            )),
        )
    }

    fn record_hat_activations(&mut self, active_hat_ids: &[HatId]) {
        for hat_id in active_hat_ids {
            *self
                .state
                .hat_activation_counts
                .entry(hat_id.clone())
                .or_insert(0) += 1;
        }
    }

    /// Returns the primary active hat ID for display purposes.
    /// Returns the first active hat, or "ralph" if no specific hat is active.
    /// BTreeMap iteration is already sorted by key.
    pub fn get_active_hat_id(&self) -> HatId {
        let pending_events = self.peek_pending_regular_events();
        if let Some(active_hat_id) = self
            .determine_active_hat_ids(&pending_events)
            .into_iter()
            .find(|id| self.hat_barrier_satisfied(id))
        {
            return active_hat_id;
        }
        HatId::new("ralph")
    }

    /// Injects a default event for a hat when the agent wrote no events.
    ///
    /// Call this after `process_events_from_jsonl` returns `Ok(false)` (no events found).
    /// If the hat has `default_publishes` configured, this injects the default event.
    ///
    /// If the default topic matches the completion promise, `completion_requested` is set
    /// so the loop can terminate. Without this, completion events injected via
    /// `default_publishes` would only be published to the bus (triggering downstream hats)
    /// but never detected by `check_completion_event`, causing an infinite loop.
    pub fn check_default_publishes(&mut self, hat_id: &HatId) {
        let Some(default_topic) = self
            .registry
            .get_config(hat_id)
            .and_then(|config| config.default_publishes.clone())
        else {
            return;
        };

        if default_topic.as_str() == self.config.event_loop.completion_promise {
            warn!(
                hat = %hat_id.as_str(),
                topic = %default_topic,
                "default_publishes matches completion_promise — requiring explicit agent event"
            );
            let resume_event = Event::new(
                "task.resume",
                format!(
                    "Recovery: hat `{}` produced no events, and its default_publishes is the completion promise `{}`. Ralph will not complete silently; emit explicit completion evidence or a valid non-terminal event.",
                    hat_id.as_str(),
                    default_topic
                ),
            )
            .with_target(hat_id.clone());
            self.state.record_event(&resume_event);
            self.bus.publish(resume_event);
            return;
        }

        let default_event = match self.gate_event(default_topic.as_str(), "") {
            Some(blocked) => {
                debug!(
                    hat = %hat_id.as_str(),
                    topic = %default_topic,
                    blocked_topic = %blocked.topic,
                    "default_publishes blocked by gate, injecting blocked event"
                );
                blocked
            }
            None => {
                debug!(
                    hat = %hat_id.as_str(),
                    topic = %default_topic,
                    "No events written by hat, injecting default_publishes event"
                );
                Event::new(default_topic.as_str(), "").with_source(hat_id.clone())
            }
        };

        self.state.record_event(&default_event);
        self.diagnostics.log_orchestration(
            self.state.iteration,
            "default_publishes",
            crate::diagnostics::OrchestrationEvent::EventPublished {
                topic: default_event.topic.to_string(),
            },
        );
        self.bus.publish(default_event);
    }

    /// Returns a mutable reference to the event bus for direct event publishing.
    ///
    /// This is primarily used for planning sessions to inject user responses
    /// as events into the orchestration loop.
    pub fn bus(&mut self) -> &mut EventBus {
        &mut self.bus
    }

    /// Processes output from a hat execution.
    ///
    /// Returns the termination reason if the loop should stop.
    pub fn process_output(
        &mut self,
        hat_id: &HatId,
        output: &str,
        success: bool,
    ) -> Option<TerminationReason> {
        self.state.iteration += 1;
        if self.state.script_iteration {
            self.state.script_runs += 1;
        }
        self.state.last_hat = Some(hat_id.clone());

        // Periodic robot check-in
        if let Some(interval_secs) = self.config.robot.checkin_interval_seconds
            && let Some(ref robot_service) = self.robot_service
        {
            let elapsed = self.state.elapsed();
            let interval = std::time::Duration::from_secs(interval_secs);
            let last = self
                .state
                .last_checkin_at
                .map(|t| t.elapsed())
                .unwrap_or(elapsed);

            if last >= interval {
                let context = self.build_checkin_context(hat_id);
                match robot_service.send_checkin(self.state.iteration, elapsed, Some(&context)) {
                    Ok(_) => {
                        self.state.last_checkin_at = Some(std::time::Instant::now());
                        debug!(iteration = self.state.iteration, "Sent robot check-in");
                    }
                    Err(e) => {
                        warn!(error = %e, "Failed to send robot check-in");
                    }
                }
            }
        }

        // Log iteration started
        self.diagnostics.log_orchestration(
            self.state.iteration,
            "loop",
            crate::diagnostics::OrchestrationEvent::IterationStarted,
        );

        // Log hat selected. A script iteration names its script hat (the
        // runner passes "ralph" in multi-hat mode).
        let (selected_hat, reason) = match self.state.last_active_hat_ids.first() {
            Some(script_hat) if self.state.script_iteration => (script_hat.to_string(), "script"),
            _ => (hat_id.to_string(), "process_output"),
        };
        self.diagnostics.log_orchestration(
            self.state.iteration,
            "loop",
            crate::diagnostics::OrchestrationEvent::HatSelected {
                hat: selected_hat,
                reason: reason.to_string(),
            },
        );

        // Non-stalled iteration resets consecutive stall count.
        self.state.consecutive_stalls = 0;
        self.state.last_stall_reason = None;

        // Track failures
        if success {
            self.state.consecutive_failures = 0;
        } else {
            self.state.consecutive_failures += 1;
        }

        let _ = output;

        // File-modification audit: detect when a hat with disallowed Edit/Write tools
        // modified files. This is hard enforcement — emits a scope_violation event.
        self.audit_file_modifications(hat_id);

        // Events are ONLY read from the JSONL file written by `ralph emit`.
        // This enforces tool use and prevents confabulation (agent claiming to emit without actually doing so).
        // See process_events_from_jsonl() for event processing.

        // Check termination conditions
        self.check_termination()
    }

    /// Audits file modifications after a hat iteration.
    ///
    /// If the hat has `Edit` or `Write` in its `disallowed_tools`, checks whether
    /// files were modified (via `git diff --stat HEAD`). If so, emits a
    /// `<hat_id>.scope_violation` event.
    fn audit_file_modifications(&mut self, hat_id: &HatId) {
        let config = match self.registry.get_config(hat_id) {
            Some(c) => c,
            None => return,
        };

        let has_write_restriction = config
            .disallowed_tools
            .iter()
            .any(|t| t == "Edit" || t == "Write");

        if !has_write_restriction {
            return;
        }

        let workspace = &self.config.core.workspace_root;
        let diff_output = std::process::Command::new("git")
            .args(["diff", "--stat", "HEAD"])
            .current_dir(workspace)
            .output();

        match diff_output {
            Ok(output) if !output.stdout.is_empty() => {
                let diff_stat = String::from_utf8_lossy(&output.stdout).trim().to_string();
                warn!(
                    hat = %hat_id.as_str(),
                    diff = %diff_stat,
                    "Hat modified files despite tool restrictions (scope violation)"
                );

                let violation_topic = format!("{}.scope_violation", hat_id.as_str());
                let violation = Event::new(
                    violation_topic.as_str(),
                    format!(
                        "Hat '{}' modified files with Edit/Write disallowed:\n{}",
                        hat_id.as_str(),
                        diff_stat
                    ),
                );
                self.bus.publish(violation);
            }
            Err(e) => {
                debug!(error = %e, "Could not run git diff for file-modification audit");
            }
            _ => {} // No modifications — all good
        }
    }

    /// Extracts task identifier from build.blocked payload.
    /// Uses first line of payload as task ID.
    fn extract_task_id(payload: &str) -> String {
        payload
            .lines()
            .next()
            .unwrap_or("unknown")
            .trim()
            .to_string()
    }

    /// Adds cost to the cumulative total.
    pub fn add_cost(&mut self, cost: f64) {
        self.state.cumulative_cost += cost;
    }

    /// Verifies all tasks in scratchpad are complete or cancelled.
    ///
    /// Returns:
    /// - `Ok(true)` if all tasks are `[x]` or `[~]`, or if scratchpad is disabled
    /// - `Ok(false)` if any tasks are `[ ]` (pending)
    /// - `Err(...)` if scratchpad doesn't exist or can't be read
    fn verify_scratchpad_complete(&self) -> Result<bool, std::io::Error> {
        // Nothing to verify when scratchpad is disabled
        if !self.ralph.active_scratchpad().enabled {
            return Ok(true);
        }

        let scratchpad_path = self.scratchpad_path();

        if !scratchpad_path.exists() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "Scratchpad does not exist",
            ));
        }

        let content = std::fs::read_to_string(scratchpad_path)?;

        let has_pending = content
            .lines()
            .any(|line| line.trim_start().starts_with("- [ ]"));

        Ok(!has_pending)
    }

    /// Reads the current loop ID from the marker file.
    ///
    /// Returns `None` if no marker exists or is empty, which means
    /// task queries should be unfiltered (backwards compatible).
    fn current_loop_id(&self) -> Option<String> {
        self.loop_context
            .as_ref()
            .and_then(|ctx| {
                let marker_path = ctx.ralph_dir().join("current-loop-id");
                std::fs::read_to_string(&marker_path).ok()
            })
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty())
    }

    /// Filters a task list by loop ID. When `loop_id` is `None`, returns all tasks.
    fn filter_tasks_by_loop<'a>(
        tasks: Vec<&'a crate::task::Task>,
        loop_id: Option<&str>,
    ) -> Vec<&'a crate::task::Task> {
        match loop_id {
            Some(id) => tasks
                .into_iter()
                .filter(|t| t.loop_id.as_deref() == Some(id))
                .collect(),
            None => tasks,
        }
    }

    fn verify_tasks_complete(&self) -> Result<bool, std::io::Error> {
        use crate::task_store::TaskStore;

        let tasks_path = self.tasks_path();

        // No tasks file = no pending tasks = complete
        if !tasks_path.exists() {
            return Ok(true);
        }

        let store = TaskStore::load(&tasks_path)?;
        let current_loop_id = self.current_loop_id();
        let open = Self::filter_tasks_by_loop(store.open(), current_loop_id.as_deref());
        Ok(open.is_empty())
    }

    /// Builds a [`CheckinContext`] with current loop state for robot check-ins.
    fn build_checkin_context(&self, hat_id: &HatId) -> CheckinContext {
        let (open_tasks, closed_tasks) = self.count_tasks();
        CheckinContext {
            current_hat: Some(hat_id.as_str().to_string()),
            open_tasks,
            closed_tasks,
            cumulative_cost: self.state.cumulative_cost,
        }
    }

    /// Counts open and closed tasks from the task store.
    ///
    /// Returns `(open_count, closed_count)`. "Open" means non-terminal tasks,
    /// "closed" means tasks with `TaskStatus::Closed`.
    fn count_tasks(&self) -> (usize, usize) {
        use crate::task_store::TaskStore;

        let tasks_path = self.tasks_path();
        if !tasks_path.exists() {
            return (0, 0);
        }

        match TaskStore::load(&tasks_path) {
            Ok(store) => {
                let current_loop_id = self.current_loop_id();
                let all = Self::filter_tasks_by_loop(
                    store.all().iter().collect(),
                    current_loop_id.as_deref(),
                );
                let open = Self::filter_tasks_by_loop(store.open(), current_loop_id.as_deref());
                let closed = all.len() - open.len();
                (open.len(), closed)
            }
            Err(_) => (0, 0),
        }
    }

    /// Returns a list of open task descriptions for logging purposes.
    fn get_open_task_list(&self) -> Vec<String> {
        use crate::task_store::TaskStore;

        let tasks_path = self.tasks_path();
        if let Ok(store) = TaskStore::load(&tasks_path) {
            let current_loop_id = self.current_loop_id();
            let open = Self::filter_tasks_by_loop(store.open(), current_loop_id.as_deref());
            return open
                .iter()
                .map(|t| format!("{}: {}", t.id, t.title))
                .collect();
        }
        vec![]
    }

    /// Reject missing or failed evidence before publishing an event to the bus.
    fn validate_evidence(&self, event: Event, is_wave_event: bool) -> Event {
        let blocked = |topic: &str, payload: &str, reason: String| {
            self.diagnostics.log_orchestration(
                self.state.iteration,
                "jsonl",
                crate::diagnostics::OrchestrationEvent::BackpressureTriggered { reason },
            );
            Event::new(topic, payload)
        };
        let payload = &event.payload;
        match event.topic.as_str() {
            "build.done" => {
                let Some(evidence) = EventParser::parse_backpressure_evidence(payload) else {
                    warn!("build.done rejected: missing backpressure evidence");
                    return blocked(
                        "build.blocked",
                        "Missing backpressure evidence. Include 'tests: pass', 'lint: pass', 'typecheck: pass', 'audit: pass', 'coverage: pass', 'complexity: <score>', 'duplication: pass', 'performance: pass' (optional), 'specs: pass' (optional) in build.done payload.",
                        "missing backpressure evidence".into(),
                    );
                };
                if !evidence.all_passed() {
                    warn!(
                        tests = evidence.tests_passed,
                        lint = evidence.lint_passed,
                        typecheck = evidence.typecheck_passed,
                        audit = evidence.audit_passed,
                        coverage = evidence.coverage_passed,
                        complexity = evidence.complexity_score,
                        duplication = evidence.duplication_passed,
                        performance = evidence.performance_regression,
                        specs = evidence.specs_verified,
                        "build.done rejected: backpressure checks failed"
                    );

                    let complexity = evidence
                        .complexity_score
                        .map(|value| format!("{value:.2}"))
                        .unwrap_or_else(|| "missing".to_string());
                    let performance = match evidence.performance_regression {
                        Some(true) => "regression",
                        Some(false) => "pass",
                        None => "missing",
                    };
                    let specs = match evidence.specs_verified {
                        Some(true) => "pass",
                        Some(false) => "fail",
                        None => "not reported",
                    };

                    return blocked(
                        "build.blocked",
                        "Backpressure checks failed. Fix tests/lint/typecheck/audit/coverage/complexity/duplication/specs before emitting build.done.",
                        format!(
                            "backpressure checks failed: tests={}, lint={}, typecheck={}, audit={}, coverage={}, complexity={}, duplication={}, performance={}, specs={}",
                            evidence.tests_passed,
                            evidence.lint_passed,
                            evidence.typecheck_passed,
                            evidence.audit_passed,
                            evidence.coverage_passed,
                            complexity,
                            evidence.duplication_passed,
                            performance,
                            specs
                        ),
                    );
                }
                self.warn_on_mutation_evidence(&evidence);
            }
            // Wave reviews are read-only and don't run tests or builds.
            "review.done" if !is_wave_event => {
                let Some(evidence) = EventParser::parse_review_evidence(payload) else {
                    warn!("review.done rejected: missing verification evidence");
                    return blocked(
                        "review.blocked",
                        "Missing verification evidence. Include 'tests: pass' and 'build: pass' in review.done payload.",
                        "missing review verification evidence".into(),
                    );
                };
                if !evidence.is_verified() {
                    warn!(
                        tests = evidence.tests_passed,
                        build = evidence.build_passed,
                        "review.done rejected: verification checks failed"
                    );
                    return blocked(
                        "review.blocked",
                        "Review verification failed. Run tests and build before emitting review.done.",
                        format!(
                            "review verification failed: tests={}, build={}",
                            evidence.tests_passed, evidence.build_passed
                        ),
                    );
                }
            }
            "verify.passed" => {
                let Some(report) = EventParser::parse_quality_report(payload) else {
                    warn!("verify.passed rejected: missing quality report");
                    return blocked(
                        "verify.failed",
                        "Missing quality report. Include quality.tests, quality.coverage, quality.lint, quality.audit, quality.mutation, quality.complexity in verify.passed payload.",
                        "missing quality report".into(),
                    );
                };
                if !report.meets_thresholds() {
                    let failed = report.failed_dimensions();
                    let reason = if failed.is_empty() {
                        "quality thresholds failed".to_string()
                    } else {
                        format!("quality thresholds failed: {}", failed.join(", "))
                    };

                    warn!(
                        failed_dimensions = ?failed,
                        "verify.passed rejected: quality thresholds failed"
                    );

                    return blocked(
                        "verify.failed",
                        "Quality thresholds failed. Include quality.tests, quality.coverage, quality.lint, quality.audit, quality.mutation, quality.complexity with thresholds in verify.passed payload.",
                        reason,
                    );
                }
            }
            "verify.failed" if EventParser::parse_quality_report(payload).is_none() => {
                warn!("verify.failed missing quality report");
            }
            _ => {}
        }
        event
    }

    fn warn_on_mutation_evidence(&self, evidence: &crate::event_parser::BackpressureEvidence) {
        let threshold = self.config.event_loop.mutation_score_warn_threshold;

        match &evidence.mutants {
            Some(mutants) => {
                if let Some(reason) = Self::mutation_warning_reason(mutants, threshold) {
                    warn!(
                        reason = %reason,
                        mutants_status = ?mutants.status,
                        mutants_score = mutants.score_percent,
                        mutants_threshold = threshold,
                        "Mutation testing warning"
                    );
                }
            }
            None => {
                if let Some(threshold) = threshold {
                    warn!(
                        mutants_threshold = threshold,
                        "Mutation testing warning: missing mutation evidence in build.done payload"
                    );
                }
            }
        }
    }

    fn mutation_warning_reason(
        mutants: &MutationEvidence,
        threshold: Option<f64>,
    ) -> Option<String> {
        match mutants.status {
            MutationStatus::Fail => Some("mutation testing failed".to_string()),
            MutationStatus::Warn => Some(Self::format_mutation_message(
                "mutation score below threshold",
                mutants.score_percent,
            )),
            MutationStatus::Unknown => Some("mutation testing status unknown".to_string()),
            MutationStatus::Pass => {
                let threshold = threshold?;

                match mutants.score_percent {
                    Some(score) if score < threshold => Some(format!(
                        "mutation score {:.2}% below threshold {:.2}%",
                        score, threshold
                    )),
                    Some(_) => None,
                    None => Some(format!(
                        "mutation score missing (threshold {:.2}%)",
                        threshold
                    )),
                }
            }
        }
    }

    fn format_mutation_message(message: &str, score: Option<f64>) -> String {
        match score {
            Some(score) => format!("{message} ({score:.2}%)"),
            None => message.to_string(),
        }
    }

    fn parse_human_interact_context(payload: &str) -> Map<String, Value> {
        let raw_question = || Value::String(payload.to_owned());
        match serde_json::from_str(payload).unwrap_or_else(|_| raw_question()) {
            Value::Object(mut context) => {
                context.entry("question").or_insert_with(raw_question);
                context
            }
            question => Map::from_iter([("question".to_string(), question)]),
        }
    }

    fn is_restart_request_payload(payload: &str) -> bool {
        let payload = payload.to_ascii_lowercase();
        payload.contains("restart yourself") || payload.contains("restart ralph")
    }

    fn is_restart_request_event(event: &Event) -> bool {
        matches!(event.topic.as_str(), "human.response" | "user.prompt")
            && Self::is_restart_request_payload(&event.payload)
    }

    fn mark_restart_requested(&self, source: &str) {
        let restart_path =
            std::path::Path::new(&self.config.core.workspace_root).join(".ralph/restart-requested");

        if let Some(parent) = restart_path.parent()
            && let Err(err) = std::fs::create_dir_all(parent)
        {
            warn!(
                error = %err,
                path = %parent.display(),
                "Failed to create restart-requested parent directory"
            );
            return;
        }

        if let Err(err) = std::fs::write(&restart_path, source) {
            warn!(
                error = %err,
                path = %restart_path.display(),
                "Failed to write restart-requested signal"
            );
            return;
        }

        info!(
            source,
            path = %restart_path.display(),
            "Restart requested from human text"
        );
    }

    /// Processes events from JSONL and routes orphaned events to Ralph.
    ///
    /// Also handles backpressure for malformed JSONL lines by:
    /// 1. Emitting `event.malformed` system events for each parse failure
    /// 2. Tracking consecutive failures for termination check
    /// 3. Resetting counter when valid events are parsed
    ///
    /// Returns [`ProcessedEvents`] indicating whether events were found, whether
    /// semantic `plan.*` topics were published, structured `human.interact`
    /// context/outcome metadata, and whether any were orphans that Ralph should
    /// handle.
    pub fn process_events_from_jsonl(&mut self) -> std::io::Result<ProcessedEvents> {
        let result = self.event_reader.read_new_events()?;
        self.process_parse_result(result, Vec::new(), None)
            .map(|(processed, _)| processed)
    }

    /// Inner event processing that operates on an already-parsed `ParseResult`.
    ///
    /// This is the single source of truth for event validation, backpressure,
    /// scope enforcement, gates, and bus publishing. Both
    /// `process_events_from_jsonl`, `process_events_from_jsonl_with_waves`, and
    /// `process_wave_results_from_jsonl` delegate to this method.
    ///
    /// `wave_events` are wave dispatch events, already partitioned out. They
    /// are only gated here: the ones that pass are returned for dispatch, and
    /// the ones that fail are replaced by blocked events routed like the rest.
    ///
    /// When `active_hat_override` is `Some`, scope enforcement checks merged
    /// wave/parallel-hat result events against those worker hats (not the
    /// previously active dispatcher hat, such as a script hat that emitted the
    /// wave) and lets orchestrator-synthesized diagnostic events pass through.
    fn process_parse_result(
        &mut self,
        result: crate::event_reader::ParseResult,
        wave_events: Vec<crate::event_reader::Event>,
        active_hat_override: Option<&[HatId]>,
    ) -> std::io::Result<(ProcessedEvents, Vec<crate::event_reader::Event>)> {
        let mut passing_wave_events = Vec::with_capacity(wave_events.len());
        let mut blocked_wave_events = Vec::new();
        for event in wave_events {
            let payload = event.payload.as_deref().unwrap_or_default();
            match self.gate_event(&event.topic, payload) {
                Some(blocked) => blocked_wave_events.push(blocked),
                None => passing_wave_events.push(event),
            }
        }

        // Handle malformed lines with backpressure
        for malformed in &result.malformed {
            let payload = format!(
                "Line {}: {}\nContent: {}",
                malformed.line_number, malformed.error, malformed.content
            );
            let event = Event::new("event.malformed", &payload);
            self.bus.publish(event);
            self.state.consecutive_malformed_events += 1;
            warn!(
                line = malformed.line_number,
                consecutive = self.state.consecutive_malformed_events,
                "Malformed event line detected"
            );
        }

        // Reset counter when valid events are parsed
        if !result.events.is_empty() {
            self.state.consecutive_malformed_events = 0;
        }

        if result.events.is_empty() && result.malformed.is_empty() && blocked_wave_events.is_empty()
        {
            return Ok((
                ProcessedEvents {
                    had_events: false,
                    had_plan_events: false,
                    human_interact_context: None,
                    has_orphans: false,
                    had_promise_events: false,
                },
                passing_wave_events,
            ));
        }

        // Drop orchestrator-synthetic observer rows (spec §10) before scope
        // enforcement so Ralph's own summary telemetry cannot be mistaken for
        // an out-of-scope agent-authored event.
        let events: Vec<_> = result
            .events
            .into_iter()
            .filter(|event| event.topic.as_str() != "iteration.summary")
            .collect();

        // --- Scope enforcement: filter events against active hat's publishes ---
        // Opt-in through enforce_hat_scope, except for script iterations: a
        // script has no prose to fall back on, so a wrong topic is a bug.
        // Merged wave results are attributed to the wave worker hat (never the
        // launching script/dispatcher hat), while orchestrator-synthesized wave
        // events pass through directly so `wave.worker.failed` / `scope_violation`
        // / `merge.conflict` / `swarm.trail.summary` are never swallowed.
        let enforce_scope = if active_hat_override.is_some() {
            self.config.event_loop.enforce_hat_scope
        } else {
            self.config.event_loop.enforce_hat_scope || self.state.script_iteration
        };
        let events = if enforce_scope {
            let active_hats = match active_hat_override {
                Some(worker_hats) => worker_hats.to_vec(),
                None => self.state.last_active_hat_ids.clone(),
            };
            let is_merged_batch = active_hat_override.is_some();
            let (in_scope, out_of_scope): (Vec<_>, Vec<_>) =
                events.into_iter().partition(|event| {
                    if is_merged_batch
                        && (matches!(
                            event.topic.as_str(),
                            "wave.worker.failed" | "merge.conflict" | "swarm.trail.summary"
                        ) || active_hats.iter().any(|hat_id| {
                            event.topic == format!("{}.scope_violation", hat_id.as_str())
                                || event.topic == format!("{}.timeout", hat_id.as_str())
                                || event.topic == format!("{}.failed", hat_id.as_str())
                        }))
                    {
                        return true;
                    }
                    if active_hats.is_empty() {
                        return true; // Ralph coordinating — no scope restriction
                    }
                    active_hats
                        .iter()
                        .any(|hat_id| self.registry.can_publish(hat_id, event.topic.as_str()))
                });

            for event in &out_of_scope {
                let violation_hat = active_hats.first().map(|h| h.as_str()).unwrap_or("unknown");
                warn!(
                    active_hats = ?active_hats,
                    topic = %event.topic,
                    "Scope violation: active hat(s) cannot publish this topic — dropping event"
                );
                let violation_topic = format!("{}.scope_violation", violation_hat);
                let violation_payload = format!(
                    "Attempted to publish '{}': {}",
                    event.topic,
                    event.payload.clone().unwrap_or_default()
                );
                let violation = Event::new(violation_topic, violation_payload);
                self.bus.publish(violation);
            }

            in_scope
        } else {
            events
        };
        // --- End scope enforcement ---

        let mut has_orphans = false;
        let mut had_promise_events = false;

        // Validate and transform events (apply backpressure for build.done)
        let mut validated_events = Vec::new();
        let completion_topic = self.config.event_loop.completion_promise.clone();
        let cancellation_topic = self.config.event_loop.cancellation_promise.clone();
        let total_events = events.len();
        for (index, event) in events.into_iter().enumerate() {
            let is_wave_event = event.is_wave_event();
            let payload = event.payload.unwrap_or_default();

            // Gates run before any topic-specific handling, so a gated
            // completion promise or cancel that fails is never acted on.
            if let Some(blocked) = self.gate_event(&event.topic, &payload) {
                validated_events.push(blocked);
                continue;
            }

            // Detect loop.cancel — unconditional graceful termination
            if !cancellation_topic.is_empty() && event.topic.as_str() == cancellation_topic {
                info!(
                    payload = %payload,
                    "loop.cancel event detected — scheduling graceful termination"
                );
                self.state.cancellation_requested = true;
                had_promise_events = true;
                // Continue processing remaining events (they may contain cleanup info)
                continue;
            }

            if event.topic.as_str() == "human.guidance" {
                self.state.unacknowledged_guidance.push(payload.clone());
                validated_events.push(Event::new(event.topic, payload));
                continue;
            }

            if event.topic.as_str() == "human.guidance.ack" {
                info!(
                    payload = %payload,
                    guidance_count = self.state.unacknowledged_guidance.len(),
                    "human.guidance acknowledged"
                );
                self.state.unacknowledged_guidance.clear();
                validated_events.push(Event::new(event.topic, payload));
                continue;
            }

            if event.topic.as_str() == completion_topic {
                had_promise_events = true;
                if index + 1 == total_events {
                    self.state.completion_requested = true;
                    self.diagnostics.log_orchestration(
                        self.state.iteration,
                        "jsonl",
                        crate::diagnostics::OrchestrationEvent::EventPublished {
                            topic: event.topic.clone(),
                        },
                    );
                    info!(
                        topic = %event.topic,
                        "Completion event detected in JSONL"
                    );
                } else {
                    warn!(
                        topic = %event.topic,
                        index = index,
                        total_events = total_events,
                        "Completion event ignored because it was not the last event"
                    );
                }
                continue;
            }

            let mut proto_event = Event::new(event.topic, payload);
            if let Some(wave_id) = event.wave_id {
                proto_event = proto_event.with_wave(
                    wave_id,
                    event.wave_index.unwrap_or(0),
                    event.wave_total.unwrap_or(1),
                );
            }
            validated_events.push(self.validate_evidence(proto_event, is_wave_event));
        }
        validated_events.extend(blocked_wave_events);

        // Track build.blocked events for thrashing detection
        let mut has_blocked_event = false;
        for blocked_event in validated_events
            .iter()
            .filter(|e| e.topic.as_str() == "build.blocked")
        {
            has_blocked_event = true;
            let task_id = Self::extract_task_id(&blocked_event.payload);

            let count = self
                .state
                .task_block_counts
                .entry(task_id.clone())
                .or_insert(0);
            *count += 1;

            debug!(
                task_id = %task_id,
                block_count = *count,
                "Task blocked"
            );

            // After 3 blocks on same task, emit build.task.abandoned
            if *count >= 3 && !self.state.abandoned_tasks.contains(&task_id) {
                warn!(
                    task_id = %task_id,
                    "Task abandoned after 3 consecutive blocks"
                );

                self.state.abandoned_tasks.push(task_id.clone());

                self.diagnostics.log_orchestration(
                    self.state.iteration,
                    "jsonl",
                    crate::diagnostics::OrchestrationEvent::TaskAbandoned {
                        reason: format!(
                            "3 consecutive build.blocked events for task '{}'",
                            task_id
                        ),
                    },
                );

                let abandoned_event = Event::new(
                    "build.task.abandoned",
                    format!(
                        "Task '{}' abandoned after 3 consecutive build.blocked events",
                        task_id
                    ),
                );

                self.bus.publish(abandoned_event);
            }
        }

        // Track hat-level blocking for legacy thrashing detection
        if has_blocked_event {
            self.state.consecutive_blocked += 1;
        } else {
            self.state.consecutive_blocked = 0;
            self.state.last_blocked_hat = None;
        }

        // Handle human.interact blocking behavior:
        // When a human.interact event is detected and robot service is active,
        // send the question and block until human.response or timeout.
        let mut response_event = None;
        let mut human_interact_context = None;
        let mut events_arrived_during_robot_wait = Vec::new();
        if let Some(ask_event) = validated_events
            .iter()
            .find(|e| e.topic.as_str() == "human.interact")
        {
            let payload = &ask_event.payload;
            let mut context = Self::parse_human_interact_context(payload);
            context
                .entry("iteration".to_string())
                .or_insert_with(|| Value::from(self.state.iteration));
            context.entry("hat".to_string()).or_insert_with(|| {
                ask_event
                    .source
                    .as_ref()
                    .or(ask_event.target.as_ref())
                    .map(|hat| Value::String(hat.as_str().to_string()))
                    .unwrap_or_else(|| Value::String(self.get_active_hat_id().as_str().to_string()))
            });

            if let Some(ref robot_service) = self.robot_service {
                let robot_payload = Value::Object(context.clone()).to_string();
                info!(
                    payload = %payload,
                    "human.interact event detected — sending question via robot service"
                );

                // Send the question (includes retry with exponential backoff)
                let send_ok = match robot_service.send_question(&robot_payload) {
                    Ok(_message_id) => true,
                    Err(e) => {
                        warn!(
                            error = %e,
                            "Failed to send human.interact question after retries — treating as timeout"
                        );
                        // Log to diagnostics
                        self.diagnostics.log_error(
                            self.state.iteration,
                            "telegram",
                            crate::diagnostics::DiagnosticError::TelegramSendError {
                                operation: "send_question".to_string(),
                                error: e.to_string(),
                                retry_count: 3,
                            },
                        );
                        context.insert(
                            "outcome".to_string(),
                            Value::String("send_failure".to_string()),
                        );
                        context.insert("error".to_string(), Value::String(e.to_string()));
                        false
                    }
                };

                // Block: poll events file for human.response
                // Per spec, even on send failure we treat as timeout (continue without blocking)
                if send_ok {
                    // Read the active events path from the current-events marker,
                    // falling back to the default events.jsonl if not available.
                    let events_path = self
                        .loop_context
                        .as_ref()
                        .and_then(|ctx| {
                            std::fs::read_to_string(ctx.current_events_marker())
                                .ok()
                                .map(|s| ctx.workspace().join(s.trim()))
                        })
                        .or_else(|| {
                            std::fs::read_to_string(".ralph/current-events")
                                .ok()
                                .map(|s| PathBuf::from(s.trim()))
                        })
                        .unwrap_or_else(|| {
                            self.loop_context
                                .as_ref()
                                .map(|ctx| ctx.events_path())
                                .unwrap_or_else(|| self.event_reader.path().to_path_buf())
                        });

                    match robot_service.wait_for_response(&events_path) {
                        Ok(Some(response)) => {
                            info!(
                                response = %response,
                                "Received human.response — continuing loop"
                            );
                            context.insert(
                                "outcome".to_string(),
                                Value::String("response".to_string()),
                            );
                            context.insert("response".to_string(), Value::String(response.clone()));
                            let event = Event::new("human.response", &response);
                            if robot_service.response_events_are_durable() {
                                events_arrived_during_robot_wait.extend(
                                    self.skip_consumed_robot_response_event(
                                        &events_path,
                                        &response,
                                    ),
                                );
                            } else {
                                match self.append_robot_response_event(&events_path, &event) {
                                    Ok(events) => {
                                        events_arrived_during_robot_wait.extend(events);
                                    }
                                    Err(error) => {
                                        warn!(
                                            error = %error,
                                            path = %events_path.display(),
                                            "Failed to record human.response event"
                                        );
                                    }
                                }
                            }
                            response_event = Some(event);
                        }
                        Ok(None) => {
                            warn!(
                                timeout_secs = robot_service.timeout_secs(),
                                "Human response timeout — injecting human.timeout event"
                            );
                            context.insert(
                                "outcome".to_string(),
                                Value::String("timeout".to_string()),
                            );
                            context.insert(
                                "timeout_seconds".to_string(),
                                Value::from(robot_service.timeout_secs()),
                            );
                            let timeout_event = Event::new(
                                "human.timeout",
                                format!(
                                    "No response after {}s. Original question: {}",
                                    robot_service.timeout_secs(),
                                    payload
                                ),
                            );
                            response_event = Some(timeout_event);
                        }
                        Err(e) => {
                            warn!(
                                error = %e,
                                "Error waiting for human response — injecting human.timeout event"
                            );
                            context.insert(
                                "outcome".to_string(),
                                Value::String("wait_error".to_string()),
                            );
                            context.insert("error".to_string(), Value::String(e.to_string()));
                            let timeout_event = Event::new(
                                "human.timeout",
                                format!(
                                    "Error waiting for response: {}. Original question: {}",
                                    e, payload
                                ),
                            );
                            response_event = Some(timeout_event);
                        }
                    }
                }
            } else {
                debug!(
                    "human.interact event detected but no robot service active — passing through"
                );
                context.insert(
                    "outcome".to_string(),
                    Value::String("no_robot_service".to_string()),
                );
            }

            human_interact_context = Some(Value::Object(context));
        }

        let intervening_count = events_arrived_during_robot_wait.len();
        for (index, event) in events_arrived_during_robot_wait.into_iter().enumerate() {
            let payload = &event.payload;

            if let Some(blocked) = self.gate_event(event.topic.as_str(), payload) {
                validated_events.push(blocked);
                continue;
            }

            if !cancellation_topic.is_empty() && event.topic.as_str() == cancellation_topic {
                info!(
                    payload = %payload,
                    "loop.cancel event detected during robot wait — scheduling graceful termination"
                );
                self.state.cancellation_requested = true;
                had_promise_events = true;
                continue;
            }

            if event.topic.as_str() == "human.guidance" {
                self.state.unacknowledged_guidance.push(payload.clone());
                validated_events.push(event);
                continue;
            }

            if event.topic.as_str() == "human.guidance.ack" {
                info!(
                    payload = %payload,
                    guidance_count = self.state.unacknowledged_guidance.len(),
                    "human.guidance acknowledged during robot wait"
                );
                self.state.unacknowledged_guidance.clear();
                validated_events.push(event);
                continue;
            }

            if event.topic.as_str() == completion_topic {
                had_promise_events = true;
                if index + 1 == intervening_count {
                    self.state.completion_requested = true;
                    self.diagnostics.log_orchestration(
                        self.state.iteration,
                        "jsonl",
                        crate::diagnostics::OrchestrationEvent::EventPublished {
                            topic: event.topic.to_string(),
                        },
                    );
                    info!(
                        topic = %event.topic,
                        "Completion event detected during robot wait"
                    );
                } else {
                    warn!(
                        topic = %event.topic,
                        index = index,
                        total_events = intervening_count,
                        "Completion event during robot wait ignored because it was not the last event"
                    );
                }
                continue;
            }

            validated_events.push(event);
        }

        let restart_requested = validated_events.iter().any(Self::is_restart_request_event)
            || response_event
                .as_ref()
                .is_some_and(Self::is_restart_request_event);
        if restart_requested {
            self.mark_restart_requested("human_text");
        }

        // Track whether any events will be published (before the loop consumes them).
        let had_events = !validated_events.is_empty();
        let had_plan_events = validated_events
            .iter()
            .any(|event| event.topic.as_str().starts_with("plan."));

        // Publish validated events to the bus.
        // Ralph is always registered with subscribe("*"), so every event has at least
        // one subscriber. Events without a specific hat subscriber are "orphaned" —
        // Ralph handles them as the universal fallback.
        for event in validated_events {
            // Record topic for event chain validation
            self.state.record_event(&event);

            self.diagnostics.log_orchestration(
                self.state.iteration,
                "jsonl",
                crate::diagnostics::OrchestrationEvent::EventPublished {
                    topic: event.topic.to_string(),
                },
            );

            if !self.registry.has_subscriber(event.topic.as_str()) {
                has_orphans = true;
            }

            debug!(
                topic = %event.topic,
                "Publishing event from JSONL"
            );
            self.bus.publish(event);
        }

        // Publish human.response event if one was received during blocking
        if let Some(response) = response_event {
            self.state.record_event(&response);
            info!(
                topic = %response.topic,
                "Publishing human.response event from robot service"
            );
            self.bus.publish(response);
        }

        Ok((
            ProcessedEvents {
                had_events,
                had_plan_events,
                human_interact_context,
                has_orphans,
                had_promise_events,
            },
            passing_wave_events,
        ))
    }

    fn append_robot_response_event(
        &mut self,
        events_path: &Path,
        event: &Event,
    ) -> std::io::Result<Vec<Event>> {
        if let Some(parent) = events_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let reader_position = self.event_reader.position();
        let before_len = std::fs::metadata(events_path)
            .map(|metadata| metadata.len())
            .unwrap_or(0);
        let line = Self::serialize_jsonl_event(event)?;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(events_path)?;
        writeln!(file, "{line}")?;
        file.flush()?;
        let after_len = std::fs::metadata(events_path)?.len();

        if self.event_reader.path() == events_path && self.event_reader.position() == before_len {
            self.event_reader.set_position(after_len);
            return Ok(Vec::new());
        }

        if self.event_reader.path() == events_path && reader_position < before_len {
            let intervening_events =
                Self::read_jsonl_events_between(events_path, reader_position, before_len)?;
            self.event_reader.set_position(after_len);
            return Ok(intervening_events);
        }

        Ok(Vec::new())
    }

    fn serialize_jsonl_event(event: &Event) -> std::io::Result<String> {
        let mut value = serde_json::json!({
            "topic": event.topic.as_str(),
            "payload": event.payload,
            "ts": chrono::Utc::now().to_rfc3339(),
        });

        if let Some(wave_id) = &event.wave_id {
            value["wave_id"] = Value::String(wave_id.clone());
        }
        if let Some(wave_index) = event.wave_index {
            value["wave_index"] = Value::from(wave_index);
        }
        if let Some(wave_total) = event.wave_total {
            value["wave_total"] = Value::from(wave_total);
        }

        serde_json::to_string(&value).map_err(std::io::Error::other)
    }

    fn skip_consumed_robot_response_event(
        &mut self,
        events_path: &Path,
        response: &str,
    ) -> Vec<Event> {
        if self.event_reader.path() != events_path {
            return Vec::new();
        }

        let Ok(mut file) = std::fs::File::open(events_path) else {
            return Vec::new();
        };
        let mut current_pos = self.event_reader.position();
        if file.seek(SeekFrom::Start(current_pos)).is_err() {
            return Vec::new();
        }

        let mut intervening_events = Vec::new();
        let reader = BufReader::new(file);
        for line in reader.lines() {
            let Ok(line) = line else {
                return intervening_events;
            };
            current_pos += line.len() as u64 + 1;

            if line.trim().is_empty() {
                continue;
            }

            let Ok(event) = serde_json::from_str::<crate::event_reader::Event>(&line) else {
                continue;
            };
            if event.topic == "human.response" && event.payload.as_deref() == Some(response) {
                self.event_reader.set_position(current_pos);
                return intervening_events;
            }
            intervening_events.push(event.into());
        }
        intervening_events
    }

    fn read_jsonl_events_between(
        events_path: &Path,
        start: u64,
        end: u64,
    ) -> std::io::Result<Vec<Event>> {
        let mut file = std::fs::File::open(events_path)?;
        file.seek(SeekFrom::Start(start))?;

        let reader = BufReader::new(file);
        let mut current_pos = start;
        let mut events = Vec::new();
        for line in reader.lines() {
            let line = line?;
            current_pos += line.len() as u64 + 1;
            if current_pos > end {
                break;
            }
            if line.trim().is_empty() {
                continue;
            }
            if let Ok(event) = serde_json::from_str::<crate::event_reader::Event>(&line) {
                events.push(event.into());
            }
        }
        Ok(events)
    }

    /// Process events from JSONL, partitioning wave events from regular events.
    ///
    /// Wave events (those with `wave_id` set and targeting a concurrent hat) are
    /// extracted and returned separately. Regular events go through the full
    /// backpressure pipeline via `process_parse_result`.
    pub fn process_events_from_jsonl_with_waves(
        &mut self,
    ) -> std::io::Result<ProcessedEventsWithWaves> {
        self.process_events_from_jsonl_with_waves_and_scope(None)
    }

    /// Process merged wave result events from JSONL, attributing scope
    /// enforcement to `worker_hat_id` instead of the previously active hat
    /// (for example, a script dispatcher hat that emitted the wave).
    pub fn process_wave_results_from_jsonl(
        &mut self,
        worker_hat_id: &HatId,
    ) -> std::io::Result<ProcessedEventsWithWaves> {
        self.process_events_from_jsonl_with_waves_and_scope(Some(std::slice::from_ref(
            worker_hat_id,
        )))
    }

    /// Process merged events from a heterogeneous parallel hat batch,
    /// attributing scope enforcement to `batch_hat_ids` instead of the
    /// previously active hat.
    pub fn process_parallel_hat_results_from_jsonl(
        &mut self,
        batch_hat_ids: &[HatId],
    ) -> std::io::Result<ProcessedEventsWithWaves> {
        self.process_events_from_jsonl_with_waves_and_scope(Some(batch_hat_ids))
    }

    fn process_events_from_jsonl_with_waves_and_scope(
        &mut self,
        active_hat_override: Option<&[HatId]>,
    ) -> std::io::Result<ProcessedEventsWithWaves> {
        let result = self.event_reader.read_new_events()?;

        // Partition: wave dispatch events vs regular events.
        // Only events that target a concurrent hat (concurrency > 1) are wave dispatches.
        // Wave *results* (e.g. review.done) have wave_id set but should be treated as
        // regular events so they reach the bus and trigger downstream hats (e.g. aggregator).
        //
        // Uses find_by_trigger + get_config — the same resolution path as
        // detect_wave_events — to ensure partition and detection agree.
        let (wave_events, regular_events): (Vec<_>, Vec<_>) =
            result.events.into_iter().partition(|e| {
                e.wave_id.is_some()
                    && self
                        .registry
                        .find_by_trigger(e.topic.as_str())
                        .and_then(|hat_id| self.registry.get_config(hat_id))
                        .is_some_and(|hat_config| hat_config.concurrency > 1)
            });

        if !wave_events.is_empty() {
            debug!(
                wave_count = wave_events.len(),
                regular_count = regular_events.len(),
                "Partitioned wave events from regular events"
            );
        }

        // Delegate regular events to the full pipeline (backpressure, scope
        // enforcement, human.interact, plan detection, etc.)
        let regular_result = crate::event_reader::ParseResult {
            events: regular_events,
            malformed: result.malformed,
        };
        let (processed, wave_events) =
            self.process_parse_result(regular_result, wave_events, active_hat_override)?;

        Ok(ProcessedEventsWithWaves {
            processed,
            wave_events,
        })
    }

    /// Checks if output contains a completion event from Ralph.
    ///
    /// Completion must be emitted as an `<event>` tag, not plain text.
    pub fn check_ralph_completion(&self, output: &str) -> bool {
        let events = EventParser::new().parse(output);
        events
            .iter()
            .any(|event| event.topic.as_str() == self.config.event_loop.completion_promise)
    }

    /// Publishes the loop.terminate system event to observers.
    ///
    /// Per spec: "Published by the orchestrator (not agents) when the loop exits."
    /// This is an observer-only event—hats cannot trigger on it.
    ///
    /// Returns the event for logging purposes.
    pub fn publish_terminate_event(&mut self, reason: &TerminationReason) -> Event {
        // Stop the robot service if it was running
        self.stop_robot_service();

        let elapsed = self.state.elapsed();
        let duration_str = format_duration(elapsed);

        let payload = format!(
            "## Reason\n{}\n\n## Status\n{}\n\n## Summary\n- Iterations: {}\n- Duration: {}\n- Exit code: {}",
            reason.as_str(),
            termination_status_text(reason),
            self.state.iteration,
            duration_str,
            reason.exit_code()
        );

        let event = Event::new("loop.terminate", &payload);

        // Publish to bus for observers (but no hat can trigger on this)
        self.bus.publish(event.clone());

        info!(
            reason = %reason.as_str(),
            iterations = self.state.iteration,
            duration = %duration_str,
            "Wrapping up: {}. {} iterations in {}.",
            reason.as_str(),
            self.state.iteration,
            duration_str
        );

        event
    }

    /// Returns the robot service's shutdown flag, if active.
    ///
    /// Signal handlers can set this flag to interrupt `wait_for_response()`
    /// without waiting for the full timeout.
    pub fn robot_shutdown_flag(&self) -> Option<Arc<AtomicBool>> {
        self.robot_service.as_ref().map(|s| s.shutdown_flag())
    }

    /// Stops the robot service if it's running.
    ///
    /// Called during loop termination to cleanly shut down the communication backend.
    fn stop_robot_service(&mut self) {
        if let Some(service) = self.robot_service.take() {
            service.stop();
        }
    }

    // -------------------------------------------------------------------------
    // Human-in-the-loop planning support
    // -------------------------------------------------------------------------

    /// Check if any event is a `user.prompt` event.
    ///
    /// Returns the first user prompt event found, or None.
    pub fn check_for_user_prompt(&self, events: &[Event]) -> Option<UserPrompt> {
        events
            .iter()
            .find(|e| e.topic.as_str() == "user.prompt")
            .map(|e| UserPrompt {
                id: Self::extract_prompt_id(&e.payload),
                text: e.payload.clone(),
            })
    }

    /// Extract a prompt ID from the event payload.
    ///
    /// Supports both XML attribute format: `<event topic="user.prompt" id="q1">...</event>`
    /// and JSON format in payload.
    fn extract_prompt_id(payload: &str) -> String {
        // Try to extract id attribute from XML-like format first
        if let Some(start) = payload.find("id=\"")
            && let Some(end) = payload[start + 4..].find('"')
        {
            return payload[start + 4..start + 4 + end].to_string();
        }

        // Fallback: generate a simple ID based on timestamp
        format!("q{}", Self::generate_prompt_id())
    }

    /// Generate a simple unique ID for prompts.
    /// Uses timestamp-based generation since uuid crate isn't available.
    fn generate_prompt_id() -> String {
        use std::time::{SystemTime, UNIX_EPOCH};
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        format!("{:x}", nanos % 0xFFFF_FFFF)
    }
}

/// A user prompt that requires human input.
///
/// Created when the agent emits a `user.prompt` event during planning.
#[derive(Debug, Clone)]
pub struct UserPrompt {
    /// Unique identifier for this prompt (e.g., "q1", "q2")
    pub id: String,
    /// The prompt/question text
    pub text: String,
}

/// Formats a duration as human-readable string.
fn format_duration(d: Duration) -> String {
    let total_secs = d.as_secs();
    let hours = total_secs / 3600;
    let minutes = (total_secs % 3600) / 60;
    let seconds = total_secs % 60;

    if hours > 0 {
        format!("{}h {}m {}s", hours, minutes, seconds)
    } else if minutes > 0 {
        format!("{}m {}s", minutes, seconds)
    } else {
        format!("{}s", seconds)
    }
}

/// Returns a human-readable status based on termination reason.
fn termination_status_text(reason: &TerminationReason) -> &'static str {
    match reason {
        TerminationReason::CompletionPromise => "All tasks completed successfully.",
        TerminationReason::MaxIterations => "Stopped at iteration limit.",
        TerminationReason::MaxScriptRuns => "Stopped at script run limit.",
        TerminationReason::MaxRuntime => "Stopped at runtime limit.",
        TerminationReason::MaxCost => "Stopped at cost limit.",
        TerminationReason::MaxTokens => "Stopped at token limit.",
        TerminationReason::ConsecutiveFailures => "Too many consecutive failures.",
        TerminationReason::LoopThrashing => {
            "Loop thrashing detected - same hat repeatedly blocked."
        }
        TerminationReason::LoopStale => {
            "Stale loop detected - same topic emitted 3+ times consecutively."
        }
        TerminationReason::LoopStalled => {
            "Loop stalled - consecutive iterations halted with no progress."
        }
        TerminationReason::ValidationFailure => "Too many consecutive malformed JSONL events.",
        TerminationReason::Stopped => "Manually stopped.",
        TerminationReason::Interrupted => "Interrupted by signal.",
        TerminationReason::RestartRequested => "Restarting by human request.",
        TerminationReason::WorkspaceGone => "Workspace directory removed externally.",
        TerminationReason::Cancelled => "Cancelled gracefully (human rejection or timeout).",
    }
}
