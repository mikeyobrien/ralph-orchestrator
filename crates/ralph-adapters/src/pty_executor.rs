//! PTY executor for running prompts with full terminal emulation.
//!
//! Spawns CLI tools in a pseudo-terminal to preserve rich TUI features like
//! colors, spinners, and animations. Supports both interactive mode (user
//! input forwarded) and observe mode (output-only).
//!
//! Key features:
//! - PTY creation via `portable-pty` for cross-platform support
//! - Idle timeout with activity tracking (output AND input reset timer)
//! - Double Ctrl+C handling (first forwards, second terminates)
//! - Raw mode management with cleanup on exit/crash
//!
//! Architecture:
//! - Uses `tokio::select!` for non-blocking I/O multiplexing
//! - Spawns separate tasks for PTY output and user input
//! - Enables responsive Ctrl+C handling even when PTY is idle

// Exit codes and PIDs are always within i32 range in practice
#![allow(clippy::cast_possible_wrap)]

use crate::agy_stream::{AgySessionState, AgyStreamParser, dispatch_agy_stream_event};
use crate::claude_stream::{
    ClaudeSessionMetrics, ClaudeStreamEvent, ClaudeStreamParser, ContentBlock, UserContentBlock,
};
use crate::cli_backend::{CliBackend, OutputFormat};
use crate::copilot_stream::{
    CopilotStreamEvent, CopilotStreamParser, CopilotStreamState, dispatch_copilot_stream_event,
};
use crate::opencode_stream::{
    OpenCodeSessionMetrics, OpenCodeStreamParser, dispatch_opencode_stream_event,
};
use crate::pi_family::PiFamilySessionState;
use crate::stall_detector::{ProgressWatchdog, StallTrigger, WatchdogStreamHandler};
use crate::stream_handler::{QuietStreamHandler, SessionResult, StreamHandler};
#[cfg(unix)]
use nix::sys::signal::{Signal, kill};
#[cfg(unix)]
use nix::unistd::Pid;
use portable_pty::{CommandBuilder, PtyPair, PtySize, native_pty_system};
use ralph_core::StallDetectionConfig;
use std::io::{self, Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, warn};

/// Result of a PTY execution.
#[derive(Debug)]
pub struct PtyExecutionResult {
    /// The accumulated output (ANSI sequences preserved).
    pub output: String,
    /// The ANSI-stripped output for event parsing.
    pub stripped_output: String,
    /// Extracted text content from NDJSON stream (for Claude's stream-json output).
    /// When Claude outputs `--output-format stream-json`, event tags like
    /// `<event topic="...">` are inside JSON string values. This field contains
    /// the extracted text content for proper event parsing.
    /// Empty for non-JSON backends (use `stripped_output` instead).
    pub extracted_text: String,
    /// Whether the process exited successfully.
    pub success: bool,
    /// The exit code if available.
    pub exit_code: Option<i32>,
    /// How the process was terminated.
    pub termination: TerminationType,
    /// Total session cost in USD, if available from stream metadata.
    pub total_cost_usd: f64,
    /// Peak live input tokens observed for the session. This already includes
    /// backend-reported cache tokens when they occupy the live context window.
    pub input_tokens: u64,
    /// Total output tokens in the session.
    pub output_tokens: u64,
    /// Cache-read tokens reported separately for display/cost diagnostics; do
    /// not add to `input_tokens` when computing context utilization.
    pub cache_read_tokens: u64,
    /// Cache-write tokens reported separately for display/cost diagnostics; do
    /// not add to `input_tokens` when computing context utilization.
    pub cache_write_tokens: u64,
    /// Protocol-mismatch error surfaced when a successful Pi-family process
    /// produced no usable signal or no recoverable assistant text. `None` on a
    /// clean stream or a failed process. When `Some`, `success` is `false`.
    pub protocol_error: Option<String>,
    /// Number of turns reported by the session (0 when unknown).
    pub num_turns: u32,
    /// Context window from the session result: the stream-reported window
    /// when the backend reports one, otherwise the executor's configured
    /// ceiling. `0` when the session produced no result.
    pub context_window: u64,
    /// Native engine stall trigger if terminated for making no progress.
    pub stall: Option<StallTrigger>,
}

/// How the PTY process was terminated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminationType {
    /// Process exited naturally.
    Natural,
    /// Terminated due to idle timeout.
    IdleTimeout,
    /// Terminated due to wall-clock execution timeout.
    WallTimeout,
    /// Terminated by the native engine stall detector.
    Stalled,
    /// Terminated by user (double Ctrl+C).
    UserInterrupt,
    /// Force killed by user (Ctrl+\).
    ForceKill,
}

/// Configuration for PTY execution.
#[derive(Debug, Clone)]
pub struct PtyConfig {
    /// Enable interactive mode (forward user input).
    pub interactive: bool,
    /// Idle timeout in seconds (0 = disabled).
    pub idle_timeout_secs: u32,
    /// Terminal width.
    pub cols: u16,
    /// Terminal height.
    pub rows: u16,
    /// Workspace root directory for command execution.
    /// This is captured at startup to avoid `current_dir()` failures when the
    /// working directory no longer exists (e.g., in E2E test workspaces).
    pub workspace_root: std::path::PathBuf,
}

impl Default for PtyConfig {
    fn default() -> Self {
        Self {
            interactive: true,
            idle_timeout_secs: 30,
            cols: 80,
            rows: 24,
            workspace_root: std::env::current_dir()
                .unwrap_or_else(|_| std::path::PathBuf::from(".")),
        }
    }
}

impl PtyConfig {
    /// Creates config from environment, falling back to defaults.
    pub fn from_env() -> Self {
        let cols = std::env::var("COLUMNS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(80);
        let rows = std::env::var("LINES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(24);

        Self {
            cols,
            rows,
            ..Default::default()
        }
    }

    /// Sets the workspace root directory.
    pub fn with_workspace_root(mut self, root: impl Into<std::path::PathBuf>) -> Self {
        self.workspace_root = root.into();
        self
    }
}

/// State machine for double Ctrl+C detection.
#[derive(Debug)]
pub struct CtrlCState {
    /// When the first Ctrl+C was pressed (if any).
    first_press: Option<Instant>,
    /// Window duration for double-press detection.
    window: Duration,
}

/// Action to take after handling Ctrl+C.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CtrlCAction {
    /// Forward the Ctrl+C to Claude and start/restart the window.
    ForwardAndStartWindow,
    /// Terminate Claude (second Ctrl+C within window).
    Terminate,
}

impl CtrlCState {
    /// Creates a new Ctrl+C state tracker.
    pub fn new() -> Self {
        Self {
            first_press: None,
            window: Duration::from_secs(1),
        }
    }

    /// Handles a Ctrl+C keypress and returns the action to take.
    pub fn handle_ctrl_c(&mut self, now: Instant) -> CtrlCAction {
        match self.first_press {
            Some(first) if now.duration_since(first) < self.window => {
                // Second Ctrl+C within window - terminate
                self.first_press = None;
                CtrlCAction::Terminate
            }
            _ => {
                // First Ctrl+C or window expired - forward and start window
                self.first_press = Some(now);
                CtrlCAction::ForwardAndStartWindow
            }
        }
    }
}

impl Default for CtrlCState {
    fn default() -> Self {
        Self::new()
    }
}

/// Executor for running prompts in a pseudo-terminal.
pub struct PtyExecutor {
    deadline: Option<Instant>,
    backend: CliBackend,
    config: PtyConfig,
    // Channel ends for TUI integration
    output_tx: mpsc::UnboundedSender<Vec<u8>>,
    output_rx: Option<mpsc::UnboundedReceiver<Vec<u8>>>,
    input_tx: Option<mpsc::UnboundedSender<Vec<u8>>>,
    input_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    control_tx: Option<mpsc::UnboundedSender<crate::pty_handle::ControlCommand>>,
    control_rx: mpsc::UnboundedReceiver<crate::pty_handle::ControlCommand>,
    // Termination notification for TUI
    terminated_tx: watch::Sender<bool>,
    terminated_rx: Option<watch::Receiver<bool>>,
    // Explicit TUI mode flag - set via set_tui_mode() when TUI is connected.
    // This replaces the previous inference via output_rx.is_none() which broke
    // after the streaming refactor (handle() is no longer called in TUI mode).
    tui_mode: bool,
    // Resolved context-window ceiling in tokens. Threaded into SessionResult
    // so downstream renderers can compute the `Context: NN% (KK/200K)` suffix.
    // Defaults to 0 (suppresses the suffix when unset by the caller).
    context_window: u64,
    // Optional intra-iteration stall detection configuration.
    stall_detection: Option<StallDetectionConfig>,
}

impl PtyExecutor {
    /// Reset the wall-clock deadline when this executor starts a new turn.
    pub fn set_wall_limit(&mut self, limit: Duration) {
        self.deadline = Some(Instant::now() + limit);
    }

    /// Clear any previously configured wall-clock deadline.
    pub fn clear_wall_limit(&mut self) {
        self.deadline = None;
    }

    /// Returns the soonest timeout duration and whether it is the wall-clock limit.
    fn next_timeout(&self, idle: Option<Duration>, activity: Instant) -> Option<(Duration, bool)> {
        let now = Instant::now();
        match (idle.map(|d| activity + d), self.deadline) {
            (Some(idle_at), Some(wall_at)) if wall_at <= idle_at => {
                Some((wall_at.saturating_duration_since(now), true))
            }
            (Some(idle_at), _) => Some((idle_at.saturating_duration_since(now), false)),
            (None, Some(wall_at)) => Some((wall_at.saturating_duration_since(now), true)),
            (None, None) => None,
        }
    }

    #[cfg(test)]
    fn remaining(&self, idle: Option<Duration>, activity: Instant) -> Option<Duration> {
        self.next_timeout(idle, activity).map(|(d, _)| d)
    }

    /// Creates a new PTY executor with the given backend and configuration.
    pub fn new(backend: CliBackend, config: PtyConfig) -> Self {
        let (output_tx, output_rx) = mpsc::unbounded_channel();
        let (input_tx, input_rx) = mpsc::unbounded_channel();
        let (control_tx, control_rx) = mpsc::unbounded_channel();
        let (terminated_tx, terminated_rx) = watch::channel(false);

        Self {
            deadline: None,
            backend,
            config,
            output_tx,
            output_rx: Some(output_rx),
            input_tx: Some(input_tx),
            input_rx,
            control_tx: Some(control_tx),
            control_rx,
            terminated_tx,
            terminated_rx: Some(terminated_rx),
            tui_mode: false,
            context_window: 0,
            stall_detection: None,
        }
    }

    /// Enables or updates native intra-iteration stall detection.
    pub fn set_stall_detection(&mut self, config: Option<StallDetectionConfig>) {
        self.stall_detection = config;
    }

    /// Sets the resolved context-window ceiling (tokens) for this run.
    ///
    /// Callers compute this via `ralph_core::resolve_context_window` so that an
    /// explicit user override wins over the backend default. Threaded into
    /// `SessionResult.context_window` for downstream display.
    pub fn set_context_window(&mut self, context_window: u64) {
        self.context_window = context_window;
    }

    /// Sets the TUI mode flag.
    ///
    /// When TUI mode is enabled, PTY output is sent to the TUI channel instead of
    /// being written directly to stdout. This flag must be set before calling any
    /// of the run methods when using the TUI.
    ///
    /// # Arguments
    /// * `enabled` - Whether TUI mode should be active
    pub fn set_tui_mode(&mut self, enabled: bool) {
        self.tui_mode = enabled;
    }

    /// Updates the backend configuration for this executor.
    ///
    /// This allows switching backends between iterations without recreating
    /// the entire executor. Critical for hat-level backend configuration support.
    ///
    /// # Arguments
    /// * `backend` - The new backend configuration to use
    pub fn set_backend(&mut self, backend: CliBackend) {
        self.backend = backend;
    }

    /// Returns a handle for TUI integration.
    ///
    /// Can only be called once - panics if called multiple times.
    pub fn handle(&mut self) -> crate::pty_handle::PtyHandle {
        crate::pty_handle::PtyHandle {
            output_rx: self.output_rx.take().expect("handle() already called"),
            input_tx: self.input_tx.take().expect("handle() already called"),
            control_tx: self.control_tx.take().expect("handle() already called"),
            terminated_rx: self.terminated_rx.take().expect("handle() already called"),
        }
    }

    /// Spawns Claude in a PTY and returns the PTY pair, child process, stdin input, and temp file.
    ///
    /// The temp file is returned to keep it alive for the duration of execution.
    /// For large prompts (>7000 chars), Claude is instructed to read from a temp file.
    /// If the temp file is dropped before Claude reads it, the file is deleted and Claude hangs.
    ///
    /// The stdin_input is returned so callers can write it to the PTY after taking the writer.
    /// This is necessary because `take_writer()` can only be called once per PTY.
    fn spawn_pty(
        &self,
        prompt: &str,
    ) -> io::Result<(
        PtyPair,
        Box<dyn portable_pty::Child + Send>,
        Option<String>,
        Option<tempfile::NamedTempFile>,
    )> {
        let pty_system = native_pty_system();

        let pair = pty_system
            .openpty(PtySize {
                rows: self.config.rows,
                cols: self.config.cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| io::Error::other(e.to_string()))?;

        // Build the command. For non-interactive PTY mode with large prompts,
        // force arg mode because the PTY line discipline limits canonical
        // input to ~4 KB per line. Large prompts (30-50 KB+) deadlock when
        // written through PTY stdin. By forcing arg mode, the prompt is passed
        // as a command argument (or via temp file for prompts > 7000 chars),
        // bypassing the PTY input path entirely.  See #280.
        let use_pty_safe = !self.config.interactive && prompt.len() > 4000;
        let (cmd, args, stdin_input, temp_file) = if use_pty_safe {
            self.backend.build_command_pty(prompt)
        } else {
            self.backend.build_command(prompt, self.config.interactive)
        };

        let mut cmd_builder = CommandBuilder::new(&cmd);
        cmd_builder.args(&args);

        // Set explicit working directory from config (captured at startup to avoid
        // current_dir() failures when workspace no longer exists)
        cmd_builder.cwd(&self.config.workspace_root);

        cmd_builder.env("TERM", "xterm-256color");
        crate::runtime_env::apply_child_env(
            &mut cmd_builder,
            &self.config.workspace_root,
            &self.backend.env_vars,
        );
        let child = pair
            .slave
            .spawn_command(cmd_builder)
            .map_err(|e| io::Error::other(e.to_string()))?;

        // Return stdin_input so callers can write it after taking the writer
        Ok((pair, child, stdin_input, temp_file))
    }

    // A blocking read must not delay the interrupt/timeout select loop.
    // Mirror bytes to the TUI before sending them to the bounded output queue.
    fn spawn_output_reader(
        &self,
        mut reader: Box<dyn Read + Send>,
        stop: &Arc<AtomicBool>,
        mode: ReaderMode,
    ) -> mpsc::Receiver<OutputEvent> {
        let (output_tx, output_rx) = mpsc::channel::<OutputEvent>(256);
        let stop = Arc::clone(stop);
        let tui_output_tx = self.tui_mode.then(|| self.output_tx.clone());
        let delay = match mode {
            ReaderMode::Observe => Duration::from_millis(10),
            ReaderMode::Interactive => Duration::from_millis(1),
        };

        debug!(?mode, "Spawning PTY output reader thread");
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];

            loop {
                if stop.load(Ordering::SeqCst) {
                    debug!("PTY reader: termination requested");
                    break;
                }

                match reader.read(&mut buf) {
                    Ok(0) => {
                        debug!("PTY reader: EOF");
                        let _ = output_tx.blocking_send(OutputEvent::Eof);
                        break;
                    }
                    Ok(n) => {
                        let data = buf[..n].to_vec();
                        // Send to TUI channel if connected
                        if let Some(ref tx) = tui_output_tx {
                            let _ = tx.send(data.clone());
                        }
                        // Send to main loop
                        if output_tx.blocking_send(OutputEvent::Data(data)).is_err() {
                            break;
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        std::thread::sleep(delay);
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) => {
                        match mode {
                            ReaderMode::Observe => debug!(error = %e, "PTY reader error"),
                            ReaderMode::Interactive => warn!("PTY output reader: error - {}", e),
                        }
                        let _ = output_tx.blocking_send(OutputEvent::Error(e.to_string()));
                        break;
                    }
                }
            }
        });
        output_rx
    }

    /// Runs in observe mode (output-only, no input forwarding).
    ///
    /// This is an async function that listens for interrupt signals via the shared
    /// `interrupt_rx` watch channel from the event loop.
    /// Uses a separate thread for blocking PTY reads and tokio::select! for signal handling.
    ///
    /// Returns when the process exits, idle timeout triggers, or interrupt is received.
    ///
    /// # Arguments
    /// * `prompt` - The prompt to execute
    /// * `interrupt_rx` - Watch channel receiver for interrupt signals from the event loop
    ///
    /// # Errors
    ///
    /// Returns an error if PTY allocation fails, the command cannot be spawned,
    /// or an I/O error occurs during output handling.
    pub async fn run_observe(
        &self,
        prompt: &str,
        interrupt_rx: tokio::sync::watch::Receiver<bool>,
    ) -> io::Result<PtyExecutionResult> {
        self.observe::<QuietStreamHandler>(prompt, interrupt_rx, None)
            .await
    }

    /// Runs in observe mode with streaming event handling for JSON output.
    ///
    /// When the backend's output format is `StreamJson`, this method parses
    /// NDJSON lines and dispatches events to the provided handler for real-time
    /// display. For `Text` format, behaves identically to `run_observe`.
    ///
    /// # Arguments
    /// * `prompt` - The prompt to execute
    /// * `interrupt_rx` - Watch channel receiver for interrupt signals
    /// * `handler` - Handler to receive streaming events
    ///
    /// # Errors
    ///
    /// Returns an error if PTY allocation fails, the command cannot be spawned,
    /// or an I/O error occurs during output handling.
    pub async fn run_observe_streaming<H: StreamHandler>(
        &self,
        prompt: &str,
        interrupt_rx: tokio::sync::watch::Receiver<bool>,
        handler: &mut H,
    ) -> io::Result<PtyExecutionResult> {
        self.observe(prompt, interrupt_rx, Some(handler)).await
    }

    async fn observe<H: StreamHandler>(
        &self,
        prompt: &str,
        mut interrupt_rx: watch::Receiver<bool>,
        handler: Option<&mut H>,
    ) -> io::Result<PtyExecutionResult> {
        let mut stream = handler.map(|handler| PtyStream::new(self, handler));
        // Keep temp_file alive for the duration of execution (large prompts use temp files)
        let (pair, mut child, stdin_input, _temp_file) = self.spawn_pty(prompt)?;

        let reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| io::Error::other(e.to_string()))?;

        // Write stdin input if present (for stdin prompt mode)
        if let Some(ref input) = stdin_input {
            // Small delay to let process initialize
            tokio::time::sleep(Duration::from_millis(100)).await;
            let mut writer = pair
                .master
                .take_writer()
                .map_err(|e| io::Error::other(e.to_string()))?;
            writer.write_all(input.as_bytes())?;
            writer.write_all(b"\n")?;
            writer.flush()?;
        }

        // Drop the slave to signal EOF when master closes
        drop(pair.slave);

        let mut output = Vec::new();
        let start_time = Instant::now();
        let timeout_duration = if !self.config.interactive || self.config.idle_timeout_secs == 0 {
            None
        } else {
            Some(Duration::from_secs(u64::from(
                self.config.idle_timeout_secs,
            )))
        };

        let mut termination = TerminationType::Natural;
        let mut stall_trigger: Option<StallTrigger> = None;
        let mut last_activity = Instant::now();

        let should_terminate = Arc::new(AtomicBool::new(false));
        let mut output_rx =
            self.spawn_output_reader(reader, &should_terminate, ReaderMode::Observe);

        let status = loop {
            let next_timeout = self.next_timeout(timeout_duration, last_activity);
            let is_wall_timeout = next_timeout.is_some_and(|(_, is_wall)| is_wall);
            tokio::select! {
                _ = interrupt_rx.changed() => {
                    if *interrupt_rx.borrow() {
                        debug!("Interrupt received in observe mode, terminating");
                        termination = TerminationType::UserInterrupt;
                        should_terminate.store(true, Ordering::SeqCst);
                        let _ = self.terminate_child(&mut child, true).await;
                        break None;
                    }
                }
                event = output_rx.recv() => match event {
                    Some(OutputEvent::Data(data)) => {
                        if let Some(stream) = &mut stream {
                            output.extend_from_slice(&data);
                            last_activity = Instant::now();
                            stream.push(&data, ReadPhase::Normal);
                            if let Some(trigger) = stream.take_stall() {
                                warn!(
                                    trigger = %trigger,
                                    "Engine stall detector halted PTY execution, terminating process group"
                                );
                                stall_trigger = Some(trigger);
                                termination = TerminationType::Stalled;
                                should_terminate.store(true, Ordering::SeqCst);
                                self.terminate_child(&mut child, true).await?;
                                break None;
                            }
                        } else {
                            append_raw_output(&mut output, &data, self.tui_mode)?;
                            last_activity = Instant::now();
                        }
                    }
                    Some(OutputEvent::Eof) | None => {
                        debug!("Output channel closed");
                        if let Some(stream) = &mut stream {
                            stream.flush_line();
                        }
                        break None;
                    }
                    Some(OutputEvent::Error(e)) => {
                        debug!(error = %e, "Reader thread reported error");
                        if let Some(stream) = &mut stream {
                            stream.handler.on_error(&e);
                        }
                        break None;
                    }
                },
                _ = async {
                    match next_timeout {
                        Some((timeout, _)) => tokio::time::sleep(timeout).await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    if is_wall_timeout {
                        warn!("Wall-clock timeout triggered");
                        termination = TerminationType::WallTimeout;
                    } else {
                        warn!(timeout_secs = self.config.idle_timeout_secs, "Idle timeout triggered");
                        termination = TerminationType::IdleTimeout;
                    }
                    should_terminate.store(true, Ordering::SeqCst);
                    self.terminate_child(&mut child, true).await?;
                    break None;
                }
            }

            if let Some(status) = child
                .try_wait()
                .map_err(|e| io::Error::other(e.to_string()))?
            {
                debug!(exit_status = ?status, exit_code = status.exit_code(), "Child process exited");
                drain_output(&mut output_rx, |data, phase| {
                    if let Some(stream) = &mut stream {
                        output.extend_from_slice(data);
                        stream.push(data, phase);
                        Ok(())
                    } else {
                        append_raw_output(&mut output, data, self.tui_mode)
                    }
                })
                .await?;
                if let Some(stream) = &mut stream {
                    stream.flush_line();
                }
                break Some(status);
            }
        };

        let status = if status.is_some() {
            status
        } else {
            should_terminate.store(true, Ordering::SeqCst);
            self.wait_for_exit(&mut child, Some(Duration::from_secs(2)), &mut interrupt_rx)
                .await?
        };

        let (success, exit_code, final_termination) = match status {
            Some(s) => {
                let code = s.exit_code() as i32;
                (
                    s.success(),
                    Some(code),
                    resolve_termination_type(code, termination),
                )
            }
            None => {
                warn!("Timed out waiting for child to exit after termination");
                (false, None, termination)
            }
        };

        match stream {
            Some(stream) => Ok(stream.finish(
                &output,
                success && stall_trigger.is_none(),
                exit_code,
                final_termination,
                start_time,
                stall_trigger,
            )),
            None => Ok(build_result(
                &output,
                success,
                exit_code,
                final_termination,
                String::new(),
                None,
            )),
        }
    }

    /// Runs in interactive mode (bidirectional I/O).
    ///
    /// Uses `tokio::select!` for non-blocking I/O multiplexing between:
    /// 1. PTY output (from blocking reader via channel)
    /// 2. User input (from stdin thread via channel)
    /// 3. Interrupt signal from event loop
    /// 4. Idle timeout
    ///
    /// This design ensures Ctrl+C is always responsive, even when the PTY
    /// has no output (e.g., during long-running tool calls).
    ///
    /// # Arguments
    /// * `prompt` - The prompt to execute
    /// * `interrupt_rx` - Watch channel receiver for interrupt signals from the event loop
    ///
    /// # Errors
    ///
    /// Returns an error if PTY allocation fails, the command cannot be spawned,
    /// or an I/O error occurs during bidirectional communication.
    #[allow(clippy::too_many_lines)] // Complex state machine requires cohesive implementation
    pub async fn run_interactive(
        &mut self,
        prompt: &str,
        mut interrupt_rx: tokio::sync::watch::Receiver<bool>,
    ) -> io::Result<PtyExecutionResult> {
        // Keep temp_file alive for the duration of execution (large prompts use temp files)
        let (pair, mut child, stdin_input, _temp_file) = self.spawn_pty(prompt)?;

        let reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| io::Error::other(e.to_string()))?;
        let mut writer = pair
            .master
            .take_writer()
            .map_err(|e| io::Error::other(e.to_string()))?;

        // Keep master for resize operations
        let master = pair.master;

        // Drop the slave to signal EOF when master closes
        drop(pair.slave);

        // Store stdin_input for writing after reader thread starts
        let pending_stdin = stdin_input;

        let mut output = Vec::new();
        let timeout_duration = if self.config.idle_timeout_secs > 0 {
            Some(Duration::from_secs(u64::from(
                self.config.idle_timeout_secs,
            )))
        } else {
            None
        };

        let mut ctrl_c_state = CtrlCState::new();
        let mut termination = TerminationType::Natural;
        let mut last_activity = Instant::now();

        // Flag for termination request (shared with spawned tasks)
        let should_terminate = Arc::new(AtomicBool::new(false));

        let tui_connected = self.tui_mode;
        let mut output_rx =
            self.spawn_output_reader(reader, &should_terminate, ReaderMode::Interactive);

        // Spawn input reading task - ONLY when TUI is NOT connected
        // In TUI mode (observation mode), user input should not be captured from stdin.
        // The TUI has its own input handling, and raw Ctrl+C should go directly to the
        // signal handler (interrupt_rx) without racing with the stdin reader.
        let mut input_rx = if tui_connected {
            debug!("TUI connected - skipping stdin reader thread");
            None
        } else {
            let (input_tx, input_rx) = mpsc::unbounded_channel::<InputEvent>();
            let should_terminate_input = Arc::clone(&should_terminate);

            std::thread::spawn(move || {
                let mut stdin = io::stdin();
                let mut buf = [0u8; 1];

                loop {
                    if should_terminate_input.load(Ordering::SeqCst) {
                        break;
                    }

                    match stdin.read(&mut buf) {
                        Ok(0) => break, // EOF
                        Ok(1) => {
                            let byte = buf[0];
                            let event = match byte {
                                3 => InputEvent::CtrlC,          // Ctrl+C
                                28 => InputEvent::CtrlBackslash, // Ctrl+\
                                _ => InputEvent::Data(vec![byte]),
                            };
                            if input_tx.send(event).is_err() {
                                break;
                            }
                        }
                        Ok(_) => {} // Shouldn't happen with 1-byte buffer
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                        Err(_) => break,
                    }
                }
            });
            Some(input_rx)
        };

        // Write stdin input after threads are spawned (so we capture any output)
        // Give Claude's TUI a moment to initialize before sending the prompt
        if let Some(ref input) = pending_stdin {
            tokio::time::sleep(Duration::from_millis(100)).await;
            writer.write_all(input.as_bytes())?;
            writer.write_all(b"\n")?;
            writer.flush()?;
            last_activity = Instant::now();
        }

        // Main select loop - this is the key fix for blocking I/O
        // We use tokio::select! to multiplex between output, input, and timeout
        loop {
            // Check if child has exited (non-blocking check before select)
            if let Some(status) = child
                .try_wait()
                .map_err(|e| io::Error::other(e.to_string()))?
            {
                let exit_code = status.exit_code() as i32;
                debug!(exit_status = ?status, exit_code, "Child process exited");

                drain_output(&mut output_rx, |data, _| {
                    append_raw_output(&mut output, data, tui_connected)
                })
                .await?;

                should_terminate.store(true, Ordering::SeqCst);
                // Signal TUI that PTY has terminated
                let _ = self.terminated_tx.send(true);

                let final_termination = resolve_termination_type(exit_code, termination);
                // run_interactive doesn't parse JSON, so extracted_text is empty
                return Ok(build_result(
                    &output,
                    status.success(),
                    Some(exit_code),
                    final_termination,
                    String::new(),
                    None,
                ));
            }

            // Build the timeout future (or a never-completing one if disabled)
            let next_timeout = self.next_timeout(timeout_duration, last_activity);
            let is_wall_timeout = next_timeout.is_some_and(|(_, is_wall)| is_wall);
            let timeout_future = async {
                match next_timeout {
                    Some((d, _)) => tokio::time::sleep(d).await,
                    None => std::future::pending::<()>().await,
                }
            };

            tokio::select! {
                // PTY output received
                output_event = output_rx.recv() => {
                    match output_event {
                        Some(OutputEvent::Data(data)) => {
                            append_raw_output(&mut output, &data, tui_connected)?;
                            last_activity = Instant::now();
                        }
                        Some(OutputEvent::Eof) => {
                            debug!("PTY EOF received");
                            break;
                        }
                        Some(OutputEvent::Error(e)) => {
                            debug!(error = %e, "PTY read error");
                            break;
                        }
                        None => {
                            // Channel closed, reader thread exited
                            break;
                        }
                    }
                }

                // User input received (from stdin) - only active when TUI is NOT connected
                input_event = async {
                    match input_rx.as_mut() {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending().await, // Never resolves when TUI is connected
                    }
                } => {
                    match input_event {
                        Some(InputEvent::CtrlC) => {
                            match ctrl_c_state.handle_ctrl_c(Instant::now()) {
                                CtrlCAction::ForwardAndStartWindow => {
                                    // Forward Ctrl+C to Claude
                                    let _ = writer.write_all(&[3]);
                                    let _ = writer.flush();
                                    last_activity = Instant::now();
                                }
                                CtrlCAction::Terminate => {
                                    info!("Double Ctrl+C detected, terminating");
                                    termination = TerminationType::UserInterrupt;
                                    should_terminate.store(true, Ordering::SeqCst);
                                    self.terminate_child(&mut child, true).await?;
                                    break;
                                }
                            }
                        }
                        Some(InputEvent::CtrlBackslash) => {
                            info!("Ctrl+\\ detected, force killing");
                            termination = TerminationType::ForceKill;
                            should_terminate.store(true, Ordering::SeqCst);
                            self.terminate_child(&mut child, false).await?;
                            break;
                        }
                        Some(InputEvent::Data(data)) => {
                            // Forward to Claude
                            let _ = writer.write_all(&data);
                            let _ = writer.flush();
                            last_activity = Instant::now();
                        }
                        None => {
                            // Input channel closed (stdin EOF)
                            debug!("Input channel closed");
                        }
                    }
                }

                // TUI input received (convert to InputEvent for unified handling)
                tui_input = self.input_rx.recv() => {
                    if let Some(data) = tui_input {
                        match InputEvent::from_bytes(data) {
                            InputEvent::CtrlC => {
                                match ctrl_c_state.handle_ctrl_c(Instant::now()) {
                                    CtrlCAction::ForwardAndStartWindow => {
                                        let _ = writer.write_all(&[3]);
                                        let _ = writer.flush();
                                        last_activity = Instant::now();
                                    }
                                    CtrlCAction::Terminate => {
                                        info!("Double Ctrl+C detected, terminating");
                                        termination = TerminationType::UserInterrupt;
                                        should_terminate.store(true, Ordering::SeqCst);
                                        self.terminate_child(&mut child, true).await?;
                                        break;
                                    }
                                }
                            }
                            InputEvent::CtrlBackslash => {
                                info!("Ctrl+\\ detected, force killing");
                                termination = TerminationType::ForceKill;
                                should_terminate.store(true, Ordering::SeqCst);
                                self.terminate_child(&mut child, false).await?;
                                break;
                            }
                            InputEvent::Data(bytes) => {
                                let _ = writer.write_all(&bytes);
                                let _ = writer.flush();
                                last_activity = Instant::now();
                            }
                        }
                    }
                }

                // Control commands from TUI
                control_cmd = self.control_rx.recv() => {
                    if let Some(cmd) = control_cmd {
                        use crate::pty_handle::ControlCommand;
                        match cmd {
                            ControlCommand::Kill => {
                                info!("Control command: Kill");
                                termination = TerminationType::UserInterrupt;
                                should_terminate.store(true, Ordering::SeqCst);
                                self.terminate_child(&mut child, true).await?;
                                break;
                            }
                            ControlCommand::Resize(cols, rows) => {
                                debug!(cols, rows, "Control command: Resize");
                                // Resize the PTY to match TUI dimensions
                                if let Err(e) = master.resize(PtySize {
                                    rows,
                                    cols,
                                    pixel_width: 0,
                                    pixel_height: 0,
                                }) {
                                    warn!("Failed to resize PTY: {}", e);
                                }
                            }
                            ControlCommand::Skip | ControlCommand::Abort => {
                                // These are handled at orchestrator level, not here
                                debug!("Control command: {:?} (ignored at PTY level)", cmd);
                            }
                        }
                    }
                }

                // Idle or wall-clock timeout expired
                _ = timeout_future => {
                    if is_wall_timeout {
                        warn!("Wall-clock timeout triggered");
                        termination = TerminationType::WallTimeout;
                    } else {
                        warn!(
                            timeout_secs = self.config.idle_timeout_secs,
                            "Idle timeout triggered"
                        );
                        termination = TerminationType::IdleTimeout;
                    }
                    should_terminate.store(true, Ordering::SeqCst);
                    self.terminate_child(&mut child, true).await?;
                    break;
                }

                // Interrupt signal from event loop
                _ = interrupt_rx.changed() => {
                    if *interrupt_rx.borrow() {
                        debug!("Interrupt received in interactive mode, terminating");
                        termination = TerminationType::UserInterrupt;
                        should_terminate.store(true, Ordering::SeqCst);
                        self.terminate_child(&mut child, true).await?;
                        break;
                    }
                }
            }
        }

        // Ensure termination flag is set for spawned threads
        should_terminate.store(true, Ordering::SeqCst);

        // Signal TUI that PTY has terminated
        let _ = self.terminated_tx.send(true);

        // Wait for child to fully exit (interruptible + bounded)
        let status = self
            .wait_for_exit(&mut child, Some(Duration::from_secs(2)), &mut interrupt_rx)
            .await?;

        let (success, exit_code, final_termination) = match status {
            Some(s) => {
                let code = s.exit_code() as i32;
                (
                    s.success(),
                    Some(code),
                    resolve_termination_type(code, termination),
                )
            }
            None => {
                warn!("Timed out waiting for child to exit after termination");
                (false, None, termination)
            }
        };

        // run_interactive doesn't parse JSON, so extracted_text is empty
        Ok(build_result(
            &output,
            success,
            exit_code,
            final_termination,
            String::new(),
            None,
        ))
    }

    /// Terminates the child process.
    ///
    /// If `graceful` is true, sends SIGTERM and waits up to 5 seconds before SIGKILL.
    /// If `graceful` is false, sends SIGKILL immediately.
    ///
    /// This is an async function to avoid blocking the tokio runtime during the
    /// grace period wait. Previously used `std::thread::sleep` which blocked the
    /// worker thread for up to 5 seconds, making the TUI appear frozen.
    #[allow(clippy::unused_self)] // Self is conceptually the right receiver for this method
    #[allow(clippy::unused_async)] // Kept async to preserve signature parity with Unix implementation
    #[cfg(not(unix))]
    async fn terminate_child(
        &self,
        child: &mut Box<dyn portable_pty::Child + Send>,
        _graceful: bool,
    ) -> io::Result<()> {
        child.kill()
    }

    #[cfg(unix)]
    async fn terminate_child(
        &self,
        child: &mut Box<dyn portable_pty::Child + Send>,
        graceful: bool,
    ) -> io::Result<()> {
        let pid = match child.process_id() {
            Some(id) => Pid::from_raw(id as i32),
            None => return Ok(()), // Already exited
        };

        // portable-pty 0.9.0 spawns the PTY child as a session leader: it calls
        // `libc::setsid()` in the child's `pre_exec` (before exec), so the
        // child's pid is also its process-group id (`pid == pgid`). Kill the
        // whole group — not just the direct child — so OMP-spawned descendants
        // and grandchildren are reaped (PTY GAP). This mirrors
        // `cli_executor`'s `command.process_group(0)` + negative-pgid kills.
        // (portable-pty 0.9.0's `CommandBuilder` exposes no pre_spawn/
        // before_spawn hook, and setsid is already guaranteed in the child, so
        // negating the captured pid is sufficient — no extra hook required.)
        let pgid = Pid::from_raw(-pid.as_raw());

        if graceful {
            use nix::sys::wait::{Id, WaitPidFlag, WaitStatus, waitid};

            debug!(pid = %pid, "Sending SIGTERM to process group");
            let _ = kill(pgid, Signal::SIGTERM);

            // Wait up to 2s with the leader unreaped (WNOWAIT prevents PID/PGID
            // reuse), then unconditionally send SIGKILL to -pgid below so any
            // grandchild that ignored SIGTERM or outlived the leader is killed.
            let grace_period = Duration::from_secs(2);
            let start = Instant::now();
            let mut leader_gone = false;
            let mut leader_exited = false;

            while start.elapsed() < grace_period {
                match waitid(
                    Id::Pid(pid),
                    WaitPidFlag::WEXITED | WaitPidFlag::WNOHANG | WaitPidFlag::WNOWAIT,
                ) {
                    Ok(WaitStatus::StillAlive) => {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                    Ok(_) => {
                        leader_exited = true;
                        break;
                    }
                    Err(_) => {
                        leader_gone = true;
                        break;
                    }
                }
            }

            if leader_gone {
                return Ok(());
            }
            if leader_exited {
                debug!(pid = %pid, "Leader exited on SIGTERM; sending SIGKILL to process group for survivors");
            } else {
                debug!(pid = %pid, "Grace period expired, sending SIGKILL to process group");
            }
        }

        debug!(pid = %pid, "Sending SIGKILL to process group");
        let _ = kill(pgid, Signal::SIGKILL);
        Ok(())
    }

    /// Waits for the child process to exit, optionally with a timeout.
    ///
    /// This is interruptible by the shared interrupt channel from the event loop.
    /// When interrupted, returns `Ok(None)` to let the caller handle termination.
    async fn wait_for_exit(
        &self,
        child: &mut Box<dyn portable_pty::Child + Send>,
        max_wait: Option<Duration>,
        interrupt_rx: &mut tokio::sync::watch::Receiver<bool>,
    ) -> io::Result<Option<portable_pty::ExitStatus>> {
        let start = Instant::now();

        loop {
            if let Some(status) = child
                .try_wait()
                .map_err(|e| io::Error::other(e.to_string()))?
            {
                return Ok(Some(status));
            }

            if let Some(max) = max_wait
                && start.elapsed() >= max
            {
                return Ok(None);
            }

            tokio::select! {
                _ = interrupt_rx.changed() => {
                    if *interrupt_rx.borrow() {
                        debug!("Interrupt received while waiting for child exit");
                        return Ok(None);
                    }
                }
                _ = tokio::time::sleep(Duration::from_millis(50)) => {}
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum ReaderMode {
    Observe,
    Interactive,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadPhase {
    Normal,
    TimedDrain,
}

fn append_raw_output(output: &mut Vec<u8>, data: &[u8], tui_connected: bool) -> io::Result<()> {
    if !tui_connected {
        io::stdout().write_all(data)?;
        io::stdout().flush()?;
    }
    output.extend_from_slice(data);
    Ok(())
}

/// A fast child can exit before its reader delivers the last bytes. Process the
/// entire backlog before starting the bounded wait for any remaining output.
async fn drain_output(
    rx: &mut mpsc::Receiver<OutputEvent>,
    mut consume: impl FnMut(&[u8], ReadPhase) -> io::Result<()>,
) -> io::Result<()> {
    while let Ok(event) = rx.try_recv() {
        if let OutputEvent::Data(data) = event {
            consume(&data, ReadPhase::Normal)?;
        }
    }

    let deadline = Instant::now() + Duration::from_millis(200);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, rx.recv()).await {
            Ok(Some(OutputEvent::Data(data))) => consume(&data, ReadPhase::TimedDrain)?,
            Ok(Some(OutputEvent::Error(e))) => {
                debug!(error = %e, "PTY read error after exit");
                break;
            }
            Ok(Some(OutputEvent::Eof) | None) | Err(_) => break,
        }
    }
    Ok(())
}

/// Stream state lives for the whole PTY session, including the post-exit drain.
struct PtyStream<'a, H> {
    handler: &'a mut H,
    format: OutputFormat,
    context_window: u64,
    tui_mode: bool,
    line_buffer: String,
    extracted_text: String,
    completion: Option<SessionResult>,
    claude: ClaudeSessionMetrics,
    agy: AgySessionState,
    copilot: CopilotStreamState,
    opencode: OpenCodeSessionMetrics,
    family: PiFamilySessionState,
    watchdog: ProgressWatchdog,
}

impl<'a, H: StreamHandler> PtyStream<'a, H> {
    fn new(executor: &PtyExecutor, handler: &'a mut H) -> Self {
        let backend = &executor.backend;
        let mut family = PiFamilySessionState::new();
        if matches!(
            backend.output_format,
            OutputFormat::PiStreamJson | OutputFormat::OmpStreamJson
        ) {
            // Command overrides must keep the configured output identity.
            family.flavor_label = if backend.output_format == OutputFormat::OmpStreamJson {
                "OMP"
            } else {
                "Pi"
            };
            let provider = extract_cli_flag_value(&backend.args, "--provider", "-p")
                .unwrap_or_else(|| "auto".to_string());
            let model = extract_cli_flag_value(&backend.args, "--model", "-m")
                .unwrap_or_else(|| "default".to_string());
            handler.on_text(&format!(
                "{} configured: provider={provider}, model={model}\n",
                family.flavor_label
            ));
        }
        let watchdog = match executor.stall_detection.clone() {
            Some(cfg) => ProgressWatchdog::new(cfg, Some(executor.config.workspace_root.clone())),
            None => ProgressWatchdog::disabled(),
        };
        Self {
            handler,
            format: backend.output_format,
            context_window: executor.context_window,
            tui_mode: executor.tui_mode,
            line_buffer: String::new(),
            extracted_text: String::new(),
            completion: None,
            claude: ClaudeSessionMetrics::default(),
            agy: AgySessionState::new(),
            copilot: CopilotStreamState::new(),
            opencode: OpenCodeSessionMetrics::new(),
            family,
            watchdog,
        }
    }

    fn take_stall(&mut self) -> Option<StallTrigger> {
        self.watchdog.take_tripped()
    }

    fn push(&mut self, bytes: &[u8], phase: ReadPhase) {
        let Ok(mut text) = std::str::from_utf8(bytes) else {
            return;
        };
        if matches!(self.format, OutputFormat::Text | OutputFormat::Acp) {
            if self.format == OutputFormat::Text {
                self.watchdog.on_text_activity();
            }
            self.handler.on_text(text);
            return;
        }

        // Reuse one buffer even if a read spans many NDJSON records.
        let mut line = std::mem::take(&mut self.line_buffer);
        while let Some((fragment, rest)) = text.split_once('\n') {
            line.push_str(fragment);
            self.process_line(&line, phase);
            line.clear();
            text = rest;
        }
        line.push_str(text);
        self.line_buffer = line;
    }

    fn flush_line(&mut self) {
        if !self.line_buffer.is_empty() {
            let line = std::mem::take(&mut self.line_buffer);
            self.process_line(&line, ReadPhase::Normal);
        }
    }

    fn process_line(&mut self, line: &str, phase: ReadPhase) {
        let mut handler = WatchdogStreamHandler::new(self.handler, &mut self.watchdog);
        let result = match self.format {
            OutputFormat::StreamJson => ClaudeStreamParser::parse_line(line).and_then(|event| {
                dispatch_stream_event(
                    event,
                    &mut handler,
                    &mut self.extracted_text,
                    &mut self.claude,
                    self.context_window,
                )
            }),
            OutputFormat::AgyStreamJson => AgyStreamParser::parse_line(line).and_then(|event| {
                dispatch_agy_stream_event(
                    event,
                    &mut handler,
                    &mut self.extracted_text,
                    &mut self.agy,
                    self.context_window,
                )
            }),
            OutputFormat::CopilotStreamJson => {
                let result = handle_copilot_stream_line(
                    line,
                    &mut handler,
                    &mut self.extracted_text,
                    &mut self.copilot,
                );
                // `dispatch_copilot_stream_event` reports failed tools via
                // `on_error` rather than `on_tool_result`; feed the error text
                // into the watchdog so repeated failing Copilot tool calls are
                // still tracked.
                if let Some(CopilotStreamEvent::ToolExecutionComplete { data }) =
                    CopilotStreamParser::parse_line(line)
                    && !data.success
                {
                    let err_text = data.error_text().unwrap_or_default();
                    self.watchdog.on_tool_result(&data.tool_call_id, &err_text);
                }
                // Late Copilot records still reach the handler, but historically
                // do not replace the session metrics during the timed drain.
                if phase == ReadPhase::TimedDrain {
                    return;
                }
                result
            }
            OutputFormat::PiStreamJson | OutputFormat::OmpStreamJson => {
                self.family.process_line(line, &mut handler, self.tui_mode);
                None
            }
            OutputFormat::OpenCodeStreamJson => {
                if let Some(event) = OpenCodeStreamParser::parse_line(line) {
                    dispatch_opencode_stream_event(
                        event,
                        &mut handler,
                        &mut self.extracted_text,
                        &mut self.opencode,
                    );
                }
                None
            }
            OutputFormat::Text | OutputFormat::Acp => {
                unreachable!("raw text bypasses line parsing")
            }
        };
        if result.is_some() {
            self.completion = result;
        }
    }

    fn finish(
        mut self,
        output: &[u8],
        mut success: bool,
        exit_code: Option<i32>,
        termination: TerminationType,
        start_time: Instant,
        stall: Option<StallTrigger>,
    ) -> PtyExecutionResult {
        let mut protocol_error = None;
        if matches!(
            self.format,
            OutputFormat::PiStreamJson | OutputFormat::OmpStreamJson
        ) {
            let provider = self.family.stream_provider.as_deref().unwrap_or("unknown");
            let model = self.family.stream_model.as_deref().unwrap_or("unknown");
            self.handler.on_text(&format!(
                "{} stream: provider={provider}, model={model}\n",
                self.family.flavor_label
            ));

            // Only display final turn text if no deltas were displayed.
            let no_deltas = self.family.extracted_text().is_empty();
            let summary = self.family.finalize(success, start_time.elapsed());
            success = !summary.session_result.is_error && stall.is_none();
            if stall.is_none() && no_deltas && !summary.extracted_text.is_empty() {
                self.handler.on_text(&summary.extracted_text);
            }
            if stall.is_none()
                && let Some(reason) = &summary.protocol_error
            {
                self.handler.on_error(reason);
            }
            self.handler.on_complete(&summary.session_result);
            self.completion = Some(summary.session_result);
            self.extracted_text = summary.extracted_text;
            protocol_error = summary.protocol_error;
        } else if self.format == OutputFormat::OpenCodeStreamJson
            && let Some(session_result) =
                self.opencode
                    .finalize(start_time.elapsed(), success, self.context_window)
        {
            success = !session_result.is_error && stall.is_none();
            self.handler.on_complete(&session_result);
            self.completion = Some(session_result);
        }
        let mut result = build_result(
            output,
            success && stall.is_none(),
            exit_code,
            termination,
            self.extracted_text,
            self.completion.as_ref(),
        );
        result.protocol_error = protocol_error;
        result.stall = stall;
        result
    }
}

fn handle_copilot_stream_line<H: StreamHandler>(
    line: &str,
    handler: &mut H,
    extracted_text: &mut String,
    copilot_state: &mut CopilotStreamState,
) -> Option<SessionResult> {
    let event = CopilotStreamParser::parse_line(line)?;
    dispatch_copilot_stream_event(event, handler, extracted_text, copilot_state)
}

/// Input events from the user.
#[derive(Debug)]
enum InputEvent {
    /// Ctrl+C pressed.
    CtrlC,
    /// Ctrl+\ pressed.
    CtrlBackslash,
    /// Regular data to forward.
    Data(Vec<u8>),
}

impl InputEvent {
    /// Creates an InputEvent from raw bytes.
    fn from_bytes(data: Vec<u8>) -> Self {
        if data.len() == 1 {
            match data[0] {
                3 => return InputEvent::CtrlC,
                28 => return InputEvent::CtrlBackslash,
                _ => {}
            }
        }
        InputEvent::Data(data)
    }
}

/// Output events from the PTY.
#[derive(Debug)]
enum OutputEvent {
    /// Data received from PTY.
    Data(Vec<u8>),
    /// PTY reached EOF (process exited).
    Eof,
    /// Error reading from PTY.
    Error(String),
}

/// Strips ANSI escape sequences from raw bytes.
///
/// Uses `strip-ansi-escapes` for direct byte-level ANSI removal without terminal
/// emulation. This ensures ALL content is preserved regardless of output size,
/// unlike vt100's terminal simulation which can lose content that scrolls off.
fn strip_ansi(bytes: &[u8]) -> String {
    let stripped = strip_ansi_escapes::strip(bytes);
    String::from_utf8_lossy(&stripped).into_owned()
}

/// Determines the final termination type, accounting for SIGINT exit code.
///
/// Exit code 130 indicates the process was killed by SIGINT (Ctrl+C forwarded to PTY).
fn resolve_termination_type(exit_code: i32, default: TerminationType) -> TerminationType {
    if exit_code == 130 {
        info!("Child process killed by SIGINT");
        TerminationType::UserInterrupt
    } else {
        default
    }
}

fn extract_cli_flag_value(args: &[String], long_flag: &str, short_flag: &str) -> Option<String> {
    for (i, arg) in args.iter().enumerate() {
        if arg == long_flag || arg == short_flag {
            if let Some(value) = args.get(i + 1)
                && !value.starts_with('-')
            {
                return Some(value.clone());
            }
            continue;
        }

        if let Some(value) = arg.strip_prefix(&format!("{long_flag}="))
            && !value.is_empty()
        {
            return Some(value.to_string());
        }

        if let Some(value) = arg.strip_prefix(&format!("{short_flag}="))
            && !value.is_empty()
        {
            return Some(value.to_string());
        }
    }

    None
}

/// Dispatches a Claude stream event to the appropriate handler method.
///
/// Also accumulates text content into `extracted_text` for event parsing, and
/// updates `state` with per-turn token usage so the final `SessionResult`
/// reflects peak live-context sizes.
///
/// Returns `Some(SessionResult)` when the event is `Result` — the caller
/// persists it to feed `build_result`. Returns `None` for all other events.
fn dispatch_stream_event<H: StreamHandler>(
    event: ClaudeStreamEvent,
    handler: &mut H,
    extracted_text: &mut String,
    state: &mut ClaudeSessionMetrics,
    context_window: u64,
) -> Option<SessionResult> {
    let session_result = state.observe(&event, context_window);
    match event {
        ClaudeStreamEvent::System { .. } => {
            // Session initialization - could log in verbose mode but not user-facing
            None
        }
        ClaudeStreamEvent::Assistant { message, .. } => {
            for block in message.content {
                match block {
                    ContentBlock::Text { text } => {
                        handler.on_text(&text);
                        // Accumulate text for event parsing
                        extracted_text.push_str(&text);
                        extracted_text.push('\n');
                    }
                    ContentBlock::ToolUse { name, id, input } => {
                        handler.on_tool_call(&name, &id, &input)
                    }
                }
            }
            None
        }
        ClaudeStreamEvent::User { message } => {
            for block in message.content {
                match block {
                    UserContentBlock::ToolResult {
                        tool_use_id,
                        content,
                    } => {
                        handler.on_tool_result(&tool_use_id, &content);
                    }
                }
            }
            None
        }
        ClaudeStreamEvent::Result { is_error, .. } => {
            if is_error {
                handler.on_error("Session ended with error");
            }
            if let Some(result) = &session_result {
                handler.on_complete(result);
            }
            session_result
        }
    }
}

/// Builds a `PtyExecutionResult` from the accumulated output and exit status.
///
/// # Arguments
/// * `output` - Raw bytes from PTY
/// * `success` - Whether process exited successfully
/// * `exit_code` - Process exit code if available
/// * `termination` - How the process was terminated
/// * `extracted_text` - Text extracted from NDJSON stream (for Claude's stream-json)
fn build_result(
    output: &[u8],
    success: bool,
    exit_code: Option<i32>,
    termination: TerminationType,
    extracted_text: String,
    session_result: Option<&SessionResult>,
) -> PtyExecutionResult {
    let (
        total_cost_usd,
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens,
        num_turns,
        context_window,
    ) = if let Some(result) = session_result {
        (
            result.total_cost_usd,
            result.input_tokens,
            result.output_tokens,
            result.cache_read_tokens,
            result.cache_write_tokens,
            result.num_turns,
            result.context_window,
        )
    } else {
        (0.0, 0, 0, 0, 0, 0, 0)
    };

    PtyExecutionResult {
        output: String::from_utf8_lossy(output).to_string(),
        stripped_output: strip_ansi(output),
        extracted_text,
        success,
        exit_code,
        termination,
        total_cost_usd,
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens,
        protocol_error: None,
        num_turns,
        context_window,
        stall: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude_stream::{AssistantMessage, UserMessage};
    #[cfg(unix)]
    use crate::cli_backend::PromptMode;
    use crate::stream_handler::RecordingHandler;
    #[cfg(unix)]
    use tempfile::TempDir;

    #[test]
    fn test_double_ctrl_c_within_window() {
        let mut state = CtrlCState::new();
        let now = Instant::now();

        // First Ctrl+C: should forward and start window
        let action = state.handle_ctrl_c(now);
        assert_eq!(action, CtrlCAction::ForwardAndStartWindow);

        // Second Ctrl+C within 1 second: should terminate
        let later = now + Duration::from_millis(500);
        let action = state.handle_ctrl_c(later);
        assert_eq!(action, CtrlCAction::Terminate);
    }

    #[test]
    fn test_input_event_from_bytes_ctrl_c() {
        let event = InputEvent::from_bytes(vec![3]);
        assert!(matches!(event, InputEvent::CtrlC));
    }

    #[test]
    fn test_input_event_from_bytes_ctrl_backslash() {
        let event = InputEvent::from_bytes(vec![28]);
        assert!(matches!(event, InputEvent::CtrlBackslash));
    }

    #[test]
    fn test_input_event_from_bytes_data() {
        let event = InputEvent::from_bytes(vec![b'a']);
        assert!(matches!(event, InputEvent::Data(_)));

        let event = InputEvent::from_bytes(vec![1, 2, 3]);
        assert!(matches!(event, InputEvent::Data(_)));
    }

    #[test]
    fn test_ctrl_c_window_expires() {
        let mut state = CtrlCState::new();
        let now = Instant::now();

        // First Ctrl+C
        state.handle_ctrl_c(now);

        // Wait 2 seconds (window expires)
        let later = now + Duration::from_secs(2);

        // Second Ctrl+C: window expired, should forward and start new window
        let action = state.handle_ctrl_c(later);
        assert_eq!(action, CtrlCAction::ForwardAndStartWindow);
    }

    #[test]
    fn test_strip_ansi_basic() {
        let input = b"\x1b[1;36m  Thinking...\x1b[0m\r\n";
        let stripped = strip_ansi(input);
        assert!(stripped.contains("Thinking..."));
        assert!(!stripped.contains("\x1b["));
    }

    #[test]
    fn test_completion_promise_extraction() {
        // Simulate Claude output with heavy ANSI formatting
        let input = b"\x1b[1;36m  Thinking...\x1b[0m\r\n\
                      \x1b[2K\x1b[1;32m  Done!\x1b[0m\r\n\
                      \x1b[33mLOOP_COMPLETE\x1b[0m\r\n";

        let stripped = strip_ansi(input);

        // Event parser sees clean text
        assert!(stripped.contains("LOOP_COMPLETE"));
        assert!(!stripped.contains("\x1b["));
    }

    #[test]
    fn test_event_tag_extraction() {
        // Event tags may be wrapped in ANSI codes
        let input = b"\x1b[90m<event topic=\"build.done\">\x1b[0m\r\n\
                      Task completed successfully\r\n\
                      \x1b[90m</event>\x1b[0m\r\n";

        let stripped = strip_ansi(input);

        assert!(stripped.contains("<event topic=\"build.done\">"));
        assert!(stripped.contains("</event>"));
    }

    #[test]
    fn test_large_output_preserves_early_events() {
        // Regression test: ensure event tags aren't lost when output is large
        let mut input = Vec::new();

        // Event tag at the beginning
        input.extend_from_slice(b"<event topic=\"build.task\">Implement feature X</event>\r\n");

        // Simulate 500 lines of verbose output (would overflow any terminal)
        for i in 0..500 {
            input.extend_from_slice(format!("Line {}: Processing step {}...\r\n", i, i).as_bytes());
        }

        let stripped = strip_ansi(&input);

        // Event tag should still be present - no scrollback loss with strip-ansi-escapes
        assert!(
            stripped.contains("<event topic=\"build.task\">"),
            "Event tag was lost - strip_ansi is not preserving all content"
        );
        assert!(stripped.contains("Implement feature X"));
        assert!(stripped.contains("Line 499")); // Last line should be present too
    }

    #[test]
    fn test_pty_config_defaults() {
        let config = PtyConfig::default();
        assert!(config.interactive);
        assert_eq!(config.idle_timeout_secs, 30);
        assert_eq!(config.cols, 80);
        assert_eq!(config.rows, 24);
    }

    #[test]
    fn test_pty_config_from_env_matches_env_or_defaults() {
        let cols = std::env::var("COLUMNS")
            .ok()
            .and_then(|value| value.parse::<u16>().ok())
            .unwrap_or(80);
        let rows = std::env::var("LINES")
            .ok()
            .and_then(|value| value.parse::<u16>().ok())
            .unwrap_or(24);

        let config = PtyConfig::from_env();
        assert_eq!(config.cols, cols);
        assert_eq!(config.rows, rows);
    }

    /// Verifies that the idle timeout logic in run_interactive correctly handles
    /// activity resets. Per spec (interactive-mode.spec.md lines 155-159):
    /// - Timeout resets on agent output (any bytes from PTY)
    /// - Timeout resets on user input (any key forwarded to agent)
    ///
    /// This test validates the timeout calculation logic that enables resets.
    /// The actual reset happens in the select! branches at lines 497, 523, and 545.
    #[test]
    fn test_idle_timeout_reset_logic() {
        // Simulate the timeout calculation used in run_interactive
        let timeout_duration = Duration::from_secs(30);

        // Simulate 25 seconds of inactivity
        let simulated_25s = Duration::from_secs(25);

        // Remaining time before timeout
        let remaining = timeout_duration.saturating_sub(simulated_25s);
        assert_eq!(remaining.as_secs(), 5);

        // After activity (output or input), last_activity would be reset to now
        let last_activity_after_reset = Instant::now();

        // Now elapsed is 0, full timeout duration available again
        let elapsed = last_activity_after_reset.elapsed();
        assert!(elapsed < Duration::from_millis(100)); // Should be near-zero

        // Timeout calculation would give full duration minus small elapsed
        let new_remaining = timeout_duration.saturating_sub(elapsed);
        assert!(new_remaining > Duration::from_secs(29)); // Should be nearly full timeout
    }

    #[test]
    fn test_extracted_text_field_exists() {
        // Test that PtyExecutionResult has extracted_text field
        // This is for NDJSON output where event tags are inside JSON strings
        let result = PtyExecutionResult {
            output: String::new(),
            stripped_output: String::new(),
            extracted_text: String::from("<event topic=\"build.done\">Test</event>"),
            success: true,
            exit_code: Some(0),
            termination: TerminationType::Natural,
            total_cost_usd: 0.0,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            protocol_error: None,
            num_turns: 0,
            context_window: 0,
            stall: None,
        };

        assert!(
            result
                .extracted_text
                .contains("<event topic=\"build.done\">")
        );
    }

    #[test]
    fn test_build_result_includes_extracted_text() {
        // Test that build_result properly handles extracted_text
        let output = b"raw output";
        let extracted = "extracted text with <event topic=\"test\">payload</event>";
        let result = build_result(
            output,
            true,
            Some(0),
            TerminationType::Natural,
            extracted.to_string(),
            None,
        );

        assert_eq!(result.extracted_text, extracted);
        assert!(result.stripped_output.contains("raw output"));
    }

    #[test]
    fn test_resolve_termination_type_handles_sigint_exit_code() {
        let termination = resolve_termination_type(130, TerminationType::Natural);
        assert_eq!(termination, TerminationType::UserInterrupt);

        let termination = resolve_termination_type(0, TerminationType::ForceKill);
        assert_eq!(termination, TerminationType::ForceKill);
    }

    #[test]
    fn test_extract_cli_flag_value_supports_split_and_equals_syntax() {
        let args = vec![
            "--provider".to_string(),
            "anthropic".to_string(),
            "--model=claude-sonnet-4".to_string(),
        ];

        assert_eq!(
            extract_cli_flag_value(&args, "--provider", "-p"),
            Some("anthropic".to_string())
        );
        assert_eq!(
            extract_cli_flag_value(&args, "--model", "-m"),
            Some("claude-sonnet-4".to_string())
        );
        assert_eq!(extract_cli_flag_value(&args, "--foo", "-f"), None);
    }

    #[test]
    fn test_dispatch_stream_event_routes_text_and_tool_calls() {
        let mut handler = RecordingHandler::default();
        let mut extracted_text = String::new();
        let mut claude_state = ClaudeSessionMetrics::default();

        let event = ClaudeStreamEvent::Assistant {
            message: AssistantMessage {
                content: vec![
                    ContentBlock::Text {
                        text: "Hello".to_string(),
                    },
                    ContentBlock::ToolUse {
                        id: "tool-1".to_string(),
                        name: "Read".to_string(),
                        input: serde_json::json!({"path": "README.md"}),
                    },
                ],
                usage: None,
            },
        };

        let result = dispatch_stream_event(
            event,
            &mut handler,
            &mut extracted_text,
            &mut claude_state,
            0,
        );

        assert!(result.is_none());
        assert_eq!(handler.texts, vec!["Hello".to_string()]);
        assert_eq!(handler.tool_calls.len(), 1);
        assert!(extracted_text.contains("Hello"));
        assert!(extracted_text.ends_with('\n'));
    }

    #[test]
    fn test_dispatch_stream_event_routes_tool_results_and_completion() {
        let mut handler = RecordingHandler::default();
        let mut extracted_text = String::new();
        let mut claude_state = ClaudeSessionMetrics::default();

        let event = ClaudeStreamEvent::User {
            message: UserMessage {
                content: vec![UserContentBlock::ToolResult {
                    tool_use_id: "tool-1".to_string(),
                    content: "done".to_string(),
                }],
            },
        };

        let result = dispatch_stream_event(
            event,
            &mut handler,
            &mut extracted_text,
            &mut claude_state,
            0,
        );
        assert!(result.is_none());
        assert_eq!(handler.tool_results.len(), 1);
        assert_eq!(handler.tool_results[0].0, "tool-1");
        assert_eq!(handler.tool_results[0].1, "done");

        let event = ClaudeStreamEvent::Result {
            duration_ms: 12,
            total_cost_usd: 0.01,
            num_turns: 2,
            is_error: true,
            model_usage: std::collections::BTreeMap::default(),
        };

        let result = dispatch_stream_event(
            event,
            &mut handler,
            &mut extracted_text,
            &mut claude_state,
            0,
        );
        assert!(result.is_some());
        assert_eq!(handler.errors.len(), 1);
        assert_eq!(handler.completions.len(), 1);
        assert!(handler.completions[0].is_error);
    }

    #[test]
    fn test_dispatch_stream_event_system_noop() {
        let mut handler = RecordingHandler::default();
        let mut extracted_text = String::new();
        let mut claude_state = ClaudeSessionMetrics::default();

        let event = ClaudeStreamEvent::System {
            session_id: "session-1".to_string(),
            model: "claude-test".to_string(),
            tools: Vec::new(),
        };

        let result = dispatch_stream_event(
            event,
            &mut handler,
            &mut extracted_text,
            &mut claude_state,
            0,
        );

        assert!(result.is_none());
        assert_eq!(handler.texts, [] as [String; 0]);
        assert_eq!(
            handler.tool_calls,
            [] as [(String, String, serde_json::Value); 0]
        );
        assert_eq!(handler.tool_results, [] as [(String, String); 0]);
        assert_eq!(handler.errors, [] as [String; 0]);
        assert!(handler.completions.is_empty());
        assert_eq!(extracted_text, "");
    }

    /// Fixture-driven proof: parsing real stream-json bytes into
    /// `ClaudeStreamEvent` and feeding them through `dispatch_stream_event`
    /// yields `SessionResult.input_tokens` equal to the PEAK per-turn live
    /// footprint, not the cumulative sum across turns. (Spec §4, AC2.)
    ///
    /// This is the only test in the workspace that exercises the full
    /// serde parse + aggregate path on bytes shaped like actual Claude
    /// stream-json. If the aggregation logic is reverted from `.max(...)`
    /// to `+=`, the assertion on `input_tokens == 4310` fails (cumulative
    /// sum would be 1150 + 4310 + 211 = 5671).
    #[test]
    fn test_fixture_driven_peak_not_sum() {
        let fixture = include_str!("../tests/fixtures/claude_stream_peak.jsonl");

        let mut handler = RecordingHandler::default();
        let mut extracted_text = String::new();
        let mut claude_state = ClaudeSessionMetrics::default();
        let mut last_session: Option<SessionResult> = None;

        for line in fixture.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let event: ClaudeStreamEvent = serde_json::from_str(trimmed)
                .unwrap_or_else(|e| panic!("fixture line failed to parse: {e}\n  line: {trimmed}"));
            let maybe_session = dispatch_stream_event(
                event,
                &mut handler,
                &mut extracted_text,
                &mut claude_state,
                200_000,
            );
            if maybe_session.is_some() {
                last_session = maybe_session;
            }
        }

        let session = last_session.expect("Result event must yield SessionResult");

        // Peak live footprint across turns: turn2 = 300 + 10 + 4000 = 4310.
        // Cumulative sum would be 1150 + 4310 + 211 = 5671 — the guard.
        assert_eq!(session.input_tokens, 4310);
        assert_eq!(session.output_tokens, 65); // 20 + 40 + 5 cumulative
        assert_eq!(session.cache_read_tokens, 4000); // peak
        assert_eq!(session.cache_write_tokens, 50); // peak
        assert_eq!(session.context_window, 200_000);
    }

    /// The PTY path reports the window the stream's `result` line gives for
    /// the session's model, not the 200000 ceiling the executor was set with.
    #[test]
    fn test_stream_reported_context_window_reaches_pty_result() {
        let stream = [
            r#"{"type":"system","subtype":"init","session_id":"s","model":"claude-opus-5-5","tools":[]}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"hi"}],"usage":{"input_tokens":10,"output_tokens":5}}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"duration_ms":10,"num_turns":1,"total_cost_usd":0.1,"modelUsage":{"claude-haiku-5-5":{"contextWindow":200000},"claude-opus-5-5":{"contextWindow":1000000}}}"#,
        ];

        let mut handler = RecordingHandler::default();
        let mut extracted_text = String::new();
        let mut claude_state = ClaudeSessionMetrics::default();
        let mut completion = None;
        for line in stream {
            let event = ClaudeStreamParser::parse_line(line).expect("line parses");
            if let Some(result) = dispatch_stream_event(
                event,
                &mut handler,
                &mut extracted_text,
                &mut claude_state,
                200_000,
            ) {
                completion = Some(result);
            }
        }

        let result = build_result(
            b"",
            true,
            Some(0),
            TerminationType::Natural,
            extracted_text,
            completion.as_ref(),
        );
        assert_eq!(result.context_window, 1_000_000);

        // No result line: nothing reported, the caller falls back.
        let truncated = build_result(
            b"",
            false,
            None,
            TerminationType::IdleTimeout,
            String::new(),
            None,
        );
        assert_eq!(truncated.context_window, 0);
    }

    #[test]
    fn test_set_tui_mode() {
        // Create a PtyExecutor and verify set_tui_mode works
        let backend = CliBackend::claude();
        let config = PtyConfig::default();
        let mut executor = PtyExecutor::new(backend, config);

        // Initially false
        assert!(!executor.tui_mode, "tui_mode should start as false");

        // Set to true
        executor.set_tui_mode(true);
        assert!(
            executor.tui_mode,
            "tui_mode should be true after set_tui_mode(true)"
        );

        // Set back to false
        executor.set_tui_mode(false);
        assert!(
            !executor.tui_mode,
            "tui_mode should be false after set_tui_mode(false)"
        );
    }

    #[test]
    fn test_build_result_populates_fields() {
        let output = b"\x1b[31mHello\x1b[0m\n";
        let extracted = "extracted text".to_string();

        let result = build_result(
            output,
            true,
            Some(0),
            TerminationType::Natural,
            extracted.clone(),
            None,
        );

        assert_eq!(result.output, String::from_utf8_lossy(output));
        assert!(result.stripped_output.contains("Hello"));
        assert!(!result.stripped_output.contains("\x1b["));
        assert_eq!(result.extracted_text, extracted);
        assert!(result.success);
        assert_eq!(result.exit_code, Some(0));
        assert_eq!(result.termination, TerminationType::Natural);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn wall_limit_stops_active_output_in_both_executors() {
        let backend = CliBackend {
            command: "sh".to_string(),
            args: vec!["-c".into()],
            prompt_mode: PromptMode::Arg,
            prompt_flag: None,
            output_format: OutputFormat::Text,
            env_vars: vec![],
        };
        let prompt = "for n in 1 2 3 4 5 6 7 8 9 10; do echo active; sleep 0.1; done";
        let limit = Duration::from_millis(250);
        let mut cli = crate::CliExecutor::new(backend.clone());
        cli.set_wall_limit(limit);
        assert!(cli.execute_capture(prompt).await.unwrap().timed_out);
        let mut pty = PtyExecutor::new(
            backend,
            PtyConfig {
                interactive: false,
                ..Default::default()
            },
        );
        pty.set_wall_limit(limit);
        let (_tx, rx) = tokio::sync::watch::channel(false);
        assert_eq!(
            pty.run_observe(prompt, rx).await.unwrap().termination,
            TerminationType::WallTimeout
        );
        pty.clear_wall_limit();
        assert!(pty.remaining(None, Instant::now()).is_none());
    }

    #[cfg(unix)]
    fn shell_observer(temp_dir: &TempDir, output_format: OutputFormat) -> PtyExecutor {
        let backend = CliBackend {
            command: "sh".to_string(),
            args: vec!["-c".to_string()],
            prompt_mode: PromptMode::Arg,
            prompt_flag: None,
            output_format,
            env_vars: vec![],
        };
        let config = PtyConfig {
            interactive: false,
            idle_timeout_secs: 0,
            cols: 80,
            rows: 24,
            workspace_root: temp_dir.path().to_path_buf(),
        };
        PtyExecutor::new(backend, config)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn streaming_pty_reassembles_records_across_reads_and_flushes_the_last_line_once() {
        let temp_dir = TempDir::new().expect("temp dir");
        // Longer than the reader buffer.
        let text = "abc".repeat(1800);
        let turn_end = serde_json::json!({
            "type": "turn_end",
            "message": {
                "content": [{"type": "text", "text": text}],
                "stopReason": "stop",
                "usage": {"input": 9, "output": 8}
            }
        });
        let copilot = serde_json::json!({"type":"assistant.message","data":{"content":text}});
        for (format, record) in [
            (OutputFormat::PiStreamJson, &turn_end),
            (OutputFormat::OmpStreamJson, &turn_end),
            (OutputFormat::CopilotStreamJson, &copilot),
        ] {
            let executor = shell_observer(&temp_dir, format);
            let (_tx, rx) = watch::channel(false);
            let mut handler = RecordingHandler::default();
            let script = format!("printf '%s\\n' '{record}'");
            let result = executor
                .run_observe_streaming(&script, rx, &mut handler)
                .await
                .unwrap();
            assert!(result.success, "{format:?}: {:?}", handler.errors);
            assert_eq!(result.extracted_text.trim(), text, "{format:?}");
            assert_eq!(
                handler.texts.join("").matches(&text).count(),
                1,
                "{format:?}"
            );
            if format != OutputFormat::CopilotStreamJson {
                assert_eq!(handler.completions.len(), 1, "{format:?}");
                assert_eq!((result.input_tokens, result.output_tokens), (9, 8));
            }

            // Exercise EOF without a trailing newline deterministically. Some
            // PTYs report EIO instead of EOF when the slave closes.
            let mut handler = RecordingHandler::default();
            let mut stream = PtyStream::new(&executor, &mut handler);
            let raw = record.to_string();
            for chunk in raw.as_bytes().chunks(71) {
                stream.push(chunk, ReadPhase::Normal);
            }
            stream.flush_line();
            stream.flush_line();
            let result = stream.finish(
                raw.as_bytes(),
                true,
                Some(0),
                TerminationType::Natural,
                Instant::now(),
                None,
            );
            assert!(result.success, "{format:?}: {:?}", handler.errors);
            assert_eq!(result.extracted_text.trim(), text, "{format:?}");
            assert_eq!(
                handler.texts.join("").matches(&text).count(),
                1,
                "{format:?}"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_run_observe_executes_arg_prompt() {
        let temp_dir = TempDir::new().expect("temp dir");
        let executor = shell_observer(&temp_dir, OutputFormat::Text);
        let (_tx, rx) = tokio::sync::watch::channel(false);

        let result = executor
            .run_observe("echo hello-pty", rx)
            .await
            .expect("run_observe");

        assert!(result.success);
        assert!(result.output.contains("hello-pty"));
        assert!(result.stripped_output.contains("hello-pty"));
        assert_eq!(result.exit_code, Some(0));
        assert_eq!(result.termination, TerminationType::Natural);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_run_observe_writes_stdin_prompt() {
        let temp_dir = TempDir::new().expect("temp dir");
        let backend = CliBackend {
            command: "sh".to_string(),
            args: vec!["-c".to_string(), "read line; echo \"$line\"".to_string()],
            prompt_mode: PromptMode::Stdin,
            prompt_flag: None,
            output_format: OutputFormat::Text,
            env_vars: vec![],
        };
        let config = PtyConfig {
            interactive: false,
            idle_timeout_secs: 0,
            cols: 80,
            rows: 24,
            workspace_root: temp_dir.path().to_path_buf(),
        };
        let executor = PtyExecutor::new(backend, config);
        let (_tx, rx) = tokio::sync::watch::channel(false);

        let result = executor
            .run_observe("stdin-line", rx)
            .await
            .expect("run_observe");

        assert!(result.success);
        assert!(result.output.contains("stdin-line"));
        assert!(result.stripped_output.contains("stdin-line"));
        assert_eq!(result.termination, TerminationType::Natural);
    }

    /// Regression test for #280: large stdin-mode prompts deadlocked the PTY
    /// because the PTY line discipline limits canonical input to ~4KB. The fix
    /// converts stdin-mode to arg-mode in non-interactive PTY execution via
    /// `build_command_pty`, so the prompt is passed as a command argument
    /// (with temp file for very large prompts) instead of through PTY stdin.
    #[cfg(unix)]
    #[tokio::test]
    async fn test_pty_converts_stdin_to_arg_for_large_prompt() {
        let _temp_dir = TempDir::new().expect("temp dir");
        let backend = CliBackend {
            command: "echo".to_string(),
            args: vec![],
            prompt_mode: PromptMode::Stdin,
            prompt_flag: Some("-p".to_string()),
            output_format: OutputFormat::Text,
            env_vars: vec![],
        };

        // Verify build_command_pty converts stdin to arg mode
        let large_prompt = "x".repeat(32_000);
        let (cmd, args, stdin_input, temp_file) = backend.build_command_pty(&large_prompt);
        assert_eq!(cmd, "echo");
        // stdin_input should be None (converted to arg mode)
        assert!(stdin_input.is_none(), "PTY mode should not use stdin");
        // Large prompt should use temp file
        assert!(temp_file.is_some(), "Large prompt should use temp file");
        // Args should contain the temp file instruction
        assert!(
            args.iter().any(|a| a.contains("Please read and execute")),
            "args should contain temp file instruction: {:?}",
            args
        );

        // Also verify a small prompt goes directly as arg
        let small_prompt = "hello world";
        let (_, args, stdin_input, temp_file) = backend.build_command_pty(small_prompt);
        assert!(stdin_input.is_none());
        assert!(temp_file.is_none());
        assert!(args.iter().any(|a| a == small_prompt));
    }

    /// Verify that PTY execution with stdin-mode backend completes without
    /// deadlock by confirming the prompt is delivered via arg mode.
    #[cfg(unix)]
    #[tokio::test]
    async fn test_run_observe_large_stdin_backend_does_not_deadlock() {
        let temp_dir = TempDir::new().expect("temp dir");
        // Use echo which just prints its args — confirms the prompt arrives via
        // arg mode (not stdin) in PTY context.
        let backend = CliBackend {
            command: "echo".to_string(),
            args: vec![],
            prompt_mode: PromptMode::Stdin,
            prompt_flag: Some("-p".to_string()),
            output_format: OutputFormat::Text,
            env_vars: vec![],
        };
        let config = PtyConfig {
            interactive: false,
            idle_timeout_secs: 0,
            cols: 32768,
            rows: 24,
            workspace_root: temp_dir.path().to_path_buf(),
        };
        let executor = PtyExecutor::new(backend, config);
        let (_tx, rx) = tokio::sync::watch::channel(false);

        let large_prompt = "x".repeat(32_000);

        // Before the fix, this would hang forever with stdin-mode backends.
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            executor.run_observe(&large_prompt, rx),
        )
        .await
        .expect("should not deadlock")
        .expect("run_observe");

        assert!(result.success);
        // echo should have printed the temp file instruction
        assert!(
            result.output.contains("Please read and execute"),
            "output should contain temp file instruction: {}",
            &result.output[..result.output.len().min(200)]
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_run_observe_streaming_text_routes_output() {
        let temp_dir = TempDir::new().expect("temp dir");
        let executor = shell_observer(&temp_dir, OutputFormat::Text);
        let (_tx, rx) = tokio::sync::watch::channel(false);
        let mut handler = RecordingHandler::default();

        let result = executor
            .run_observe_streaming("printf 'alpha\\nbeta\\n'", rx, &mut handler)
            .await
            .expect("run_observe_streaming");

        assert!(result.success);
        let captured = handler.texts.join("");
        assert!(captured.contains("alpha"), "captured: {captured}");
        assert!(captured.contains("beta"), "captured: {captured}");
        assert!(handler.completions.is_empty());
        assert_eq!(result.extracted_text, "");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_run_observe_streaming_parses_stream_json() {
        let temp_dir = TempDir::new().expect("temp dir");
        let executor = shell_observer(&temp_dir, OutputFormat::StreamJson);
        let (_tx, rx) = tokio::sync::watch::channel(false);
        let mut handler = RecordingHandler::default();

        let script = r#"printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"text","text":"Hello stream"}]}}' '{"type":"result","duration_ms":1,"total_cost_usd":0.0,"num_turns":1,"is_error":false}'"#;
        let result = executor
            .run_observe_streaming(script, rx, &mut handler)
            .await
            .expect("run_observe_streaming");

        assert!(result.success);
        assert!(
            handler
                .texts
                .iter()
                .any(|text| text.contains("Hello stream"))
        );
        assert_eq!(handler.completions.len(), 1);
        assert!(result.extracted_text.contains("Hello stream"));
        assert_eq!(result.termination, TerminationType::Natural);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_run_interactive_in_tui_mode() {
        let temp_dir = TempDir::new().expect("temp dir");
        let backend = CliBackend {
            command: "sh".to_string(),
            args: vec!["-c".to_string()],
            prompt_mode: PromptMode::Arg,
            prompt_flag: None,
            output_format: OutputFormat::Text,
            env_vars: vec![],
        };
        let config = PtyConfig {
            interactive: true,
            idle_timeout_secs: 0,
            cols: 80,
            rows: 24,
            workspace_root: temp_dir.path().to_path_buf(),
        };
        let mut executor = PtyExecutor::new(backend, config);
        executor.set_tui_mode(true);
        let (_tx, rx) = tokio::sync::watch::channel(false);

        let result = executor
            .run_interactive("echo hello-tui", rx)
            .await
            .expect("run_interactive");

        assert!(result.success);
        assert!(result.output.contains("hello-tui"));
        assert!(result.stripped_output.contains("hello-tui"));
        assert_eq!(result.exit_code, Some(0));
        assert_eq!(result.termination, TerminationType::Natural);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn opencode_stream_json_populates_usage_and_cost_on_pty_path() {
        let temp_dir = TempDir::new().unwrap();
        let mut executor = shell_observer(&temp_dir, OutputFormat::OpenCodeStreamJson);
        executor.set_context_window(1_048_576);
        let (_tx, rx) = tokio::sync::watch::channel(false);
        let script = r#"printf '%s\n' '{"type":"text","part":{"type":"text","text":"OK"}}' '{"type":"step_finish","part":{"type":"step-finish","reason":"stop","cost":0.089453019,"tokens":{"input":4465,"output":2,"reasoning":0,"cache":{"read":384,"write":0}}}}'"#;

        let mut handler = QuietStreamHandler;
        let result = executor
            .run_observe_streaming(script, rx, &mut handler)
            .await
            .expect("opencode pty run");

        assert!(result.success);
        assert_eq!(result.extracted_text, "OK");
        assert_eq!(result.input_tokens, 4849);
        assert_eq!(result.output_tokens, 2);
        assert_eq!(result.cache_read_tokens, 384);
        assert_eq!(result.cache_write_tokens, 0);
        assert_eq!(result.num_turns, 1);
        assert_eq!(result.context_window, 1_048_576);
        assert!((result.total_cost_usd - 0.089_453_019).abs() < 1e-12);
    }
}
