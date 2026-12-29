//! ACP (Agent Client Protocol) executor for kiro-acp backend.
//!
//! Implements the ACP lifecycle: spawn → initialize → session/new → session/prompt.
//! Uses `agent-client-protocol` crate for bidirectional JSON-RPC over stdio.
//!
//! The ACP `Client` trait is `!Send`, so the protocol runs on a dedicated
//! single-threaded runtime inside `spawn_blocking`. Events are streamed back
//! to the caller via an unbounded channel for handler dispatch.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use agent_client_protocol::{
    Agent, CancelNotification, ClientSideConnection, ContentBlock, CreateTerminalRequest,
    CreateTerminalResponse, InitializeRequest, KillTerminalCommandRequest,
    KillTerminalCommandResponse, NewSessionRequest, PromptRequest, ProtocolVersion,
    ReleaseTerminalRequest, ReleaseTerminalResponse, RequestPermissionOutcome,
    RequestPermissionRequest, RequestPermissionResponse, SelectedPermissionOutcome,
    SessionNotification, SessionUpdate, StopReason, TerminalExitStatus, TerminalId,
    TerminalOutputRequest, TerminalOutputResponse, TextContent, ToolCallStatus,
    WaitForTerminalExitRequest, WaitForTerminalExitResponse,
};
use anyhow::{Context, Result};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::mpsc;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
use tracing::{debug, warn};

use crate::cli_backend::CliBackend;
use crate::pty_executor::{PtyExecutionResult, TerminationType};
use crate::stall_detector::{ProgressWatchdog, StallTrigger};
use crate::stream_handler::{SessionResult, StreamHandler};
use ralph_core::StallDetectionConfig;

/// Events dispatched from the ACP Client impl to the executor.
enum AcpEvent {
    Text(String),
    ToolCall {
        name: String,
        id: String,
        input: serde_json::Value,
    },
    ToolResult {
        id: String,
        output: String,
    },
    #[allow(dead_code)]
    Error(String),
    /// Prompt completed with a stop reason.
    Done(StopReason),
    /// ACP lifecycle failed.
    Failed(String),
}

/// State for a single ACP terminal (child process + captured output).
struct TerminalState {
    child: Option<tokio::process::Child>,
    pid: Option<u32>,
    output: Rc<RefCell<Vec<u8>>>,
    output_truncated: Rc<RefCell<bool>>,
    output_byte_limit: Option<u64>,
    exit_status: Rc<RefCell<Option<TerminalExitStatus>>>,
    pending_exit_status: Rc<RefCell<Option<TerminalExitStatus>>>,
    cleanup_in_progress: Rc<RefCell<bool>>,
    release_requested: Rc<RefCell<bool>>,
    reader: Option<tokio::task::JoinHandle<()>>,
}

type Terminals = Rc<RefCell<HashMap<String, TerminalState>>>;

const TERMINAL_READER_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);

/// Own the child and reader across awaits without holding the terminal map
/// borrowed. Cancellation returns unfinished work to the next waiter.
struct PendingTerminalWait<'a> {
    client: &'a RalphAcpClient,
    terminal_id: &'a str,
    child: Option<tokio::process::Child>,
    reader: Option<tokio::task::JoinHandle<()>>,
    pid: Option<u32>,
    exit_status: Rc<RefCell<Option<TerminalExitStatus>>>,
    pending_exit_status: Rc<RefCell<Option<TerminalExitStatus>>>,
    cleanup_in_progress: Rc<RefCell<bool>>,
    release_requested: Rc<RefCell<bool>>,
}

impl<'a> PendingTerminalWait<'a> {
    fn take(client: &'a RalphAcpClient, terminal_id: &'a str, state: &mut TerminalState) -> Self {
        *state.cleanup_in_progress.borrow_mut() = true;
        Self {
            client,
            terminal_id,
            child: state.child.take(),
            reader: state.reader.take(),
            pid: state.pid,
            exit_status: Rc::clone(&state.exit_status),
            pending_exit_status: Rc::clone(&state.pending_exit_status),
            cleanup_in_progress: Rc::clone(&state.cleanup_in_progress),
            release_requested: Rc::clone(&state.release_requested),
        }
    }

    async fn terminate_group(&self) {
        terminate_terminal_process_group(self.pid).await;
        self.client
            .clear_terminal_pid_after_cleanup(self.terminal_id, self.pid);
    }

    /// Kill supplies an empty fallback status on wait failure. Release can
    /// discard the terminal without inventing a status.
    async fn terminate_and_reap(mut self, fallback: Option<TerminalExitStatus>) {
        self.terminate_group().await;
        if let Some(child) = self.child.as_mut() {
            if let Ok(status) = child.wait().await {
                *self.pending_exit_status.borrow_mut() = Some(terminal_exit_status(status));
            } else if self.pending_exit_status.borrow().is_none()
                && self.exit_status.borrow().is_none()
            {
                *self.pending_exit_status.borrow_mut() = fallback;
            }
            self.child.take();
        }
        self.finish().await;
    }

    /// Publish only after both pipes drain. Other waiters can still read the
    /// shared exit status if a concurrent release removes the map entry.
    async fn finish(mut self) {
        drain_terminal_reader_in_place(&mut self.reader).await;
        if let Some(status) = self.pending_exit_status.borrow_mut().take() {
            *self.exit_status.borrow_mut() = Some(status);
        }
        *self.cleanup_in_progress.borrow_mut() = false;
        if *self.release_requested.borrow() {
            self.client.terminals.borrow_mut().remove(self.terminal_id);
        }
    }
}

impl Drop for PendingTerminalWait<'_> {
    fn drop(&mut self) {
        if let Ok(mut terminals) = self.client.terminals.try_borrow_mut()
            && let Some(state) = terminals.get_mut(self.terminal_id)
            && state.exit_status.borrow().is_none()
        {
            if state.child.is_none() {
                state.child = self.child.take();
            }
            if state.reader.is_none() {
                state.reader = self.reader.take();
            }
            *self.cleanup_in_progress.borrow_mut() = false;
        }

        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
        }
        if let Some(reader) = self.reader.take() {
            reader.abort();
        }
    }
}

fn render_utf8_suffix_with_byte_limit(bytes: &[u8], max: usize) -> String {
    if max == 0 {
        return String::new();
    }

    let mut start = bytes.len().saturating_sub(max);
    while start < bytes.len() && bytes[start] & 0b1100_0000 == 0b1000_0000 {
        start += 1;
    }

    match std::str::from_utf8(&bytes[start..]) {
        Ok(text) => text.to_string(),
        Err(err) if err.error_len().is_none() => {
            let valid_end = start + err.valid_up_to();
            String::from_utf8_lossy(&bytes[start..valid_end]).into_owned()
        }
        Err(_) => {
            let text = String::from_utf8_lossy(&bytes[start..]).into_owned();
            let mut suffix_start = text.len().saturating_sub(max);
            while !text.is_char_boundary(suffix_start) {
                suffix_start += 1;
            }
            text[suffix_start..].to_string()
        }
    }
}

fn append_terminal_output(
    output: &Rc<RefCell<Vec<u8>>>,
    truncated: &Rc<RefCell<bool>>,
    chunk: &[u8],
    limit: Option<u64>,
) {
    let mut buf = output.borrow_mut();
    buf.extend_from_slice(chunk);

    if let Some(max) = limit {
        let max = usize::try_from(max).unwrap_or(usize::MAX);
        let retained = max.saturating_add(3);
        if max == 0 {
            if !buf.is_empty() {
                *truncated.borrow_mut() = true;
            }
            buf.clear();
        } else if buf.len() > retained {
            let drop_len = buf.len() - retained;
            buf.drain(..drop_len);
            *truncated.borrow_mut() = true;
        }
    }
}

async fn read_terminal_stream<R: AsyncRead + Unpin>(
    mut stream: R,
    output: Rc<RefCell<Vec<u8>>>,
    truncated: Rc<RefCell<bool>>,
    limit: Option<u64>,
) {
    let mut tmp = vec![0u8; 8192];
    loop {
        match stream.read(&mut tmp).await {
            Ok(0) => break,
            Ok(n) => append_terminal_output(&output, &truncated, &tmp[..n], limit),
            Err(_) => break,
        }
    }
}

async fn drain_terminal_reader_in_place(reader: &mut Option<tokio::task::JoinHandle<()>>) {
    let Some(handle) = reader.as_mut() else {
        return;
    };

    if tokio::time::timeout(TERMINAL_READER_DRAIN_TIMEOUT, handle)
        .await
        .is_err()
        && let Some(handle) = reader.as_ref()
    {
        handle.abort();
    }
    reader.take();
}

async fn terminate_terminal_process_group(pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(pid) = pid {
        let pgid = nix::unistd::Pid::from_raw(-(pid as i32));
        if nix::sys::signal::kill(pgid, nix::sys::signal::Signal::SIGTERM).is_ok() {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let _ = nix::sys::signal::kill(pgid, nix::sys::signal::Signal::SIGKILL);
        }
    }

    #[cfg(not(unix))]
    let _ = pid;
}

fn terminal_exit_status(status: std::process::ExitStatus) -> TerminalExitStatus {
    let mut exit_status = TerminalExitStatus::new().exit_code(status.code().map(|c| c as u32));

    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;

        if let Some(signal) = status.signal() {
            let signal_name = nix::sys::signal::Signal::try_from(signal)
                .map(|signal| format!("{signal:?}"))
                .unwrap_or_else(|_| signal.to_string());
            exit_status = exit_status.signal(signal_name);
        }
    }

    exit_status
}

/// Ralph's implementation of the ACP `Client` trait.
///
/// Auto-approves all permissions and forwards session notifications
/// as `AcpEvent`s through a channel.
struct RalphAcpClient {
    tx: mpsc::UnboundedSender<AcpEvent>,
    terminals: Terminals,
    workspace_root: PathBuf,
}

fn unknown_terminal(id: &TerminalId) -> agent_client_protocol::Error {
    let mut err = agent_client_protocol::Error::invalid_params();
    err.message = format!("unknown terminal: {id}");
    err
}

impl RalphAcpClient {
    fn clear_terminal_pid_after_cleanup(&self, terminal_id: &str, pid: Option<u32>) {
        let Some(pid) = pid else {
            return;
        };
        let mut terminals = self.terminals.borrow_mut();
        let Some(state) = terminals.get_mut(terminal_id) else {
            return;
        };

        if state.pid == Some(pid) {
            state.pid = None;
        }
    }
}

#[async_trait::async_trait(?Send)]
impl agent_client_protocol::Client for RalphAcpClient {
    async fn request_permission(
        &self,
        args: RequestPermissionRequest,
    ) -> agent_client_protocol::Result<RequestPermissionResponse> {
        let option_id = args
            .options
            .first()
            .map(|o| o.option_id.clone())
            .unwrap_or_else(|| "allowed".into());
        Ok(RequestPermissionResponse::new(
            RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option_id)),
        ))
    }

    async fn session_notification(
        &self,
        args: SessionNotification,
    ) -> agent_client_protocol::Result<()> {
        match args.update {
            SessionUpdate::AgentMessageChunk(chunk) => {
                if let ContentBlock::Text(text) = chunk.content {
                    let _ = self.tx.send(AcpEvent::Text(text.text));
                }
            }
            SessionUpdate::ToolCall(tc) => {
                // ACP sends two ToolCall notifications per tool:
                // 1. Initial: no raw_input, no locations (just "tool started")
                // 2. Update: has raw_input with actual parameters and a descriptive title
                // Skip the first one to avoid showing bare "[Tool] ls" with no details.
                if tc.raw_input.is_none() && tc.locations.is_empty() {
                    return Ok(());
                }

                let input = tc.raw_input.clone().unwrap_or_else(|| {
                    if let Some(loc) = tc.locations.first() {
                        serde_json::json!({"path": loc.path.display().to_string()})
                    } else {
                        serde_json::Value::Null
                    }
                });
                let _ = self.tx.send(AcpEvent::ToolCall {
                    name: tc.title.clone(),
                    id: tc.tool_call_id.to_string(),
                    input,
                });
            }
            SessionUpdate::ToolCallUpdate(update) => {
                if update.fields.status == Some(ToolCallStatus::Completed) {
                    // Try structured content first, fall back to raw_output
                    let output = update
                        .fields
                        .content
                        .as_ref()
                        .and_then(|c| {
                            c.iter().find_map(|block| {
                                if let agent_client_protocol::ToolCallContent::Content(content) =
                                    block
                                    && let ContentBlock::Text(t) = &content.content
                                {
                                    return Some(t.text.clone());
                                }
                                None
                            })
                        })
                        .or_else(|| {
                            update.fields.raw_output.as_ref().map(|v| match v {
                                serde_json::Value::String(s) => s.clone(),
                                other => other.to_string(),
                            })
                        })
                        .unwrap_or_default();
                    let _ = self.tx.send(AcpEvent::ToolResult {
                        id: update.tool_call_id.to_string(),
                        output,
                    });
                }
            }
            SessionUpdate::Plan(plan) => {
                let text = plan
                    .entries
                    .iter()
                    .map(|e| format!("- {}", e.content))
                    .collect::<Vec<_>>()
                    .join("\n");
                if !text.is_empty() {
                    let _ = self
                        .tx
                        .send(AcpEvent::Text(format!("\n## Plan\n{}\n", text)));
                }
            }
            _ => {}
        }
        Ok(())
    }

    async fn create_terminal(
        &self,
        args: CreateTerminalRequest,
    ) -> agent_client_protocol::Result<CreateTerminalResponse> {
        debug!("ACP create_terminal: {} {:?}", args.command, args.args);
        let mut cmd = tokio::process::Command::new(&args.command);
        cmd.args(&args.args)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true);

        #[cfg(unix)]
        cmd.process_group(0);

        if let Some(cwd) = &args.cwd {
            cmd.current_dir(cwd);
        }
        crate::runtime_env::apply_child_env(&mut cmd, &self.workspace_root, &[]);
        for env_var in &args.env {
            cmd.env(&env_var.name, &env_var.value);
        }

        let mut child = cmd.spawn().map_err(|e| {
            let mut err = agent_client_protocol::Error::internal_error();
            err.message = format!("spawn failed: {e}");
            err
        })?;

        let pid = child.id();
        let id = format!("term-{}", pid.unwrap_or(0));
        let output_buf = Rc::new(RefCell::new(Vec::new()));
        let output_truncated = Rc::new(RefCell::new(false));
        let exit_status = Rc::new(RefCell::new(None));
        let pending_exit_status = Rc::new(RefCell::new(None));
        let cleanup_in_progress = Rc::new(RefCell::new(false));
        let release_requested = Rc::new(RefCell::new(false));

        // Spawn background reader for stdout
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let buf_clone = Rc::clone(&output_buf);
        let truncated_clone = Rc::clone(&output_truncated);
        let exit_clone = Rc::clone(&exit_status);
        let limit = args.output_byte_limit;

        let reader = tokio::task::spawn_local(async move {
            let stdout_buf = Rc::clone(&buf_clone);
            let stderr_buf = Rc::clone(&buf_clone);
            let stdout_truncated = Rc::clone(&truncated_clone);
            let stderr_truncated = Rc::clone(&truncated_clone);
            let stdout_reader = async move {
                if let Some(out) = stdout {
                    read_terminal_stream(out, stdout_buf, stdout_truncated, limit).await;
                }
            };
            let stderr_reader = async move {
                if let Some(err) = stderr {
                    read_terminal_stream(err, stderr_buf, stderr_truncated, limit).await;
                }
            };
            tokio::join!(stdout_reader, stderr_reader);
            // Mark as "reader done" — exit_status set by wait.
            let _ = exit_clone;
        });

        self.terminals.borrow_mut().insert(
            id.clone(),
            TerminalState {
                child: Some(child),
                pid,
                output: output_buf,
                output_truncated,
                output_byte_limit: args.output_byte_limit,
                exit_status,
                pending_exit_status,
                cleanup_in_progress,
                release_requested,
                reader: Some(reader),
            },
        );

        Ok(CreateTerminalResponse::new(TerminalId::new(id)))
    }

    async fn terminal_output(
        &self,
        args: TerminalOutputRequest,
    ) -> agent_client_protocol::Result<TerminalOutputResponse> {
        let terminals = self.terminals.borrow();
        let state = terminals
            .get(args.terminal_id.0.as_ref())
            .ok_or_else(|| unknown_terminal(&args.terminal_id))?;

        let buf = state.output.borrow();
        let (output, bounded_by_limit) = if let Some(limit) = state.output_byte_limit {
            let limit = usize::try_from(limit).unwrap_or(usize::MAX);
            (
                render_utf8_suffix_with_byte_limit(&buf, limit),
                buf.len() > limit,
            )
        } else {
            (String::from_utf8_lossy(&buf).into_owned(), false)
        };
        let truncated = *state.output_truncated.borrow() || bounded_by_limit;
        let exit_status = state.exit_status.borrow().clone();

        Ok(TerminalOutputResponse::new(output, truncated).exit_status(exit_status))
    }

    async fn wait_for_terminal_exit(
        &self,
        args: WaitForTerminalExitRequest,
    ) -> agent_client_protocol::Result<WaitForTerminalExitResponse> {
        let id = args.terminal_id.0.as_ref();
        let mut pending = loop {
            let exit_status = {
                let mut terminals = self.terminals.borrow_mut();
                let state = terminals
                    .get_mut(id)
                    .ok_or_else(|| unknown_terminal(&args.terminal_id))?;
                if let Some(status) = state.exit_status.borrow().clone() {
                    return Ok(WaitForTerminalExitResponse::new(status));
                }

                if !*state.cleanup_in_progress.borrow()
                    && (state.pending_exit_status.borrow().is_some() || state.child.is_some())
                {
                    break PendingTerminalWait::take(self, id, state);
                }
                Rc::clone(&state.exit_status)
            };

            // Keep the status alive across release, but re-check the map if
            // the previous waiter was cancelled and restored the child.
            tokio::time::sleep(Duration::from_millis(25)).await;
            if let Some(status) = exit_status.borrow().clone() {
                return Ok(WaitForTerminalExitResponse::new(status));
            }
        };

        // Cancellation during process-group or reader cleanup leaves the
        // reaped status available to the next owner.
        let reaped = pending.pending_exit_status.borrow().clone();
        let status = if let Some(status) = reaped {
            status
        } else {
            let child = pending.child.as_mut().expect("child checked above");
            let status = match child.try_wait() {
                Ok(Some(status)) => status,
                _ => child.wait().await.map_err(|e| {
                    let mut err = agent_client_protocol::Error::internal_error();
                    err.message = format!("wait failed: {e}");
                    err
                })?,
            };
            let status = terminal_exit_status(status);
            *pending.pending_exit_status.borrow_mut() = Some(status.clone());
            pending.child.take();
            status
        };
        pending.terminate_group().await;
        pending.finish().await;
        Ok(WaitForTerminalExitResponse::new(status))
    }

    async fn release_terminal(
        &self,
        args: ReleaseTerminalRequest,
    ) -> agent_client_protocol::Result<ReleaseTerminalResponse> {
        let id = args.terminal_id.0.as_ref();
        let mut saw_terminal = false;
        let pending = loop {
            let pid = {
                let mut terminals = self.terminals.borrow_mut();
                let Some(state) = terminals.get_mut(id) else {
                    if saw_terminal {
                        return Ok(ReleaseTerminalResponse::new());
                    }
                    return Err(unknown_terminal(&args.terminal_id));
                };
                saw_terminal = true;
                *state.release_requested.borrow_mut() = true;
                if !*state.cleanup_in_progress.borrow() {
                    if state.child.is_some() || state.reader.is_some() {
                        break PendingTerminalWait::take(self, id, state);
                    }
                    if state.exit_status.borrow().is_some()
                        || state.pending_exit_status.borrow().is_some()
                    {
                        terminals.remove(id);
                        return Ok(ReleaseTerminalResponse::new());
                    }
                }
                state.pid
            };
            // A waiter owns the handles. Signal the group and let it finish.
            terminate_terminal_process_group(pid).await;
            tokio::time::sleep(Duration::from_millis(25)).await;
        };
        pending.terminate_and_reap(None).await;
        Ok(ReleaseTerminalResponse::new())
    }

    async fn kill_terminal_command(
        &self,
        args: KillTerminalCommandRequest,
    ) -> agent_client_protocol::Result<KillTerminalCommandResponse> {
        let id = args.terminal_id.0.as_ref();
        let (pid, pending) = {
            let mut terminals = self.terminals.borrow_mut();
            let state = terminals
                .get_mut(id)
                .ok_or_else(|| unknown_terminal(&args.terminal_id))?;
            if state.exit_status.borrow().is_some() {
                return Ok(KillTerminalCommandResponse::new());
            }
            let pending = if !*state.cleanup_in_progress.borrow()
                && (state.pending_exit_status.borrow().is_some() || state.child.is_some())
            {
                Some(PendingTerminalWait::take(self, id, state))
            } else {
                None
            };
            (state.pid, pending)
        };

        if let Some(pending) = pending {
            pending
                .terminate_and_reap(Some(TerminalExitStatus::new()))
                .await;
        } else {
            terminate_terminal_process_group(pid).await;
        }
        Ok(KillTerminalCommandResponse::new())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AcpChildState {
    Pending,
    Spawned(u32),
    Cancelled,
}

fn kill_process_group(pid: u32) {
    #[cfg(unix)]
    {
        let pgid = nix::unistd::Pid::from_raw(-(pid as i32));
        let _ = nix::sys::signal::kill(pgid, nix::sys::signal::Signal::SIGKILL);
    }

    #[cfg(not(unix))]
    let _ = pid;
}

/// Drop guard that cancels or terminates the ACP child process.
///
/// When the `execute` future is cancelled (e.g., by `tokio::select!` on
/// interrupt or `tokio::time::timeout`), destructors still run. Transitioning
/// `Pending -> Cancelled` prevents a late `spawn_blocking` task from running a
/// spawned ACP backend; transitioning `Spawned(pid) -> Cancelled` sends
/// SIGKILL to the entire process group (including grandchildren such as MCP
/// servers).
struct ChildKillGuard(Arc<Mutex<AcpChildState>>);

impl Drop for ChildKillGuard {
    fn drop(&mut self) {
        let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let prev = *guard;
        *guard = AcpChildState::Cancelled;
        drop(guard);

        if let AcpChildState::Spawned(pid) = prev {
            kill_process_group(pid);
        }
    }
}

/// Executor for ACP-based backends (kiro-acp).
pub struct AcpExecutor {
    backend: CliBackend,
    workspace_root: PathBuf,
    context_window: u64,
    stall_detection: Option<StallDetectionConfig>,
}

impl AcpExecutor {
    pub fn new(backend: CliBackend, workspace_root: PathBuf) -> Self {
        Self {
            backend,
            workspace_root,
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
    /// Threaded into `SessionResult.context_window` so downstream renderers can
    /// emit the `Context: NN% (KK/200K)` suffix when the user provides an
    /// explicit override (`event_loop.context_window_tokens`). For ACP backends
    /// without an override this stays at 0 (the suffix is suppressed).
    pub fn set_context_window(&mut self, context_window: u64) {
        self.context_window = context_window;
    }

    /// Execute a single prompt turn via ACP.
    ///
    /// The ACP protocol runs on a dedicated thread (Client trait is `!Send`).
    /// Events stream back via channel for real-time handler dispatch.
    pub async fn execute<H: StreamHandler>(
        &self,
        prompt: &str,
        handler: &mut H,
    ) -> Result<PtyExecutionResult> {
        let start = Instant::now();
        let mut text_output = String::new();

        let (tx, mut rx) = mpsc::unbounded_channel::<AcpEvent>();
        let backend = self.backend.clone();
        let workspace_root = self.workspace_root.clone();
        let prompt_owned = prompt.to_string();

        // Shared child lifecycle state for cancellation and cleanup. Wrapped in
        // a drop guard so the child is cancelled before spawn or killed if
        // already spawned when this future is cancelled.
        let child_state = Arc::new(Mutex::new(AcpChildState::Pending));
        let child_state_inner = Arc::clone(&child_state);
        let _kill_guard = ChildKillGuard(Arc::clone(&child_state));

        // Run ACP lifecycle on a blocking thread with its own runtime
        // (ClientSideConnection / Client trait is !Send)
        let join_handle = tokio::task::spawn_blocking(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("Failed to build ACP runtime");
            let local = tokio::task::LocalSet::new();
            local.block_on(
                &rt,
                run_acp_lifecycle(backend, workspace_root, prompt_owned, tx, child_state_inner),
            );
        });

        // Process streamed events until Done/Failed/Stalled
        let mut watchdog = match self.stall_detection.clone() {
            Some(cfg) => ProgressWatchdog::new(cfg, Some(self.workspace_root.clone())),
            None => ProgressWatchdog::disabled(),
        };
        let mut stall_trigger: Option<StallTrigger> = None;
        let mut stop_reason = None;
        let mut error_msg = None;
        while let Some(event) = rx.recv().await {
            match event {
                AcpEvent::Text(t) => {
                    text_output.push_str(&t);
                    handler.on_text(&t);
                }
                AcpEvent::ToolCall { name, id, input } => {
                    let triggered = watchdog.on_tool_call(&name, &id, &input);
                    handler.on_tool_call(&name, &id, &input);
                    if let Some(trigger) = triggered {
                        warn!(
                            trigger = %trigger,
                            "Engine stall detector halted ACP execution, killing process group"
                        );
                        stall_trigger = Some(trigger);
                        break;
                    }
                }
                AcpEvent::ToolResult { id, output } => {
                    let triggered = watchdog.on_tool_result(&id, &output);
                    handler.on_tool_result(&id, &output);
                    if let Some(trigger) = triggered {
                        warn!(
                            trigger = %trigger,
                            "Engine stall detector halted ACP execution, killing process group"
                        );
                        stall_trigger = Some(trigger);
                        break;
                    }
                }
                AcpEvent::Error(e) => {
                    handler.on_error(&e);
                }
                AcpEvent::Done(reason) => {
                    stop_reason = Some(reason);
                    break;
                }
                AcpEvent::Failed(msg) => {
                    error_msg = Some(msg);
                    break;
                }
            }
        }

        // Ensure the entire process tree is killed even if the blocking task is still running.
        let pid_to_kill = {
            let mut guard = child_state.lock().unwrap_or_else(|e| e.into_inner());
            let prev = *guard;
            *guard = AcpChildState::Cancelled;
            match prev {
                AcpChildState::Spawned(pid) => Some(pid),
                AcpChildState::Pending | AcpChildState::Cancelled => None,
            }
        };
        if let Some(pid) = pid_to_kill {
            kill_process_group(pid);
        }

        // Wait for the blocking task to finish so it doesn't leak.
        let _ = join_handle.await;

        let duration_ms = start.elapsed().as_millis() as u64;
        let (success, is_error, termination) = if stall_trigger.is_some() {
            (false, true, TerminationType::Stalled)
        } else if let Some(reason) = stop_reason {
            match reason {
                StopReason::EndTurn | StopReason::MaxTokens | StopReason::MaxTurnRequests => {
                    (true, false, TerminationType::Natural)
                }
                _ => (false, true, TerminationType::Natural),
            }
        } else if let Some(msg) = error_msg {
            handler.on_error(&format!("ACP session failed: {}", msg));
            (false, true, TerminationType::Natural)
        } else {
            warn!("ACP channel closed without completion");
            (false, true, TerminationType::Natural)
        };

        handler.on_complete(&SessionResult {
            duration_ms,
            total_cost_usd: 0.0,
            num_turns: 1,
            is_error,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            context_window: self.context_window,
        });

        Ok(PtyExecutionResult {
            output: text_output.clone(),
            stripped_output: text_output.clone(),
            extracted_text: text_output,
            success,
            exit_code: if success { Some(0) } else { Some(1) },
            termination,
            total_cost_usd: 0.0,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            protocol_error: None,
            num_turns: 1,
            context_window: self.context_window,
            stall: stall_trigger,
        })
    }
}

/// Records `child`'s PID in `child_state`, or kills and reaps its entire
/// process group immediately if cancellation won the race during `cmd.spawn()`.
/// Returns `true` if the child was registered and lifecycle may proceed.
async fn register_or_kill_spawned_child(
    child: &mut tokio::process::Child,
    child_state: &Arc<Mutex<AcpChildState>>,
) -> bool {
    let pid = child.id();
    let cancelled_during_spawn = {
        let mut guard = child_state.lock().unwrap_or_else(|e| e.into_inner());
        if *guard == AcpChildState::Cancelled {
            true
        } else {
            if let Some(pid) = pid {
                *guard = AcpChildState::Spawned(pid);
            }
            false
        }
    };
    if cancelled_during_spawn {
        if let Some(pid) = pid {
            kill_process_group(pid);
        }
        let _ = child.kill().await;
        let _ = child.wait().await;
        debug!("ACP execution cancelled during spawn; child group killed");
        return false;
    }
    true
}

/// Runs the full ACP lifecycle on a LocalSet (single-threaded).
async fn run_acp_lifecycle(
    backend: CliBackend,
    workspace_root: PathBuf,
    prompt: String,
    tx: mpsc::UnboundedSender<AcpEvent>,
    child_state: Arc<Mutex<AcpChildState>>,
) {
    if let Err(e) =
        run_acp_lifecycle_inner(&backend, &workspace_root, &prompt, &tx, &child_state).await
    {
        let _ = tx.send(AcpEvent::Failed(e.to_string()));
    }
}

async fn run_acp_lifecycle_inner(
    backend: &CliBackend,
    workspace_root: &PathBuf,
    prompt: &str,
    tx: &mpsc::UnboundedSender<AcpEvent>,
    child_state: &Arc<Mutex<AcpChildState>>,
) -> Result<()> {
    // Bail before spawning if the caller already timed out or cancelled.
    {
        let guard = child_state.lock().unwrap_or_else(|e| e.into_inner());
        if *guard == AcpChildState::Cancelled {
            debug!("ACP execution cancelled before spawn");
            return Ok(());
        }
    }

    // Spawn child process in its own process group so we can kill the
    // entire tree (including MCP servers) with a single group signal.
    let mut cmd = tokio::process::Command::new(&backend.command);
    cmd.args(&backend.args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    crate::runtime_env::apply_child_env(&mut cmd, workspace_root, &backend.env_vars);

    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = cmd.spawn().context("Failed to spawn ACP process")?;

    // Record PID so the caller can kill the process, or kill immediately if
    // cancellation won the race while cmd.spawn() was running.
    if !register_or_kill_spawned_child(&mut child, child_state).await {
        return Ok(());
    }

    let child_stdin = child.stdin.take().context("No stdin")?;
    let child_stdout = child.stdout.take().context("No stdout")?;

    // Log stderr from kiro-cli so we can see errors
    if let Some(stderr) = child.stderr.take() {
        tokio::task::spawn_local(async move {
            let mut reader = tokio::io::BufReader::new(stderr);
            let mut line = String::new();
            use tokio::io::AsyncBufReadExt;
            while reader.read_line(&mut line).await.unwrap_or(0) > 0 {
                warn!("kiro-cli stderr: {}", line.trim_end());
                line.clear();
            }
        });
    }

    let terminals: Terminals = Rc::new(RefCell::new(HashMap::new()));
    let client = RalphAcpClient {
        tx: tx.clone(),
        terminals: Rc::clone(&terminals),
        workspace_root: workspace_root.clone(),
    };

    let (conn, io_task) = ClientSideConnection::new(
        client,
        child_stdin.compat_write(),
        child_stdout.compat(),
        |fut| {
            tokio::task::spawn_local(fut);
        },
    );

    tokio::task::spawn_local(async move {
        if let Err(e) = io_task.await {
            debug!("ACP IO task ended: {}", e);
        }
    });

    // Initialize
    let init_req = InitializeRequest::new(ProtocolVersion::LATEST)
        .client_info(agent_client_protocol::Implementation::new(
            "ralph-orchestrator",
            env!("CARGO_PKG_VERSION"),
        ))
        .client_capabilities(agent_client_protocol::ClientCapabilities::new().terminal(true));
    conn.initialize(init_req)
        .await
        .context("ACP initialize failed")?;

    debug!("ACP initialize succeeded");

    // New session
    let session = conn
        .new_session(NewSessionRequest::new(workspace_root))
        .await
        .context("ACP session/new failed")?;

    debug!("ACP session created: {}", session.session_id);

    // Send prompt
    let session_id = session.session_id.clone();
    debug!("ACP sending prompt...");
    let response = conn
        .prompt(PromptRequest::new(
            session.session_id,
            vec![ContentBlock::Text(TextContent::new(prompt))],
        ))
        .await
        .context("ACP session/prompt failed")?;

    let _ = tx.send(AcpEvent::Done(response.stop_reason));

    // Kill all active terminals before shutting down
    let active_terminals: Vec<_> = terminals.borrow_mut().drain().collect();
    for (_, mut state) in active_terminals {
        terminate_terminal_process_group(state.pid).await;
        if let Some(mut child) = state.child.take() {
            let _ = child.wait().await;
        }
        drain_terminal_reader_in_place(&mut state.reader).await;
    }

    // Graceful shutdown: cancel the session so kiro-cli can clean up MCP servers
    let _ = conn.cancel(CancelNotification::new(session_id)).await;

    // Give the process a moment to exit cleanly, then force-kill
    match tokio::time::timeout(Duration::from_secs(2), child.wait()).await {
        Ok(_) => {}
        Err(_) => {
            let _ = child.kill().await;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol::Client;

    #[test]
    fn test_acp_executor_new() {
        let backend = CliBackend::kiro_acp();
        let executor = AcpExecutor::new(backend, PathBuf::from("/tmp"));
        assert_eq!(executor.backend.command, "kiro-cli");
        assert_eq!(executor.workspace_root, PathBuf::from("/tmp"));
    }

    /// AcpEvent::Failed should produce a graceful error, not crash the loop.
    #[tokio::test]
    async fn test_acp_failed_event_returns_error_not_panic() {
        let (tx, rx) = mpsc::unbounded_channel::<AcpEvent>();

        // Simulate a failed ACP session
        tx.send(AcpEvent::Text("partial output".to_string()))
            .unwrap();
        tx.send(AcpEvent::Failed("session/prompt failed".to_string()))
            .unwrap();
        drop(tx);

        // Process events the same way execute() does
        let mut handler = TestHandler::default();
        let mut text_output = String::new();
        let mut stop_reason = None;
        let mut error_msg = None;
        let mut rx = rx;

        while let Some(event) = rx.recv().await {
            match event {
                AcpEvent::Text(t) => {
                    text_output.push_str(&t);
                    handler.on_text(&t);
                }
                AcpEvent::ToolCall { name, id, input } => {
                    handler.on_tool_call(&name, &id, &input);
                }
                AcpEvent::ToolResult { id, output } => {
                    handler.on_tool_result(&id, &output);
                }
                AcpEvent::Error(e) => {
                    handler.on_error(&e);
                }
                AcpEvent::Done(reason) => {
                    stop_reason = Some(reason);
                    break;
                }
                AcpEvent::Failed(msg) => {
                    error_msg = Some(msg);
                    break;
                }
            }
        }

        // Should have captured the error, not panicked
        assert!(stop_reason.is_none());
        assert!(error_msg.is_some());
        assert!(error_msg.unwrap().contains("session/prompt failed"));
        assert!(text_output.contains("partial"));
    }

    #[derive(Default)]
    struct TestHandler {
        errors: Vec<String>,
    }

    impl StreamHandler for TestHandler {
        fn on_text(&mut self, _: &str) {}
        fn on_tool_call(&mut self, _: &str, _: &str, _: &serde_json::Value) {}
        fn on_tool_result(&mut self, _: &str, _: &str) {}
        fn on_error(&mut self, error: &str) {
            self.errors.push(error.to_string());
        }
        fn on_complete(&mut self, _: &SessionResult) {}
    }

    fn spawn_waiter(
        client: &Rc<RalphAcpClient>,
        id: &TerminalId,
    ) -> tokio::task::JoinHandle<agent_client_protocol::Result<WaitForTerminalExitResponse>> {
        let client = Rc::clone(client);
        let id = id.clone();
        tokio::task::spawn_local(async move {
            let request = WaitForTerminalExitRequest::new("test-session", id);
            client.wait_for_terminal_exit(request).await
        })
    }

    /// An exited child whose stdout reader still has a final chunk to deliver.
    fn draining_terminal(terminals: &Terminals, id: &str, code: u32, delay_ms: u64) -> TerminalId {
        let terminal_id = TerminalId::new(id);
        let output = Rc::new(RefCell::new(Vec::new()));
        let output_truncated = Rc::new(RefCell::new(false));
        let exit_status = Rc::new(RefCell::new(None));
        let pending_exit_status = Rc::new(RefCell::new(Some(
            TerminalExitStatus::new().exit_code(Some(code)),
        )));
        let cleanup_in_progress = Rc::new(RefCell::new(false));
        let release_requested = Rc::new(RefCell::new(false));
        let reader_output = Rc::clone(&output);
        let reader_truncated = Rc::clone(&output_truncated);
        let reader = tokio::task::spawn_local(async move {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            append_terminal_output(&reader_output, &reader_truncated, b"drained", None);
        });

        terminals.borrow_mut().insert(
            terminal_id.0.to_string(),
            TerminalState {
                child: None,
                pid: None,
                output,
                output_truncated,
                output_byte_limit: None,
                exit_status,
                pending_exit_status,
                cleanup_in_progress,
                release_requested,
                reader: Some(reader),
            },
        );
        terminal_id
    }

    /// Helper to create a RalphAcpClient with a terminals map for testing.
    fn test_client() -> (RalphAcpClient, mpsc::UnboundedReceiver<AcpEvent>, Terminals) {
        test_client_with_workspace(std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
    }

    fn test_client_with_workspace(
        workspace_root: PathBuf,
    ) -> (RalphAcpClient, mpsc::UnboundedReceiver<AcpEvent>, Terminals) {
        let (tx, rx) = mpsc::unbounded_channel();
        let terminals: Terminals = Rc::new(RefCell::new(HashMap::new()));
        let client = RalphAcpClient {
            tx,
            terminals: Rc::clone(&terminals),
            workspace_root,
        };
        (client, rx, terminals)
    }

    #[cfg(unix)]
    fn test_process_alive(pid: u32) -> bool {
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid as i32), None).is_ok()
    }

    #[cfg(unix)]
    async fn wait_for_process_exit(pid: u32) -> bool {
        for _ in 0..40 {
            if !test_process_alive(pid) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }

    #[test]
    fn render_utf8_suffix_with_byte_limit_preserves_character_boundary() {
        let bytes = "a\u{00e9}\u{00e9}\u{00e9}".as_bytes();

        let output = render_utf8_suffix_with_byte_limit(bytes, 5);

        assert_eq!(output, "\u{00e9}\u{00e9}");
        assert!(output.len() <= 5);
    }

    #[test]
    fn append_terminal_output_preserves_split_utf8_for_later_reads() {
        let output = Rc::new(RefCell::new(Vec::new()));
        let truncated = Rc::new(RefCell::new(false));

        append_terminal_output(&output, &truncated, b"a\xc3", Some(5));
        assert_eq!(render_utf8_suffix_with_byte_limit(&output.borrow(), 5), "a");

        append_terminal_output(&output, &truncated, b"\xa9\xc3\xa9\xc3\xa9", Some(5));
        let rendered = render_utf8_suffix_with_byte_limit(&output.borrow(), 5);

        assert_eq!(rendered, "\u{00e9}\u{00e9}");
        assert!(rendered.len() <= 5);
        assert!(!rendered.contains('\u{fffd}'));
    }

    #[tokio::test]
    async fn test_create_terminal_and_output() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (client, _rx, terminals) = test_client();

                let req = CreateTerminalRequest::new("test-session", "echo")
                    .args(vec!["hello world".into()]);
                let resp = client.create_terminal(req).await.unwrap();

                // Terminal should be tracked
                assert!(terminals.borrow().contains_key(resp.terminal_id.0.as_ref()));

                // Wait for exit
                let wait_req =
                    WaitForTerminalExitRequest::new("test-session", resp.terminal_id.clone());
                let wait_resp = client.wait_for_terminal_exit(wait_req).await.unwrap();
                assert_eq!(wait_resp.exit_status.exit_code, Some(0));

                // Give background reader a moment to finish
                tokio::time::sleep(Duration::from_millis(100)).await;
                tokio::task::yield_now().await;

                // Get output
                let out_req = TerminalOutputRequest::new("test-session", resp.terminal_id.clone());
                let out_resp = client.terminal_output(out_req).await.unwrap();
                assert!(
                    out_resp.output.contains("hello world"),
                    "expected 'hello world' in output: {:?}",
                    out_resp.output
                );
                assert!(out_resp.exit_status.is_some());
            })
            .await;
    }

    #[tokio::test]
    async fn test_terminal_output_limit_preserves_utf8_boundary() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (client, _rx, _terminals) = test_client();

                let req = CreateTerminalRequest::new("test-session", "sh")
                    .args(vec![
                        "-c".into(),
                        r"printf 'a\303\251\303\251\303\251'".into(),
                    ])
                    .output_byte_limit(5);
                let resp = client.create_terminal(req).await.unwrap();

                let wait_req =
                    WaitForTerminalExitRequest::new("test-session", resp.terminal_id.clone());
                let wait_resp = client.wait_for_terminal_exit(wait_req).await.unwrap();
                assert_eq!(wait_resp.exit_status.exit_code, Some(0));

                let out_req = TerminalOutputRequest::new("test-session", resp.terminal_id.clone());
                let out_resp = client.terminal_output(out_req).await.unwrap();

                assert_eq!(out_resp.output, "\u{00e9}\u{00e9}");
                assert!(out_resp.output.len() <= 5);
                assert!(out_resp.truncated);
                assert!(
                    !out_resp.output.contains('\u{fffd}'),
                    "output should not contain replacement characters: {:?}",
                    out_resp.output
                );
            })
            .await;
    }

    #[tokio::test]
    async fn test_wait_for_terminal_exit_does_not_hang_on_inherited_pipes() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (client, _rx, _terminals) = test_client();

                let req = CreateTerminalRequest::new("test-session", "sh")
                    .args(vec!["-c".into(), "echo done; sleep 2 &".into()]);
                let resp = client.create_terminal(req).await.unwrap();

                let wait_req =
                    WaitForTerminalExitRequest::new("test-session", resp.terminal_id.clone());
                let wait_resp = tokio::time::timeout(
                    Duration::from_secs(1),
                    client.wait_for_terminal_exit(wait_req),
                )
                .await
                .expect("wait_for_terminal_exit should not wait for inherited pipes")
                .unwrap();
                assert_eq!(wait_resp.exit_status.exit_code, Some(0));

                let out_req = TerminalOutputRequest::new("test-session", resp.terminal_id.clone());
                let out_resp = client.terminal_output(out_req).await.unwrap();
                assert!(
                    out_resp.output.contains("done"),
                    "expected inherited-pipe command output: {:?}",
                    out_resp.output
                );
            })
            .await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_wait_for_terminal_exit_cleans_inherited_pipe_descendant() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (client, _rx, _terminals) = test_client();
                let temp = tempfile::tempdir().unwrap();
                let pid_path = temp.path().join("descendant.pid");
                let script = format!("sleep 60 & echo $! > {}; echo done", pid_path.display());

                let req = CreateTerminalRequest::new("test-session", "sh")
                    .args(vec!["-c".into(), script]);
                let resp = client.create_terminal(req).await.unwrap();

                let wait_req =
                    WaitForTerminalExitRequest::new("test-session", resp.terminal_id.clone());
                let wait_resp = tokio::time::timeout(
                    Duration::from_secs(2),
                    client.wait_for_terminal_exit(wait_req),
                )
                .await
                .expect("wait_for_terminal_exit should not wait for inherited pipes")
                .unwrap();
                assert_eq!(wait_resp.exit_status.exit_code, Some(0));

                let raw_pid = std::fs::read_to_string(&pid_path).unwrap();
                let descendant_pid = raw_pid.trim().parse::<u32>().unwrap();
                if !wait_for_process_exit(descendant_pid).await {
                    let pid = nix::unistd::Pid::from_raw(descendant_pid as i32);
                    let _ = nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGKILL);
                    panic!("descendant process {descendant_pid} was not cleaned up");
                }
            })
            .await;
    }

    #[tokio::test]
    async fn test_release_terminal_removes_from_map() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (client, _rx, terminals) = test_client();

                let req =
                    CreateTerminalRequest::new("test-session", "sleep").args(vec!["60".into()]);
                let resp = client.create_terminal(req).await.unwrap();
                let tid = resp.terminal_id.clone();

                assert!(terminals.borrow().contains_key(tid.0.as_ref()));

                let rel_req = ReleaseTerminalRequest::new("test-session", tid.clone());
                client.release_terminal(rel_req).await.unwrap();

                assert!(!terminals.borrow().contains_key(tid.0.as_ref()));
            })
            .await;
    }

    #[tokio::test]
    async fn test_kill_terminal_keeps_in_map() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (client, _rx, terminals) = test_client();

                let req =
                    CreateTerminalRequest::new("test-session", "sleep").args(vec!["60".into()]);
                let resp = client.create_terminal(req).await.unwrap();
                let tid = resp.terminal_id.clone();

                let kill_req = KillTerminalCommandRequest::new("test-session", tid.clone());
                client.kill_terminal_command(kill_req).await.unwrap();

                // Should still be in the map
                assert!(terminals.borrow().contains_key(tid.0.as_ref()));
            })
            .await;
    }

    #[tokio::test]
    async fn test_kill_terminal_during_wait_unblocks_waiter() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (client, _rx, terminals) = test_client();
                let client = Rc::new(client);

                let req =
                    CreateTerminalRequest::new("test-session", "sleep").args(vec!["60".into()]);
                let resp = client.create_terminal(req).await.unwrap();
                let tid = resp.terminal_id.clone();

                let waiter = spawn_waiter(&client, &tid);

                tokio::time::sleep(Duration::from_millis(50)).await;

                let kill_req = KillTerminalCommandRequest::new("test-session", tid.clone());
                client.kill_terminal_command(kill_req).await.unwrap();

                let wait_resp = tokio::time::timeout(Duration::from_secs(2), waiter)
                    .await
                    .expect("wait should be unblocked by kill")
                    .unwrap()
                    .unwrap();

                assert_ne!(wait_resp.exit_status.exit_code, Some(0));
                assert!(terminals.borrow().contains_key(tid.0.as_ref()));
            })
            .await;
    }

    #[tokio::test]
    async fn test_cancelled_wait_returns_child_to_terminal_state() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (client, _rx, terminals) = test_client();
                let client = Rc::new(client);

                let req =
                    CreateTerminalRequest::new("test-session", "sleep").args(vec!["60".into()]);
                let resp = client.create_terminal(req).await.unwrap();
                let tid = resp.terminal_id.clone();

                let waiter = spawn_waiter(&client, &tid);

                tokio::time::sleep(Duration::from_millis(50)).await;
                waiter.abort();
                assert!(waiter.await.unwrap_err().is_cancelled());

                let kill_req = KillTerminalCommandRequest::new("test-session", tid.clone());
                client.kill_terminal_command(kill_req).await.unwrap();

                let wait_req = WaitForTerminalExitRequest::new("test-session", tid.clone());
                let wait_resp = tokio::time::timeout(
                    Duration::from_secs(2),
                    client.wait_for_terminal_exit(wait_req),
                )
                .await
                .expect("second wait should not hang after cancelled waiter")
                .unwrap();

                assert_ne!(wait_resp.exit_status.exit_code, Some(0));
                assert!(terminals.borrow().contains_key(tid.0.as_ref()));
            })
            .await;
    }

    #[tokio::test]
    async fn test_second_wait_takes_restored_child_after_first_wait_cancelled() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (client, _rx, _terminals) = test_client();
                let client = Rc::new(client);

                let req = CreateTerminalRequest::new("test-session", "sh")
                    .args(vec!["-c".into(), "sleep 0.4; exit 7".into()]);
                let resp = client.create_terminal(req).await.unwrap();
                let tid = resp.terminal_id.clone();

                let first_waiter = spawn_waiter(&client, &tid);

                tokio::time::sleep(Duration::from_millis(50)).await;

                let second_waiter = spawn_waiter(&client, &tid);

                tokio::time::sleep(Duration::from_millis(50)).await;
                first_waiter.abort();
                assert!(first_waiter.await.unwrap_err().is_cancelled());

                let second_wait = tokio::time::timeout(Duration::from_secs(3), second_waiter)
                    .await
                    .expect("second waiter should take restored child")
                    .unwrap()
                    .unwrap();

                assert_eq!(second_wait.exit_status.exit_code, Some(7));
            })
            .await;
    }

    #[tokio::test]
    async fn test_cancelled_cleanup_can_be_resumed_by_next_waiter() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (client, _rx, terminals) = test_client();
                let client = Rc::new(client);

                let req = CreateTerminalRequest::new("test-session", "sh")
                    .args(vec!["-c".into(), "sleep 60 & echo ready; exit 7".into()]);
                let resp = client.create_terminal(req).await.unwrap();
                let tid = resp.terminal_id.clone();
                let terminal_key = tid.0.to_string();

                let first_waiter = spawn_waiter(&client, &tid);

                for _ in 0..100 {
                    let cleanup_started = terminals
                        .borrow()
                        .get(terminal_key.as_str())
                        .map(|state| *state.cleanup_in_progress.borrow())
                        .unwrap_or(false);
                    if cleanup_started {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                assert!(
                    terminals
                        .borrow()
                        .get(terminal_key.as_str())
                        .map(|state| *state.cleanup_in_progress.borrow())
                        .unwrap_or(false),
                    "first waiter should have entered cleanup"
                );

                first_waiter.abort();
                assert!(first_waiter.await.unwrap_err().is_cancelled());

                let second_wait_req = WaitForTerminalExitRequest::new("test-session", tid.clone());
                let second_wait = tokio::time::timeout(
                    Duration::from_secs(2),
                    client.wait_for_terminal_exit(second_wait_req),
                )
                .await
                .expect("second wait should resume cancelled cleanup")
                .unwrap();

                assert_eq!(second_wait.exit_status.exit_code, Some(7));
                assert_eq!(
                    terminals
                        .borrow()
                        .get(terminal_key.as_str())
                        .and_then(|state| state.pid),
                    None
                );
            })
            .await;
    }

    #[tokio::test]
    async fn test_second_waiter_waits_for_output_drain_before_returning() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (client, _rx, terminals) = test_client();
                let client = Rc::new(client);
                let terminal_id = draining_terminal(&terminals, "term-drain", 0, 100);

                let first_waiter = spawn_waiter(&client, &terminal_id);

                tokio::time::sleep(Duration::from_millis(10)).await;

                let second_waiter = spawn_waiter(&client, &terminal_id);

                let first_wait = first_waiter.await.unwrap().unwrap();
                let second_wait = second_waiter.await.unwrap().unwrap();
                assert_eq!(first_wait.exit_status.exit_code, Some(0));
                assert_eq!(second_wait.exit_status.exit_code, Some(0));

                let out_req = TerminalOutputRequest::new("test-session", terminal_id);
                let out_resp = client.terminal_output(out_req).await.unwrap();
                assert_eq!(out_resp.output, "drained");
            })
            .await;
    }

    #[tokio::test]
    async fn test_kill_during_wait_cleanup_does_not_publish_before_drain() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (client, _rx, terminals) = test_client();
                let client = Rc::new(client);
                let terminal_id = draining_terminal(&terminals, "term-kill-during-cleanup", 0, 150);

                let waiter = spawn_waiter(&client, &terminal_id);

                for _ in 0..100 {
                    let cleanup_started = terminals
                        .borrow()
                        .get(terminal_id.0.as_ref())
                        .map(|state| *state.cleanup_in_progress.borrow())
                        .unwrap_or(false);
                    if cleanup_started {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                assert!(
                    terminals
                        .borrow()
                        .get(terminal_id.0.as_ref())
                        .map(|state| *state.cleanup_in_progress.borrow())
                        .unwrap_or(false),
                    "waiter should own cleanup before kill"
                );

                let kill_req = KillTerminalCommandRequest::new("test-session", terminal_id.clone());
                client.kill_terminal_command(kill_req).await.unwrap();

                let out_req = TerminalOutputRequest::new("test-session", terminal_id.clone());
                let out_resp = client.terminal_output(out_req).await.unwrap();
                assert!(
                    out_resp.exit_status.is_none(),
                    "kill should not publish exit status while waiter is still draining"
                );

                let wait_resp = waiter.await.unwrap().unwrap();
                assert_eq!(wait_resp.exit_status.exit_code, Some(0));

                let out_req = TerminalOutputRequest::new("test-session", terminal_id);
                let out_resp = client.terminal_output(out_req).await.unwrap();
                assert_eq!(out_resp.output, "drained");
                assert!(out_resp.exit_status.is_some());
            })
            .await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_cancelled_release_restores_terminal_for_cleanup() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (client, _rx, terminals) = test_client();
                let client = Rc::new(client);

                let req = CreateTerminalRequest::new("test-session", "sh")
                    .args(vec!["-c".into(), "trap '' TERM; sleep 60".into()]);
                let resp = client.create_terminal(req).await.unwrap();
                let tid = resp.terminal_id.clone();

                let release_client = Rc::clone(&client);
                let release_tid = tid.clone();
                let releaser = tokio::task::spawn_local(async move {
                    let release_req = ReleaseTerminalRequest::new("test-session", release_tid);
                    release_client.release_terminal(release_req).await
                });

                tokio::time::sleep(Duration::from_millis(10)).await;
                releaser.abort();
                assert!(releaser.await.unwrap_err().is_cancelled());

                {
                    let borrowed = terminals.borrow();
                    let state = borrowed
                        .get(tid.0.as_ref())
                        .expect("cancelled release should keep terminal state");
                    assert!(state.child.is_some(), "child should be restored");
                    assert!(state.reader.is_some(), "reader should be restored");
                    assert!(
                        !*state.cleanup_in_progress.borrow(),
                        "cleanup ownership should be released"
                    );
                    assert!(
                        state.pid.is_some(),
                        "pid should remain available for cleanup"
                    );
                }

                let release_req = ReleaseTerminalRequest::new("test-session", tid.clone());
                tokio::time::timeout(Duration::from_secs(2), client.release_terminal(release_req))
                    .await
                    .expect("second release should complete cleanup")
                    .unwrap();

                assert!(
                    !terminals.borrow().contains_key(tid.0.as_ref()),
                    "successful release should remove terminal state"
                );
            })
            .await;
    }

    #[tokio::test]
    async fn test_release_waits_for_active_wait_owner_cleanup() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (client, _rx, terminals) = test_client();
                let client = Rc::new(client);

                let req =
                    CreateTerminalRequest::new("test-session", "sleep").args(vec!["60".into()]);
                let resp = client.create_terminal(req).await.unwrap();
                let tid = resp.terminal_id.clone();

                let waiter = spawn_waiter(&client, &tid);

                for _ in 0..100 {
                    let wait_owns_cleanup = terminals
                        .borrow()
                        .get(tid.0.as_ref())
                        .map(|state| {
                            *state.cleanup_in_progress.borrow()
                                && state.child.is_none()
                                && state.reader.is_none()
                        })
                        .unwrap_or(false);
                    if wait_owns_cleanup {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                assert!(
                    terminals
                        .borrow()
                        .get(tid.0.as_ref())
                        .map(|state| {
                            *state.cleanup_in_progress.borrow()
                                && state.child.is_none()
                                && state.reader.is_none()
                        })
                        .unwrap_or(false),
                    "waiter should own child/reader before release"
                );

                let release_req = ReleaseTerminalRequest::new("test-session", tid.clone());
                tokio::time::timeout(Duration::from_secs(2), client.release_terminal(release_req))
                    .await
                    .expect("release should wait for active waiter cleanup")
                    .unwrap();

                let wait_resp = tokio::time::timeout(Duration::from_secs(2), waiter)
                    .await
                    .expect("waiter should complete after release signals")
                    .unwrap()
                    .unwrap();
                assert_ne!(wait_resp.exit_status.exit_code, Some(0));
                assert!(
                    !terminals.borrow().contains_key(tid.0.as_ref()),
                    "release should return only after terminal is removed"
                );
            })
            .await;
    }

    #[tokio::test]
    async fn test_waiters_return_status_after_release_removes_terminal() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (client, _rx, terminals) = test_client();
                let client = Rc::new(client);
                let terminal_id =
                    draining_terminal(&terminals, "term-waiters-release-race", 7, 100);

                let owner = spawn_waiter(&client, &terminal_id);

                for _ in 0..100 {
                    let cleanup_started = terminals
                        .borrow()
                        .get(terminal_id.0.as_ref())
                        .map(|state| *state.cleanup_in_progress.borrow())
                        .unwrap_or(false);
                    if cleanup_started {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                assert!(
                    terminals
                        .borrow()
                        .get(terminal_id.0.as_ref())
                        .map(|state| *state.cleanup_in_progress.borrow())
                        .unwrap_or(false),
                    "owner should be draining before secondary waiters start"
                );

                let second_waiter = spawn_waiter(&client, &terminal_id);
                let third_waiter = spawn_waiter(&client, &terminal_id);

                tokio::time::sleep(Duration::from_millis(10)).await;

                let release_client = Rc::clone(&client);
                let release_tid = terminal_id.clone();
                let releaser = tokio::task::spawn_local(async move {
                    let release_req = ReleaseTerminalRequest::new("test-session", release_tid);
                    release_client.release_terminal(release_req).await
                });

                let owner_resp = owner.await.unwrap().unwrap();
                assert_eq!(owner_resp.exit_status.exit_code, Some(7));
                releaser.await.unwrap().unwrap();
                assert!(
                    !terminals.borrow().contains_key(terminal_id.0.as_ref()),
                    "release should remove terminal after owner cleanup"
                );

                let second_resp = tokio::time::timeout(Duration::from_secs(2), second_waiter)
                    .await
                    .expect("second waiter should return held exit status")
                    .unwrap()
                    .unwrap();
                let third_resp = tokio::time::timeout(Duration::from_secs(2), third_waiter)
                    .await
                    .expect("third waiter should return held exit status")
                    .unwrap()
                    .unwrap();

                assert_eq!(second_resp.exit_status.exit_code, Some(7));
                assert_eq!(third_resp.exit_status.exit_code, Some(7));
            })
            .await;
    }

    #[tokio::test]
    async fn test_waiter_returns_status_after_release_owned_cleanup_removes_terminal() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (client, _rx, terminals) = test_client();
                let client = Rc::new(client);

                let req = CreateTerminalRequest::new("test-session", "sh")
                    .args(vec!["-c".into(), "trap '' TERM; sleep 0.2; exit 7".into()]);
                let resp = client.create_terminal(req).await.unwrap();
                let tid = resp.terminal_id.clone();

                let release_client = Rc::clone(&client);
                let release_tid = tid.clone();
                let releaser = tokio::task::spawn_local(async move {
                    let release_req = ReleaseTerminalRequest::new("test-session", release_tid);
                    release_client.release_terminal(release_req).await
                });

                for _ in 0..100 {
                    let release_owns_cleanup = terminals
                        .borrow()
                        .get(tid.0.as_ref())
                        .map(|state| {
                            *state.cleanup_in_progress.borrow()
                                && state.child.is_none()
                                && state.reader.is_none()
                        })
                        .unwrap_or(false);
                    if release_owns_cleanup {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                assert!(
                    terminals
                        .borrow()
                        .get(tid.0.as_ref())
                        .map(|state| {
                            *state.cleanup_in_progress.borrow()
                                && state.child.is_none()
                                && state.reader.is_none()
                        })
                        .unwrap_or(false),
                    "release should own child/reader before waiter starts"
                );

                let waiter = spawn_waiter(&client, &tid);

                releaser.await.unwrap().unwrap();
                assert!(
                    !terminals.borrow().contains_key(tid.0.as_ref()),
                    "release should remove terminal after publishing status"
                );

                let wait_resp = tokio::time::timeout(Duration::from_secs(2), waiter)
                    .await
                    .expect("waiter should return release-owned cleanup status")
                    .unwrap()
                    .unwrap();
                assert!(
                    wait_resp.exit_status.exit_code.is_some()
                        || wait_resp.exit_status.signal.is_some(),
                    "waiter should receive release-owned completion status: {:?}",
                    wait_resp.exit_status
                );
            })
            .await;
    }

    #[tokio::test]
    async fn test_terminal_pid_is_cleared_after_wait_and_kill_cleanup() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (client, _rx, terminals) = test_client();

                let wait_req = CreateTerminalRequest::new("test-session", "true");
                let wait_resp = client.create_terminal(wait_req).await.unwrap();
                let wait_tid = wait_resp.terminal_id.clone();
                let exit_req = WaitForTerminalExitRequest::new("test-session", wait_tid.clone());
                client.wait_for_terminal_exit(exit_req).await.unwrap();

                assert_eq!(
                    terminals
                        .borrow()
                        .get(wait_tid.0.as_ref())
                        .and_then(|state| state.pid),
                    None
                );

                let kill_req =
                    CreateTerminalRequest::new("test-session", "sleep").args(vec!["60".into()]);
                let kill_resp = client.create_terminal(kill_req).await.unwrap();
                let kill_tid = kill_resp.terminal_id.clone();
                let command_req = KillTerminalCommandRequest::new("test-session", kill_tid.clone());
                client.kill_terminal_command(command_req).await.unwrap();

                assert_eq!(
                    terminals
                        .borrow()
                        .get(kill_tid.0.as_ref())
                        .and_then(|state| state.pid),
                    None
                );
            })
            .await;
    }

    #[tokio::test]
    async fn test_terminal_output_remains_available_while_kill_is_in_progress() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (client, _rx, _terminals) = test_client();
                let client = Rc::new(client);

                let req = CreateTerminalRequest::new("test-session", "sh")
                    .args(vec!["-c".into(), "echo ready; sleep 60".into()]);
                let resp = client.create_terminal(req).await.unwrap();
                let tid = resp.terminal_id.clone();

                for _ in 0..50 {
                    let out_req = TerminalOutputRequest::new("test-session", tid.clone());
                    if let Ok(out_resp) = client.terminal_output(out_req).await
                        && out_resp.output.contains("ready")
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }

                let kill_client = Rc::clone(&client);
                let kill_tid = tid.clone();
                let killer = tokio::task::spawn_local(async move {
                    let kill_req = KillTerminalCommandRequest::new("test-session", kill_tid);
                    kill_client.kill_terminal_command(kill_req).await
                });

                tokio::time::sleep(Duration::from_millis(25)).await;

                let out_req = TerminalOutputRequest::new("test-session", tid.clone());
                let out_resp = client.terminal_output(out_req).await.unwrap();
                assert!(
                    out_resp.output.contains("ready"),
                    "expected terminal to remain addressable during kill: {:?}",
                    out_resp.output
                );

                tokio::time::timeout(Duration::from_secs(2), killer)
                    .await
                    .expect("kill should complete")
                    .unwrap()
                    .unwrap();
            })
            .await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_second_wait_during_kill_observes_real_signal_status() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (client, _rx, _terminals) = test_client();
                let client = Rc::new(client);

                let req =
                    CreateTerminalRequest::new("test-session", "sleep").args(vec!["60".into()]);
                let resp = client.create_terminal(req).await.unwrap();
                let tid = resp.terminal_id.clone();

                let first_waiter = spawn_waiter(&client, &tid);

                tokio::time::sleep(Duration::from_millis(50)).await;

                let kill_req = KillTerminalCommandRequest::new("test-session", tid.clone());
                client.kill_terminal_command(kill_req).await.unwrap();

                let second_wait_req = WaitForTerminalExitRequest::new("test-session", tid);
                let second_wait = tokio::time::timeout(
                    Duration::from_secs(2),
                    client.wait_for_terminal_exit(second_wait_req),
                )
                .await
                .expect("second wait should not hang")
                .unwrap();
                assert!(
                    second_wait.exit_status.signal.is_some(),
                    "second wait should observe a real signal status, got {:?}",
                    second_wait.exit_status
                );

                let first_wait = tokio::time::timeout(Duration::from_secs(2), first_waiter)
                    .await
                    .expect("first wait should complete")
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    second_wait.exit_status.signal,
                    first_wait.exit_status.signal
                );
            })
            .await;
    }

    #[tokio::test]
    async fn test_terminal_output_unknown_id_errors() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (client, _rx, _terminals) = test_client();

                let req = TerminalOutputRequest::new("test-session", "nonexistent");
                let result = client.terminal_output(req).await;
                assert!(result.is_err());
            })
            .await;
    }

    #[tokio::test]
    async fn test_terminal_failed_command_exit_code() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (client, _rx, _terminals) = test_client();

                let req = CreateTerminalRequest::new("test-session", "false");
                let resp = client.create_terminal(req).await.unwrap();

                let wait_req =
                    WaitForTerminalExitRequest::new("test-session", resp.terminal_id.clone());
                let wait_resp = client.wait_for_terminal_exit(wait_req).await.unwrap();
                assert_ne!(wait_resp.exit_status.exit_code, Some(0));
            })
            .await;
    }

    #[tokio::test]
    async fn test_create_terminal_propagates_ralph_runtime_env() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let workspace = tempfile::tempdir().unwrap();
                let ralph_dir = workspace.path().join(".ralph");
                std::fs::create_dir_all(&ralph_dir).unwrap();
                std::fs::write(
                    ralph_dir.join("current-events"),
                    ".ralph/events-acp-term.jsonl\n",
                )
                .unwrap();

                let (client, _rx, _terminals) =
                    test_client_with_workspace(workspace.path().to_path_buf());

                let req = CreateTerminalRequest::new("test-session", "sh").args(vec![
                    "-c".to_string(),
                    "printf '%s|%s' \"$RALPH_WORKSPACE_ROOT\" \"$RALPH_EVENTS_FILE\"".to_string(),
                ]);
                let resp = client.create_terminal(req).await.unwrap();
                let wait_req =
                    WaitForTerminalExitRequest::new("test-session", resp.terminal_id.clone());
                let wait_resp = client.wait_for_terminal_exit(wait_req).await.unwrap();
                assert_eq!(wait_resp.exit_status.exit_code, Some(0));

                let out_req = TerminalOutputRequest::new("test-session", resp.terminal_id);
                let out = client.terminal_output(out_req).await.unwrap();
                let expected = format!(
                    "{}|{}",
                    workspace.path().display(),
                    workspace
                        .path()
                        .join(".ralph/events-acp-term.jsonl")
                        .display()
                );
                assert_eq!(out.output, expected);
            })
            .await;
    }

    #[cfg(unix)]
    async fn spawn_process_group_with_grandchild(
        pid_file: &std::path::Path,
    ) -> (tokio::process::Child, u32, u32) {
        let mut cmd = tokio::process::Command::new("sh");
        cmd.arg("-c")
            .arg(format!(
                "sleep 60 </dev/null >/dev/null 2>&1 & printf '%s:%s' \"$$\" \"$!\" > '{}'; wait",
                pid_file.display()
            ))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .process_group(0);
        let child = cmd.spawn().expect("spawn process group test child");

        let mut pids = None;
        for _ in 0..100 {
            if let Ok(content) = std::fs::read_to_string(pid_file)
                && let Some((parent, grand)) = content.split_once(':')
                && let (Ok(parent), Ok(grand)) = (parent.parse::<u32>(), grand.parse::<u32>())
            {
                pids = Some((parent, grand));
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let (parent_pid, grandchild_pid) =
            pids.expect("child should record parent and grandchild PIDs");
        (child, parent_pid, grandchild_pid)
    }

    #[cfg(unix)]
    fn pid_alive(pid: u32) -> bool {
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid as i32), None).is_ok()
    }

    #[cfg(unix)]
    async fn wait_for_pid_exit(pid: u32) -> bool {
        for _ in 0..100 {
            if !pid_alive(pid) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        !pid_alive(pid)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_child_kill_guard_pending_to_cancelled_prevents_spawn() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("spawned.marker");
        let backend = CliBackend {
            command: "sh".to_string(),
            args: vec![
                "-c".to_string(),
                format!("echo spawned > '{}'", marker.display()),
            ],
            prompt_mode: crate::cli_backend::PromptMode::Stdin,
            prompt_flag: None,
            output_format: crate::cli_backend::OutputFormat::Acp,
            env_vars: vec![],
        };

        let child_state = Arc::new(Mutex::new(AcpChildState::Pending));
        drop(ChildKillGuard(Arc::clone(&child_state)));
        assert_eq!(*child_state.lock().unwrap(), AcpChildState::Cancelled);

        let (tx, _rx) = mpsc::unbounded_channel();
        let workspace = dir.path().to_path_buf();
        run_acp_lifecycle_inner(&backend, &workspace, "ignored", &tx, &child_state)
            .await
            .expect("pre-cancelled lifecycle should return cleanly");

        assert!(
            !marker.exists(),
            "Pending -> Cancelled must prevent cmd.spawn() from running"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_child_kill_guard_race_during_spawn_kills_late_spawned_child() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pids.txt");
        let (mut child, parent_pid, grandchild_pid) =
            spawn_process_group_with_grandchild(&pid_file).await;

        let child_state = Arc::new(Mutex::new(AcpChildState::Pending));
        drop(ChildKillGuard(Arc::clone(&child_state)));
        assert_eq!(*child_state.lock().unwrap(), AcpChildState::Cancelled);

        let should_continue = register_or_kill_spawned_child(&mut child, &child_state).await;
        assert!(
            !should_continue,
            "late-spawned child after Pending -> Cancelled must abort lifecycle"
        );
        assert_eq!(*child_state.lock().unwrap(), AcpChildState::Cancelled);
        assert!(
            wait_for_pid_exit(parent_pid).await,
            "late-spawned parent PID {parent_pid} should be killed"
        );
        assert!(
            wait_for_pid_exit(grandchild_pid).await,
            "late-spawned grandchild PID {grandchild_pid} should be killed with zero orphan leak"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_child_kill_guard_spawned_to_cancelled_kills_process_group() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pids.txt");
        let (mut child, parent_pid, grandchild_pid) =
            spawn_process_group_with_grandchild(&pid_file).await;

        let child_state = Arc::new(Mutex::new(AcpChildState::Pending));
        let should_continue = register_or_kill_spawned_child(&mut child, &child_state).await;
        assert!(should_continue);
        assert_eq!(
            *child_state.lock().unwrap(),
            AcpChildState::Spawned(parent_pid)
        );

        drop(ChildKillGuard(Arc::clone(&child_state)));
        assert_eq!(*child_state.lock().unwrap(), AcpChildState::Cancelled);
        let _ = child.wait().await;
        assert!(
            wait_for_pid_exit(parent_pid).await,
            "spawned parent PID {parent_pid} should be killed on guard drop"
        );
        assert!(
            wait_for_pid_exit(grandchild_pid).await,
            "spawned grandchild PID {grandchild_pid} should be killed on guard drop"
        );
    }
}
