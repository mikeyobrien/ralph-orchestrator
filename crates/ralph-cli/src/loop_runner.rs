//! Core orchestration loop implementation.
//!
//! This module contains the main `run_loop_impl` function that executes
//! the Ralph orchestration loop, along with supporting types and helper
//! functions for PTY execution and termination handling.

use anyhow::{Context, Result};
use ralph_adapters::{
    AcpExecutor, AgyStreamParser, ClaudeStreamEvent, ClaudeStreamParser, CliBackend, CliExecutor,
    ConsoleStreamHandler, ContentBlock, CopilotStreamParser, JsonRpcStreamHandler,
    OpenCodeStreamParser, OutputFormat as BackendOutputFormat, PiFamilyAssistantEvent,
    PiFamilyContentBlock, PiFamilyEvent, PiFamilyStreamParser, PrettyStreamHandler, PtyConfig,
    PtyExecutor, QuietStreamHandler, StreamHandler, TuiStreamHandler,
};
use ralph_core::diagnostics::{HookDisposition, HookRunTelemetryEntry};
use ralph_core::{
    CompletionAction, EventLogger, EventLoop, EventParser, EventRecord, HookEngine, HookExecutor,
    HookExecutorContract, HookMutationConfig, HookOnError, HookPayloadBuilderInput,
    HookPayloadContextInput, HookPhaseEvent, HookRunRequest, HookRunResult, HookSuspendMode,
    LoopCompletionHandler, LoopContext, LoopHistory, LoopRegistry, MergeQueue, RalphConfig, Record,
    ResolvedHookSpec, ScriptFailure, SessionRecorder, SummaryWriter, SuspendStateRecord,
    SuspendStateStore, TerminationReason, UrgentSteerStore, resolve_context_window_for_backend,
};
use ralph_proto::{Event, GuidanceTarget, HatId, RpcEvent, RpcState, RpcTaskCounts};
use ralph_tui::Tui;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{BufWriter, IsTerminal, stdin, stdout};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;
use tracing::{debug, error, info, warn};

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

use crate::display::{
    build_tui_hat_map, print_iteration_footer, print_iteration_separator, print_loop_banner,
    print_termination, print_wave_header, print_wave_summary, print_wave_worker_done,
};
use crate::process_management;
use crate::rpc_stdin::{GuidanceMessage, RpcDispatcher, run_stdin_reader, run_stdout_emitter};
use crate::script_hat::{
    DEFAULT_SCRIPT_HAT_MAX_OUTPUT_BYTES, SCRIPT_BACKEND, ScriptHatReport, ScriptHatRequest,
    execute_script_hat,
};
use crate::web_robot_service::WebRobotService;
use crate::{ColorMode, Verbosity};

/// Outcome of executing a prompt via PTY or CLI executor.
pub(crate) struct ExecutionOutcome {
    pub output: String,
    pub success: bool,
    /// Whether a text CLI backend was terminated by the post-event grace deadline.
    pub post_event_grace_expired: bool,
    /// Whether the hat activation hit its wall-clock (or non-grace inactivity) timeout.
    pub timed_out: bool,
    /// Native engine stall trigger summary when halted for making no progress.
    pub stall_reason: Option<String>,
    pub termination: Option<TerminationReason>,
    pub total_cost_usd: f64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub context_window: u64,
    pub context_tokens: u64,
    pub num_turns: u32,
}

fn context_tokens_from_pty_result(pty_result: &ralph_adapters::PtyExecutionResult) -> u64 {
    pty_result.input_tokens
}

fn context_window_for_backend(config: &RalphConfig, backend_name: &str) -> u64 {
    resolve_context_window_for_backend(config, backend_name)
}

/// The iteration's context window: the one the backend's stream reported
/// (`reported > 0`), otherwise the configured ceiling for the backend.
///
/// The stream reports the running model's actual window, so it beats both the
/// backend default and an `event_loop.context_window_tokens` override.
fn reported_or_configured_context_window(reported: u64, configured: u64) -> u64 {
    if reported > 0 { reported } else { configured }
}

/// Shared atomic state written by the main loop and read by the RPC `get_state` handler.
struct RpcSharedState {
    iteration: Arc<std::sync::atomic::AtomicU32>,
    /// Current (hat id, hat display name) pair.
    hat: Arc<std::sync::Mutex<(String, String)>>,
    completed: Arc<std::sync::atomic::AtomicBool>,
    total_cost_usd: Arc<std::sync::Mutex<f64>>,
}

/// Resolves the loop ID for task ownership tracking.
///
/// - Worktree loops: use the loop_id from the LoopContext.
/// - Primary loops (fresh): generate a new `primary-{timestamp}` ID.
/// - Primary loops (--continue): reuse the existing `current-loop-id` marker,
///   or use an explicit `--loop-id` if provided.
fn resolve_loop_id(
    ctx: &ralph_core::LoopContext,
    resume: bool,
    explicit_loop_id: Option<&str>,
) -> String {
    ctx.loop_id().map(|s| s.to_string()).unwrap_or_else(|| {
        if resume {
            if let Some(explicit_id) = explicit_loop_id {
                return explicit_id.to_string();
            }
            let marker = ctx.ralph_dir().join("current-loop-id");
            if let Ok(existing) = std::fs::read_to_string(&marker) {
                let existing = existing.trim().to_string();
                if !existing.is_empty() {
                    return existing;
                }
            }
        }
        // Fresh run: generate a new timestamped ID
        format!("primary-{}", chrono::Utc::now().format("%Y%m%d-%H%M%S"))
    })
}

/// Options for one CLI, resume or daemon invocation. Defaults run headlessly.
#[derive(Default)]
pub(crate) struct LoopOptions<'a> {
    pub color_mode: ColorMode,
    /// Publish task.resume instead of task.start.
    pub resume: bool,
    pub enable_tui: bool,
    pub enable_rpc: bool,
    pub verbosity: Verbosity,
    pub record_session: Option<PathBuf>,
    pub loop_context: Option<LoopContext>,
    pub custom_args: Vec<String>,
    /// None leaves config.features.auto_merge in effect.
    pub auto_merge_override: Option<bool>,
    /// Without an explicit ID, resume reuses the current-loop-id marker.
    pub resume_loop_id: Option<String>,
    pub hats_source: Option<&'a crate::HatsSource>,
    pub diagnostics: Option<ralph_core::DiagnosticsCollector>,
}

pub(crate) async fn run_loop_impl(
    config: RalphConfig,
    options: LoopOptions<'_>,
) -> Result<TerminationReason> {
    let LoopOptions {
        color_mode,
        resume,
        enable_tui,
        enable_rpc,
        verbosity,
        record_session,
        loop_context,
        custom_args,
        auto_merge_override,
        resume_loop_id,
        hats_source,
        diagnostics,
    } = options;
    // Set up process group leadership per spec
    // "The orchestrator must run as a process group leader"
    process_management::setup_process_group();

    let use_colors = color_mode.should_use_colors();

    // Determine effective execution mode (with fallback logic)
    // Per spec: Claude backend requires PTY mode to avoid hangs
    // TUI mode is observation-only - uses streaming mode, not interactive
    let interactive_requested = config.cli.default_mode == "interactive" && !enable_tui;
    let user_interactive = interactive_requested
        && if stdout().is_terminal() {
            true
        } else {
            warn!("Interactive mode requested but stdout is not a TTY, falling back to autonomous");
            false
        };
    // PTY is required for TUI/RPC observation and true interactive sessions.
    // Headless `ralph run --no-tui` should use CliExecutor so backends get their
    // non-interactive prompt forms (for example `claude -p` or `codex exec`).
    let use_pty = enable_tui || enable_rpc || user_interactive;

    // Set up interrupt channel for signal handling
    // Per spec:
    // - SIGINT (Ctrl+C): Immediately terminate child process (SIGTERM -> 5s grace -> SIGKILL), exit with code 130
    // - SIGTERM: Same as SIGINT
    // - SIGHUP: Same as SIGINT
    //
    // Use watch channel for interrupt notification so we can race execution vs interrupt
    // Note: Signal handlers are spawned AFTER TUI initialization to avoid deadlock
    let (interrupt_tx, interrupt_rx) = tokio::sync::watch::channel(false);

    // Resolve prompt content with precedence:
    // 1. CLI -p (inline text)
    // 2. CLI -P (file path)
    // 3. Config prompt (inline text)
    // 4. Config prompt_file (file path)
    // 5. Default PROMPT.md
    let prompt_content = resolve_prompt_content(&config.event_loop)?;

    // Create or use provided loop context for path resolution
    // This ensures events are written to the correct location for worktree loops
    let ctx = loop_context
        .clone()
        .unwrap_or_else(|| LoopContext::primary(config.core.workspace_root.clone()));
    let urgent_steer_path = ctx.urgent_steer_path();
    let urgent_steer_store = UrgentSteerStore::new(urgent_steer_path.clone());
    urgent_steer_store
        .clear()
        .context("Failed to clear stale urgent-steer marker")?;
    let _urgent_steer_cleanup = scopeguard::guard(urgent_steer_path.clone(), |path| {
        let _ = UrgentSteerStore::new(path).clear();
    });

    // Write loop ID to marker file for task ownership tracking.
    // For worktree loops, use the loop_id; for primary loops, generate one.
    // This file is read by `ralph tools task add` to tag new tasks.
    //
    // In --continue mode, reuse the existing loop ID so that tasks from the
    // previous run remain visible to `ralph tools task ready`. An explicit
    // --loop-id takes priority over the marker file.
    let loop_id = resolve_loop_id(&ctx, resume, resume_loop_id.as_deref());
    let loop_id_marker = ctx.ralph_dir().join("current-loop-id");
    fs::write(&loop_id_marker, &loop_id).context("Failed to write current-loop-id marker")?;
    debug!(loop_id = %loop_id, marker = ?loop_id_marker, "Wrote loop ID marker file");

    // For fresh runs (not resume), generate a unique timestamped events file
    // This prevents stale events from previous runs polluting new runs (issue #82)
    // The marker file `.ralph/current-events` coordinates path between Ralph and agents
    if !resume {
        let run_id = chrono::Utc::now().format("%Y%m%d-%H%M%S").to_string();
        // Use relative path in marker file for portability across agents
        // The actual file is at ctx.ralph_dir()/events-{run_id}.jsonl
        let relative_events_path = format!(".ralph/events-{}.jsonl", run_id);

        fs::create_dir_all(ctx.ralph_dir()).context("Failed to create .ralph directory")?;
        fs::write(ctx.current_events_marker(), &relative_events_path)
            .context("Failed to write current-events marker file")?;

        debug!("Created events file for this run: {}", relative_events_path);

        // Clear scratchpads for fresh objective start
        // Stale content from previous runs can confuse the agent about current task state
        // Clear global scratchpad and all per-hat scratchpad overrides
        let mut scratchpad_paths: Vec<PathBuf> =
            vec![ctx.resolve_scratchpad_path(&config.core.scratchpad.path)];
        for hat in config.hats.values() {
            if let Some(ref sc) = hat.scratchpad
                && sc.enabled
            {
                let hat_path = ctx.resolve_scratchpad_path(&sc.path);
                if !scratchpad_paths.contains(&hat_path) {
                    scratchpad_paths.push(hat_path);
                }
            }
        }
        for scratchpad_path in &scratchpad_paths {
            if scratchpad_path.exists() {
                fs::remove_file(scratchpad_path).with_context(|| {
                    format!("Failed to clear scratchpad: {:?}", scratchpad_path)
                })?;
                debug!(
                    "Cleared scratchpad for fresh objective: {:?}",
                    scratchpad_path
                );
            }
        }
    }

    // A parallel worktree owns its own diagnostic session in that workspace.
    let mut event_loop = match diagnostics {
        Some(session) if ctx.is_primary() => {
            EventLoop::with_context_and_diagnostics(config.clone(), ctx.clone(), session)
        }
        _ => EventLoop::with_context(config.clone(), ctx.clone()),
    };
    let astra = matches!(hats_source, Some(crate::HatsSource::Builtin(name)) if name == "code-assist-astra");
    if astra {
        event_loop.set_review_gate(crate::astra::Review::new()?);
    }
    let loop_state_path = event_loop.loop_state_path();
    if resume {
        if let Err(e) = event_loop.restore_loop_state(&loop_state_path) {
            warn!("Failed to restore persisted loop state: {}", e);
        }
    } else if let Err(e) = EventLoop::clear_loop_state(&loop_state_path) {
        warn!("Failed to clear stale persisted loop state: {}", e);
    }

    // Inject robot service (Telegram) for human-in-the-loop communication
    if config.robot.enabled
        && ctx.is_primary()
        && let Some(service) = create_robot_service(&config, &ctx)
    {
        event_loop.set_robot_service(service);
    }

    // Capture the robot service shutdown flag so signal handlers can interrupt wait_for_response()
    let robot_shutdown = event_loop.robot_shutdown_flag();

    let mut hooks = LoopHooks::new(
        &loop_id,
        &ctx,
        config.event_loop.max_iterations,
        &config.hooks,
    );
    let mut startup_exit = hooks
        .dispatch(
            &event_loop,
            HookPhaseEvent::PreLoopStart,
            event_loop.state().iteration,
            HookPayloadContextInput::default(),
        )
        .await?;

    if startup_exit.is_none() {
        // For resume mode, we initialize with a different event topic
        // This tells the planner to read existing scratchpad rather than creating a new one
        if resume {
            event_loop.initialize_resume(&prompt_content);
        } else {
            event_loop.initialize(&prompt_content);
        }

        startup_exit = hooks
            .dispatch(
                &event_loop,
                HookPhaseEvent::PostLoopStart,
                event_loop.state().iteration,
                active_hat_context(event_loop.get_active_hat_id().as_str()),
            )
            .await?;
    }

    // Set up session recording if requested
    // This records all events to a JSONL file for replay testing
    let _session_recorder: Option<Arc<SessionRecorder<BufWriter<File>>>> =
        if let Some(record_path) = record_session {
            let file = File::create(&record_path).with_context(|| {
                format!("Failed to create session recording file: {:?}", record_path)
            })?;
            let recorder = Arc::new(SessionRecorder::new(BufWriter::new(file)));

            // Record metadata for the session
            recorder.record_meta(Record::meta_loop_start(
                &config.event_loop.prompt_file,
                config.event_loop.max_iterations,
                if enable_tui { Some("tui") } else { Some("cli") },
            ));

            // Wire observer to EventBus so events are recorded
            let observer = SessionRecorder::make_observer(Arc::clone(&recorder));
            event_loop.add_observer(observer);

            info!("Session recording enabled: {:?}", record_path);
            Some(recorder)
        } else {
            None
        };

    // Initialize event logger for debugging (uses context for path resolution)
    let mut event_logger = EventLogger::from_context(&ctx);

    // On --continue, hydrate runtime state from the existing events file before
    // appending this process's task.resume record. This preserves historical
    // seen_topics and republishes watchdog/human resume events appended after
    // the last loop.terminate without double-delivering the fresh task.resume.
    if resume && let Err(e) = event_loop.replay_resume_events_from_jsonl() {
        warn!("Failed to replay resume events from JSONL: {}", e);
    }

    // Log initial event (use configured starting_event or default to task.start/task.resume)
    let default_start_topic = if resume { "task.resume" } else { "task.start" };
    let start_topic = config
        .event_loop
        .starting_event
        .as_deref()
        .unwrap_or(default_start_topic);
    let start_triggered = "planner"; // Default triggered hat for backward compat
    let start_event = Event::new(start_topic, &prompt_content);
    let start_record =
        EventRecord::new(0, "loop", &start_event, Some(&HatId::new(start_triggered)));
    if let Err(e) = event_logger.log(&start_record) {
        warn!("Failed to log start event: {}", e);
    }
    // Advance the event reader past the logged start event so it won't be
    // re-read by process_events_from_jsonl() — the start event is already
    // in the bus from initialize().
    event_loop.sync_event_reader_to_file_end();

    // Create backend from config - TUI mode uses the same backend as non-TUI
    // The TUI is an observation layer that displays output, not a different mode
    let mut backend = CliBackend::from_config(&config.cli).map_err(|e| anyhow::Error::new(e))?;

    // Append custom args from CLI if provided (e.g., `ralph run -b opencode -- --model="some-model"`)
    if !custom_args.is_empty() {
        backend.args.extend(custom_args);
    }

    // Create PTY executor if using interactive mode
    let mut pty_executor = if use_pty {
        let idle_timeout_secs = if user_interactive {
            config.cli.idle_timeout_secs
        } else {
            0
        };
        // In autonomous (non-interactive) mode, use a very wide PTY to prevent
        // line wrapping of long NDJSON output (Pi emits 800+ char JSON lines that
        // get garbled when the PTY wraps at 80 columns).
        let cols = if user_interactive {
            PtyConfig::from_env().cols
        } else {
            32768
        };
        let pty_config = PtyConfig {
            interactive: user_interactive,
            idle_timeout_secs,
            cols,
            workspace_root: config.core.workspace_root.clone(),
            ..PtyConfig::from_env()
        };
        Some(PtyExecutor::new(backend.clone(), pty_config))
    } else {
        None
    };

    // Create termination signal for TUI shutdown
    let (terminated_tx, terminated_rx) = tokio::sync::watch::channel(false);

    // Wire TUI with termination signal and shared state
    // TUI is observation-only - works in both interactive and autonomous modes
    // Requirements: both stdin and stdout must be terminals for TUI
    // (Crossterm requires stdin for keyboard input, stdout for rendering)
    let enable_tui = enable_tui && !enable_rpc && stdin().is_terminal() && stdout().is_terminal();

    // RPC mode state: channels for stdin commands and stdout events
    let (rpc_event_tx, rpc_event_rx) = if enable_rpc {
        let (tx, rx) = tokio::sync::mpsc::channel::<RpcEvent>(256);
        (Some(tx), Some(rx))
    } else {
        (None, None)
    };

    let (rpc_guidance_tx, mut rpc_guidance_rx) = if enable_rpc {
        let (tx, rx) = tokio::sync::mpsc::channel::<GuidanceMessage>(64);
        (Some(tx), Some(rx))
    } else {
        (None, None)
    };

    // Shared stdout writer for RPC mode (thread-safe for JsonRpcStreamHandler)
    let rpc_stdout: Option<Arc<std::sync::Mutex<std::io::Stdout>>> = if enable_rpc {
        Some(Arc::new(std::sync::Mutex::new(std::io::stdout())))
    } else {
        None
    };

    // RPC mode: spawn stdin reader and stdout emitter tasks
    let rpc_dispatcher_started = if enable_rpc {
        let backend_name = config.cli.backend.clone();
        let max_iters = config.event_loop.max_iterations;

        // Create shared state for get_state responses
        let rpc_state_iteration = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let rpc_state_hat: Arc<std::sync::Mutex<(String, String)>> = Arc::new(
            std::sync::Mutex::new(("unknown".to_string(), "Unknown".to_string())),
        );
        let rpc_state_completed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let rpc_state_total_cost: Arc<std::sync::Mutex<f64>> =
            Arc::new(std::sync::Mutex::new(event_loop.state().cumulative_cost));

        let rpc_state_iteration_clone = rpc_state_iteration.clone();
        let rpc_state_hat_clone = rpc_state_hat.clone();
        let rpc_state_completed_clone = rpc_state_completed.clone();
        let rpc_state_total_cost_clone = rpc_state_total_cost.clone();
        let rpc_state_started_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        let state_fn = move || {
            let (hat, hat_display) = rpc_state_hat_clone
                .lock()
                .map(|g| g.clone())
                .unwrap_or_else(|_| ("unknown".to_string(), "Unknown".to_string()));
            let total_cost_usd = rpc_state_total_cost_clone.lock().map(|g| *g).unwrap_or(0.0);
            RpcState {
                iteration: rpc_state_iteration_clone.load(std::sync::atomic::Ordering::Relaxed),
                max_iterations: Some(max_iters),
                hat,
                hat_display,
                backend: backend_name.clone(),
                completed: rpc_state_completed_clone.load(std::sync::atomic::Ordering::Relaxed),
                started_at: rpc_state_started_at,
                iteration_started_at: None,
                task_counts: RpcTaskCounts::default(),
                active_task: None,
                total_cost_usd,
            }
        };

        let dispatcher = RpcDispatcher::new(
            interrupt_tx.clone(),
            rpc_guidance_tx
                .clone()
                .expect("RPC guidance tx should exist"),
            rpc_event_tx.clone().expect("RPC event tx should exist"),
            Some(urgent_steer_path.clone()),
            state_fn,
        );

        // Mark loop as started
        dispatcher.mark_loop_started();

        // Spawn stdin reader
        tokio::spawn(async move {
            run_stdin_reader(dispatcher, tokio::io::stdin()).await;
        });

        // Spawn stdout emitter
        let rx = rpc_event_rx.expect("RPC event rx should exist");
        tokio::spawn(async move {
            run_stdout_emitter(rx).await;
        });

        // Emit loop_started event
        if let Some(ref tx) = rpc_event_tx {
            let started_event = RpcEvent::LoopStarted {
                prompt: prompt_content.clone(),
                max_iterations: Some(config.event_loop.max_iterations),
                backend: config.cli.backend.clone(),
                workspace_root: Some(ctx.workspace().to_string_lossy().to_string()),
                started_at: rpc_state_started_at,
            };
            let _ = tx.try_send(started_event);
        }

        Some(RpcSharedState {
            iteration: rpc_state_iteration,
            hat: rpc_state_hat,
            completed: rpc_state_completed,
            total_cost_usd: rpc_state_total_cost,
        })
    } else {
        None
    };

    let (tui_handle, tui_state, guidance_next_queue) = if enable_tui {
        // Build hat map for dynamic topic-to-hat resolution
        // This allows TUI to display custom hats (e.g., "Security Reviewer")
        // instead of generic "ralph" for all events
        let hat_map = build_tui_hat_map(event_loop.registry());
        let tui = Tui::new()
            .with_hat_map(hat_map)
            .with_termination_signal(terminated_rx)
            .with_export_workspace_root(ctx.workspace().to_path_buf())
            .with_events_path(resolve_current_events_path(&ctx))
            .with_urgent_steer_path(urgent_steer_path.clone());

        // Get shared state and guidance queue before spawning (for content streaming)
        let state = tui.state();
        let guidance_queue = tui.guidance_next_queue();

        // Wire interrupt channel so TUI can signal main loop on Ctrl+C
        // (raw mode prevents SIGINT from being generated by the OS)
        let tui = tui.with_interrupt_tx(interrupt_tx.clone());

        let observer = tui.observer();
        event_loop.add_observer(observer);
        (
            Some(tokio::spawn(async move { tui.run().await })),
            Some(state),
            Some(guidance_queue),
        )
    } else {
        (None, None, None)
    };

    // Add RPC EventBus observer to map ralph_proto::Event topics to RpcEvent variants
    // Per Task 04 requirement #4: "Add an EventBus observer that serializes Event → RpcEvent"
    if let Some(ref tx) = rpc_event_tx {
        let tx_clone = tx.clone();
        event_loop.add_observer(move |event: &Event| {
            // Map all event topics to RpcEvent::OrchestrationEvent
            // This provides observability for: build.task, build.done, loop.terminate,
            // task.start, task.resume, and any custom hat events
            let rpc_event = RpcEvent::OrchestrationEvent {
                topic: event.topic.as_str().to_string(),
                payload: event.payload.clone(),
                source: event.source.as_ref().map(|h| h.as_str().to_string()),
                target: event.target.as_ref().map(|h| h.as_str().to_string()),
            };
            let _ = tx_clone.try_send(rpc_event);
        });
    }

    // Give TUI task time to initialize (enter alternate screen, enable raw mode)
    // before the main loop starts doing work
    if tui_handle.is_some() {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // Seed max_iterations into TUI state for accurate iteration display.
    if let Some(mut s) = tui_state.as_ref().and_then(|state| state.lock().ok()) {
        s.max_iterations = Some(config.event_loop.max_iterations);
    }

    // Spawn signal handlers AFTER TUI initialization to avoid deadlock
    // (TUI must enter raw mode and create EventStream before signal handlers are registered)

    // Spawn task to listen for SIGINT (Ctrl+C)
    let interrupt_tx_sigint = interrupt_tx.clone();
    let robot_shutdown_sigint = robot_shutdown.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            debug!("Interrupt received (SIGINT), terminating immediately...");
            // Hook commands and script hats run in their own process groups,
            // so a terminal Ctrl+C doesn't reach them; forward it.
            #[cfg(unix)]
            ralph_core::signal_active_hook_process_groups(nix::sys::signal::Signal::SIGINT);
            if let Some(ref flag) = robot_shutdown_sigint {
                flag.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            let _ = interrupt_tx_sigint.send(true);
        }
    });

    // Spawn task to listen for SIGTERM (Unix only)
    #[cfg(unix)]
    {
        let interrupt_tx_sigterm = interrupt_tx.clone();
        let robot_shutdown_sigterm = robot_shutdown.clone();
        tokio::spawn(async move {
            let mut sigterm =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                    .expect("Failed to register SIGTERM handler");
            sigterm.recv().await;
            debug!("SIGTERM received, terminating immediately...");
            ralph_core::signal_active_hook_process_groups(nix::sys::signal::Signal::SIGTERM);
            if let Some(ref flag) = robot_shutdown_sigterm {
                flag.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            let _ = interrupt_tx_sigterm.send(true);
        });
    }

    // Spawn task to listen for SIGHUP (Unix only)
    #[cfg(unix)]
    {
        let interrupt_tx_sighup = interrupt_tx.clone();
        let robot_shutdown_sighup = robot_shutdown.clone();
        tokio::spawn(async move {
            let mut sighup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())
                .expect("Failed to register SIGHUP handler");
            sighup.recv().await;
            warn!("SIGHUP received (terminal closed), terminating immediately...");
            ralph_core::signal_active_hook_process_groups(nix::sys::signal::Signal::SIGHUP);
            if let Some(ref flag) = robot_shutdown_sighup {
                flag.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            let _ = interrupt_tx_sighup.send(true);
        });
    }

    // Log execution mode - hat info already logged by initialize()
    let exec_mode = if user_interactive {
        "interactive"
    } else {
        "autonomous"
    };
    debug!(execution_mode = %exec_mode, "Execution mode configured");

    // Track the last hat to detect hat changes for logging
    let mut last_hat: Option<HatId> = None;

    // Track consecutive fallback attempts to prevent infinite loops
    let mut consecutive_fallbacks: u32 = 0;
    const MAX_FALLBACK_ATTEMPTS: u32 = 3;

    // Initialize loop history if we have a loop context
    let loop_history = loop_context.as_ref().map(LoopHistory::from_context);

    // Record loop start in history
    if let Some(ref history) = loop_history
        && let Err(e) = history.record_started(&prompt_content)
    {
        warn!("Failed to record loop start in history: {}", e);
    }

    // Auto-merge setting: CLI override > config > default (false for safety)
    let auto_merge = auto_merge_override.unwrap_or(config.features.auto_merge);

    let merge_loop = std::env::var("RALPH_MERGE_LOOP_ID").ok().map(|loop_id| {
        let repo_root = loop_context.as_ref().map_or(Path::new("."), LoopContext::repo_root);
        let queue = MergeQueue::new(repo_root);
        let pid = std::process::id();

        match queue.mark_merging(&loop_id, pid) {
            Ok(()) => {
                info!(loop_id = %loop_id, pid = pid, "Merge loop started, marked as merging");
            }
            Err(ralph_core::MergeQueueError::NotFound(_)) => {
                warn!(loop_id = %loop_id, "Merge loop started but no queue entry found");
            }
            Err(ralph_core::MergeQueueError::InvalidTransition(_, from, _)) => {
                // Entry is already merging/merged/discarded, skip update
                debug!(loop_id = %loop_id, state = ?from, "Merge queue entry already in terminal state, skipping");
            }
            Err(e) => {
                warn!(loop_id = %loop_id, error = %e, "Failed to mark merge loop as merging");
            }
        }
        (loop_id, queue)
    });

    // Print startup banner for --no-tui runs. Gives agents/humans tailing
    // the stream the loop-id, key state files, and tail/resume commands up
    // front so they don't have to reverse-engineer them from scrollback.
    if startup_exit.is_none() && !enable_tui && !enable_rpc {
        let events_path = resolve_current_events_path(&ctx);
        let scratchpad_path = ctx.resolve_scratchpad_path(&config.core.scratchpad.path);
        print_loop_banner(
            &loop_id,
            &config.cli.backend,
            std::path::Path::new(&config.event_loop.prompt_file),
            &events_path,
            &scratchpad_path,
            config.event_loop.max_iterations,
            resume,
            use_colors,
        );
    }

    // A signal must release the TUI even if a hook changes the final reason.
    #[derive(PartialEq, Eq)]
    enum ExitMode {
        Normal,
        Signal,
        CancelEvent,
    }

    let max_hat_concurrency = config
        .hats
        .values()
        .map(|h| h.concurrency)
        .max()
        .unwrap_or(1);
    let effective_global_parallel_cap = config
        .event_loop
        .swarm
        .effective_max_parallel_workers(max_hat_concurrency);
    let global_swarm_semaphore = Arc::new(tokio::sync::Semaphore::new(
        effective_global_parallel_cap as usize,
    ));

    let (mut reason, mode) = 'run: loop {
        if let Some(reason) = startup_exit {
            break 'run (reason, ExitMode::Normal);
        }

        // Check for interrupt signal at start of each iteration
        // This catches TUI Ctrl+C (via interrupt_tx) before printing iteration separator
        if *interrupt_rx.borrow() {
            #[cfg(unix)]
            {
                use nix::sys::signal::{Signal, killpg};
                use nix::unistd::getpgrp;
                let pgid = getpgrp();
                debug!(
                    "Interrupt detected at loop start, sending SIGTERM to process group {}",
                    pgid
                );
                let _ = killpg(pgid, Signal::SIGTERM);
                tokio::time::sleep(Duration::from_millis(250)).await;
                let _ = killpg(pgid, Signal::SIGKILL);
            }
            break 'run (TerminationReason::Interrupted, ExitMode::Signal);
        }

        // Drain next-loop guidance queue and write as human.guidance events.
        // These will be picked up by process_events_from_jsonl() during build_prompt().
        // Handle both TUI guidance queue and RPC guidance channel.
        let mut guidance_messages: Vec<String> = Vec::new();

        // Drain TUI guidance queue
        if let Some(ref queue) = guidance_next_queue {
            let messages: Vec<String> = {
                let mut q = queue.lock().unwrap();
                q.drain(..).collect()
            };
            guidance_messages.extend(messages);
        }

        // Drain RPC guidance channel (non-blocking)
        if let Some(ref mut rx) = rpc_guidance_rx {
            while let Ok(msg) = rx.try_recv() {
                match msg.target {
                    GuidanceTarget::Current => {
                        debug!("Received RPC steer(current); applying at next prompt boundary");
                        guidance_messages.push(msg.message);
                    }
                    GuidanceTarget::Next => guidance_messages.push(msg.message),
                }
            }
        }

        if !guidance_messages.is_empty() {
            let events_path = resolve_current_events_path(&ctx);

            use std::io::Write;
            let file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&events_path);

            let mut writer = match file {
                Ok(f) => std::io::BufWriter::new(f),
                Err(e) => {
                    warn!(error = %e, path = ?events_path, "Failed to open events file for guidance flush");
                    // Skip flushing - keep loop running
                    continue;
                }
            };

            for msg in &guidance_messages {
                let timestamp = chrono::Utc::now().to_rfc3339();
                let event = serde_json::json!({
                    "topic": "human.guidance",
                    "payload": msg,
                    "ts": timestamp,
                });

                match serde_json::to_string(&event) {
                    Ok(line) => {
                        if writeln!(writer, "{}", line).is_err() {
                            warn!(path = ?events_path, "Failed writing guidance event line");
                            break;
                        }
                    }
                    Err(e) => {
                        warn!(error = %e, "Failed serializing guidance event");
                    }
                }
            }
            info!(
                count = guidance_messages.len(),
                "Wrote guidance events to events.jsonl"
            );
        }

        // Check termination before execution
        if let Some(reason) = event_loop.check_termination() {
            break 'run (reason, ExitMode::Normal);
        }

        let iteration = event_loop.state().iteration + 1;

        if event_loop.has_pending_events()
            && let Some(reason) = hooks
                .dispatch(
                    &event_loop,
                    HookPhaseEvent::PreIterationStart,
                    iteration,
                    active_hat_context(event_loop.get_active_hat_id().as_str()),
                )
                .await?
        {
            break 'run (reason, ExitMode::Normal);
        }

        // Heterogeneous parallel stage overlap (`allow_parallel_hats: true`):
        // when >= 2 distinct isolation-safe hats are triggered simultaneously
        // (e.g. read_only `build_planner` || `invariant_author`), run them
        // concurrently under the Tier 1 global semaphore.
        if let Some(parallel_batch) = event_loop.take_parallel_hat_batch() {
            consecutive_fallbacks = 0;
            let interrupted = handle_parallel_hat_batch(
                parallel_batch,
                iteration,
                &mut event_loop,
                &backend,
                &config,
                &ctx,
                &global_swarm_semaphore,
                &interrupt_rx,
                use_colors,
                enable_rpc,
                rpc_event_tx.as_ref(),
                tui_state.as_ref(),
            )
            .await;
            if let Err(e) = event_loop.save_loop_state(&loop_state_path) {
                warn!("Failed to persist loop state: {}", e);
            }
            if interrupted {
                break 'run (TerminationReason::Interrupted, ExitMode::Signal);
            }
            continue;
        }

        // Get next hat to execute, with fallback recovery if no pending events
        let hat_id = match event_loop.next_hat() {
            Some(id) => {
                // Reset fallback counter on successful event routing
                consecutive_fallbacks = 0;
                id.clone()
            }
            None => {
                match recover_late_events_before_fallback(&mut event_loop)
                    .inspect_err(
                        |e| warn!(error = %e, "Failed to drain late JSONL events before fallback"),
                    )
                    .ok()
                {
                    Some(LateEventRecovery::PendingWork) => {
                        debug!(
                            "Recovered late JSONL events before fallback; retrying hat selection"
                        );
                        consecutive_fallbacks = 0;
                        continue;
                    }
                    Some(LateEventRecovery::Terminate(reason)) => {
                        break 'run (reason, ExitMode::Normal);
                    }
                    Some(LateEventRecovery::NoLateEvents) | None => {}
                }

                // No pending events - try to recover by injecting a fallback event
                // This triggers the built-in planner to assess the situation
                consecutive_fallbacks += 1;

                if consecutive_fallbacks > MAX_FALLBACK_ATTEMPTS {
                    warn!(
                        attempts = consecutive_fallbacks,
                        "Fallback recovery exhausted after {} attempts, terminating",
                        MAX_FALLBACK_ATTEMPTS
                    );
                    break 'run (TerminationReason::Stopped, ExitMode::Normal);
                }

                if event_loop.inject_fallback_event() {
                    // Fallback injected successfully, continue to next iteration
                    // The planner will be triggered and can either:
                    // - Dispatch more work if tasks remain
                    // - Output LOOP_COMPLETE if done
                    // - Determine what went wrong and recover
                    continue;
                }

                // Fallback not possible (no planner hat or doesn't subscribe to task.resume)
                warn!("No hats with pending events and fallback not available, terminating");
                break 'run (TerminationReason::Stopped, ExitMode::Normal);
            }
        };

        // Update RPC state iteration counter
        if let Some(ref shared) = rpc_dispatcher_started {
            shared
                .iteration
                .store(iteration, std::sync::atomic::Ordering::Relaxed);
        }

        // Determine which hat to display in iteration separator
        // When Ralph is coordinating (hat_id == "ralph"), show the active hat being worked on
        let preview_display_hat = if hat_id.as_str() == "ralph" {
            event_loop.get_active_hat_id()
        } else {
            hat_id.clone()
        };

        if let Some(reason) = hooks
            .dispatch(
                &event_loop,
                HookPhaseEvent::PostIterationStart,
                iteration,
                selected_hat_context(preview_display_hat.as_str()),
            )
            .await?
        {
            break 'run (reason, ExitMode::Normal);
        }

        // Log hat changes with appropriate messaging
        // Skip in TUI mode - TUI shows hat info in header, and stdout would corrupt display
        // Skip in RPC mode - JSON events replace console output
        if last_hat.as_ref() != Some(&hat_id) {
            if tui_state.is_none() && !enable_rpc {
                if hat_id.as_str() == "ralph" {
                    info!("I'm Ralph. Let's do this.");
                } else {
                    info!("Putting on my {} hat.", hat_id);
                }
            }
            last_hat = Some(hat_id.clone());
        }
        debug!(
            "Iteration {}/{} - {} active",
            iteration, config.event_loop.max_iterations, hat_id
        );

        // A script hat runs its command instead of a model: consume its
        // triggers without building a prompt. `None` means it started nothing
        // (e.g. max_activations reached), so go round again.
        let script_triggers = if event_loop.is_script_hat(&preview_display_hat) {
            match event_loop.begin_script_iteration(&preview_display_hat) {
                Some(triggers) => Some(triggers),
                None => continue,
            }
        } else {
            None
        };

        // Build prompt for this hat
        let prompt = if script_triggers.is_some() {
            String::new()
        } else {
            match event_loop.build_prompt(&hat_id) {
                Some(p) => p,
                None => {
                    error!("Failed to build prompt for hat '{}'", hat_id);
                    continue;
                }
            }
        };

        let display_hat =
            resolve_display_hat_for_execution(&event_loop, &hat_id, &preview_display_hat);

        // Log full prompt to diagnostics (RALPH_DIAGNOSTICS=1)
        if script_triggers.is_none() {
            event_loop.log_prompt(iteration, display_hat.as_str(), &prompt);
        }

        let hat_display = event_loop
            .registry()
            .get(&display_hat)
            .map(|hat| hat.name.clone())
            .unwrap_or_else(|| display_hat.as_str().to_string());

        // Update RPC shared hat state so get_state reflects the current iteration's hat.
        if let Some(ref shared) = rpc_dispatcher_started
            && let Ok(mut guard) = shared.hat.lock()
        {
            *guard = (display_hat.as_str().to_string(), hat_display.clone());
        }

        // Track iteration start time for RPC iteration_end duration calculation
        // (cheap to create even when not in RPC mode)
        let iteration_started_at = std::time::Instant::now();

        // Emit RPC iteration_start event after prompt construction so the displayed
        // hat matches the one actually selected for execution.
        if let Some(ref tx) = rpc_event_tx {
            let started_at = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64;
            let start_event = RpcEvent::IterationStart {
                iteration,
                max_iterations: Some(config.event_loop.max_iterations),
                hat: display_hat.as_str().to_string(),
                hat_display: hat_display.clone(),
                backend: if script_triggers.is_some() {
                    SCRIPT_BACKEND.to_string()
                } else {
                    config.cli.backend.clone()
                },
                started_at,
            };
            let _ = tx.try_send(start_event);
        }

        // Per spec: Print iteration demarcation separator
        // "Each iteration must be clearly demarcated in the output so users can
        // visually distinguish where one iteration ends and another begins."
        // Skip when TUI is enabled - TUI has its own header showing iteration info
        // Skip in RPC mode - JSON events replace console output
        // The budget fraction counts model iterations only: script runs
        // don't count toward max_iterations.
        let budget_iteration = if script_triggers.is_some() {
            event_loop.state().model_iterations()
        } else {
            event_loop.state().model_iterations() + 1
        };
        if tui_state.is_none() && !enable_rpc {
            let separator_hat = if script_triggers.is_some() {
                format!("{} (script)", display_hat.as_str())
            } else {
                display_hat.as_str().to_string()
            };
            print_iteration_separator(
                iteration,
                &separator_hat,
                event_loop.state().elapsed(),
                budget_iteration,
                config.event_loop.max_iterations,
                use_colors,
            );
        }

        // In verbose mode, print the full prompt before execution
        if verbosity == Verbosity::Verbose && script_triggers.is_none() {
            eprintln!("\n{}", "=".repeat(80));
            eprintln!("PROMPT FOR {} (iteration {})", hat_id, iteration);
            eprintln!("{}", "-".repeat(80));
            eprintln!("{}", prompt);
            eprintln!("{}\n", "=".repeat(80));
        }

        // Execute the prompt (interactive or autonomous mode)
        // Determine which backend to use for this hat and the appropriate timeout
        // Hat-level backend configuration takes precedence over global cli.backend

        // Step 1: Get hat configuration for the active hat
        // Use display_hat (the active hat) instead of hat_id ("ralph" in multi-hat mode)
        let hat_config_opt = event_loop.registry().get_config(&display_hat);

        // Step 2: Resolve the backend this hat launches and the backend name used
        // for timeout resolution. A script hat launches no backend; its timeout
        // default still comes from the global backend's adapter.
        let (effective_backend, backend_name_for_timeout): (CliBackend, String) =
            if script_triggers.is_some() {
                (backend.clone(), config.cli.backend.clone())
            } else {
                resolve_hat_backend(display_hat.as_str(), hat_config_opt, &config.cli, &backend)
                    .context("aborting iteration (fail-closed)")?
            };

        // Step 3: R13 per-worker timeout — active hat.timeout, else the resolved
        // adapter settings timeout for the effective backend (override → default
        // → built-in 300s). aggregate.timeout is excluded (aggregator-wait only).
        let hat_timeout = hat_config_opt.and_then(|c| c.timeout);
        let timeout_secs = config.per_worker_timeout_secs(hat_timeout, &backend_name_for_timeout);
        let timeout = Some(Duration::from_secs(timeout_secs));
        let wall_limit = sequential_wall_limit(timeout_secs, user_interactive, hat_timeout);
        let backend_label = if script_triggers.is_some() {
            SCRIPT_BACKEND.to_string()
        } else {
            backend_name_for_timeout.clone()
        };

        // For TUI mode, get the shared lines buffer for this iteration.
        // The buffer is owned by TuiState's IterationBuffer, so writes from
        // TuiStreamHandler appear immediately in the TUI (real-time streaming).
        let tui_lines: Option<Arc<std::sync::Mutex<Vec<ratatui::text::Line<'static>>>>> =
            if let Some(ref state) = tui_state {
                // Start new iteration and get handle to the LATEST iteration's lines buffer.
                // We must use latest_iteration_lines_handle() instead of current_iteration_lines_handle()
                // because the user may be viewing an older iteration while a new one executes.
                prepare_tui_iteration(
                    state,
                    hat_display.clone(),
                    backend_label.clone(),
                    config.event_loop.max_iterations,
                )
            } else {
                None
            };

        // Race execution against interrupt signal for immediate termination on Ctrl+C
        let mut interrupt_rx_clone = interrupt_rx.clone();
        let interrupt_rx_for_pty = interrupt_rx.clone();
        let tui_lines_for_pty = tui_lines.clone();
        let rpc_stdout_for_pty = rpc_stdout.clone();
        let execute_future = async {
            if let Some(triggers) = script_triggers.as_deref() {
                let report = execute_script_hat(ScriptHatRequest {
                    hat_id: &display_hat,
                    argv: hat_config_opt
                        .and_then(|c| c.run.as_ref())
                        .map(|run| run.argv())
                        .unwrap_or_default(),
                    triggers,
                    iteration,
                    loop_id: &loop_id,
                    workspace_root: &config.core.workspace_root,
                    events_file: &resolve_current_events_path(&ctx),
                    timeout_secs,
                    max_output_bytes: DEFAULT_SCRIPT_HAT_MAX_OUTPUT_BYTES,
                })
                .await;
                show_script_output(
                    &report,
                    &display_hat,
                    iteration,
                    verbosity,
                    tui_lines_for_pty,
                    rpc_stdout_for_pty,
                );
                let outcome = ExecutionOutcome {
                    output: String::new(),
                    success: report.succeeded(),
                    post_event_grace_expired: false,
                    timed_out: false,
                    stall_reason: None,
                    termination: None,
                    total_cost_usd: 0.0,
                    input_tokens: 0,
                    output_tokens: 0,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    context_window: 0,
                    context_tokens: 0,
                    num_turns: 0,
                };
                Ok((outcome, Some(report)))
            } else if effective_backend.output_format == BackendOutputFormat::Acp {
                let acp_future = execute_acp(
                    &effective_backend,
                    &config,
                    &prompt,
                    verbosity,
                    tui_lines_for_pty,
                    rpc_stdout_for_pty,
                    iteration,
                    display_hat.as_str(),
                    &backend_name_for_timeout,
                );
                let outcome = match wall_limit {
                    Some(limit) => match tokio::time::timeout(limit, acp_future).await {
                        Ok(res) => res?,
                        Err(_) => {
                            warn!(
                                hat = %display_hat.as_str(),
                                timeout_secs = limit.as_secs(),
                                "ACP hat activation hit wall-clock timeout"
                            );
                            ExecutionOutcome {
                                output: String::new(),
                                success: false,
                                post_event_grace_expired: false,
                                timed_out: true,
                                stall_reason: None,
                                termination: None,
                                total_cost_usd: 0.0,
                                input_tokens: 0,
                                output_tokens: 0,
                                cache_read_tokens: 0,
                                cache_write_tokens: 0,
                                context_window: 0,
                                context_tokens: 0,
                                num_turns: 0,
                            }
                        }
                    },
                    None => acp_future.await?,
                };
                Ok((outcome, None))
            } else if use_pty {
                execute_pty(
                    pty_executor.as_mut(),
                    &effective_backend,
                    &config,
                    &prompt,
                    user_interactive,
                    wall_limit,
                    interrupt_rx_for_pty,
                    verbosity,
                    tui_lines_for_pty,
                    rpc_stdout_for_pty,
                    iteration,
                    display_hat.as_str(),
                    &backend_name_for_timeout,
                )
                .await
                .map(|outcome| (outcome, None))
            } else {
                let mut executor = CliExecutor::new(effective_backend.clone());
                if let Some(limit) = wall_limit {
                    executor.set_wall_limit(limit);
                }
                executor.set_stall_detection(
                    config.event_loop.stall_detection.clone(),
                    config.core.workspace_root.clone(),
                );
                let result = executor
                    .execute(&prompt, stdout(), timeout, verbosity == Verbosity::Verbose)
                    .await?;
                let stall_reason = result
                    .stall
                    .as_ref()
                    .map(ralph_adapters::StallTrigger::summary);
                let hat_timed_out =
                    result.timed_out && !result.post_event_grace_expired && stall_reason.is_none();
                // Pi-family backends carry pre-parsed assistant text (the
                // processor owns extraction, including the mandatory final-text
                // fallback); other backends keep normalizing the raw stream.
                // Metrics come from the structured result whenever the executor
                // parsed one (Pi-family and Claude stream-json).
                let output = if hat_timed_out || stall_reason.is_some() {
                    String::new()
                } else {
                    match &result.extracted_text {
                        Some(text) => text.clone(),
                        None => normalize_cli_output_for_parsing(
                            effective_backend.output_format,
                            &result.output,
                        ),
                    }
                };
                let metrics = result.session_result.as_ref();
                Ok((
                    ExecutionOutcome {
                        output,
                        success: result.success && !hat_timed_out && stall_reason.is_none(),
                        post_event_grace_expired: result.post_event_grace_expired,
                        timed_out: hat_timed_out,
                        stall_reason,
                        termination: None,
                        total_cost_usd: metrics.map_or(0.0, |m| m.total_cost_usd),
                        input_tokens: metrics.map_or(0, |m| m.input_tokens),
                        output_tokens: metrics.map_or(0, |m| m.output_tokens),
                        cache_read_tokens: metrics.map_or(0, |m| m.cache_read_tokens),
                        cache_write_tokens: metrics.map_or(0, |m| m.cache_write_tokens),
                        context_window: reported_or_configured_context_window(
                            metrics.map_or(0, |m| m.context_window),
                            context_window_for_backend(&config, &backend_name_for_timeout),
                        ),
                        // Peak per-turn live context, as the PTY path records it.
                        context_tokens: metrics.map_or(0, |m| m.input_tokens),
                        num_turns: metrics.map_or(0, |m| m.num_turns),
                    },
                    None,
                ))
            }
        };

        let (outcome, script_report) = tokio::select! {
            result = execute_future => result?,
            _ = interrupt_rx_clone.changed() => {
                // Immediately terminate children via process group signal
                #[cfg(unix)]
                {
                    use nix::sys::signal::{killpg, Signal};
                    use nix::unistd::getpgrp;
                    let pgid = getpgrp();
                    debug!("Sending SIGTERM to process group {}", pgid);
                    // Hook commands and script hats run in their own process
                    // groups, so signal those too.
                    ralph_core::signal_active_hook_process_groups(Signal::SIGTERM);
                    let _ = killpg(pgid, Signal::SIGTERM);

                    // Wait briefly for graceful exit, then SIGKILL
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    ralph_core::signal_active_hook_process_groups(Signal::SIGKILL);
                    let _ = killpg(pgid, Signal::SIGKILL);
                }

                break 'run (TerminationReason::Interrupted, ExitMode::Signal);
            }
        };

        if let Some(reason) = outcome.termination {
            break 'run (reason, ExitMode::Normal);
        }

        let iteration_duration_ms = iteration_started_at.elapsed().as_millis() as u64;
        let summary_metrics = IterationSummaryMetrics {
            duration_ms: iteration_duration_ms,
            total_cost_usd: outcome.total_cost_usd,
            num_turns: outcome.num_turns,
            input_tokens: outcome.input_tokens,
            output_tokens: outcome.output_tokens,
            cache_read_tokens: outcome.cache_read_tokens,
            cache_write_tokens: outcome.cache_write_tokens,
            context_window: outcome.context_window,
            context_tokens: outcome.context_tokens,
        };

        let output = outcome.output;
        let success = outcome.success;
        let post_event_grace_expired = outcome.post_event_grace_expired;
        let stall_reason = outcome.stall_reason;
        let hat_stalled = stall_reason.is_some();
        let hat_timed_out = outcome.timed_out && !post_event_grace_expired && !hat_stalled;
        let discard_partial = hat_timed_out || hat_stalled;

        // Note: TUI lines are now written directly to IterationBuffer during streaming,
        // so no post-execution transfer is needed.
        if let Some(mut s) = tui_state.as_ref().and_then(|state| state.lock().ok()) {
            s.finish_latest_iteration();
        }

        // Emit RPC iteration_end event
        if let Some(ref tx) = rpc_event_tx {
            // Check if this iteration's output contains LOOP_COMPLETE
            let loop_complete_triggered = output.contains(&config.event_loop.completion_promise);
            let iteration_cost_usd = outcome.total_cost_usd;
            if let Some(ref shared) = rpc_dispatcher_started
                && let Ok(mut guard) = shared.total_cost_usd.lock()
            {
                *guard += iteration_cost_usd;
            }
            let end_event = RpcEvent::IterationEnd {
                iteration,
                duration_ms: iteration_duration_ms,
                cost_usd: iteration_cost_usd,
                input_tokens: outcome.input_tokens,
                output_tokens: outcome.output_tokens,
                cache_read_tokens: outcome.cache_read_tokens,
                cache_write_tokens: outcome.cache_write_tokens,
                context_window: outcome.context_window,
                context_tokens: outcome.context_tokens,
                loop_complete_triggered,
            };
            let _ = tx.try_send(end_event);
        }

        // Cost must be added before termination checks (in `process_output`
        // below) so max_cost applies across iterations and across --continue
        // resumes, and before the footer so its running total includes this
        // iteration.
        event_loop.add_cost(outcome.total_cost_usd);
        event_loop.record_tokens(
            &display_hat,
            outcome.input_tokens.saturating_add(outcome.output_tokens),
        );

        // Per-iteration footer for --no-tui: one line with budget/cost/elapsed
        // so tailing agents can catch runaway loops without parsing events.
        if tui_state.is_none() && !enable_rpc {
            let iter_duration = iteration_started_at.elapsed();
            print_iteration_footer(
                budget_iteration,
                config.event_loop.max_iterations,
                iter_duration,
                event_loop.state().elapsed(),
                outcome.total_cost_usd,
                event_loop.state().cumulative_cost,
                use_colors,
            );
        }

        // Log events from output before processing (skip for timed-out or stalled activations whose output is discarded)
        if !discard_partial {
            log_events_from_output(
                &mut event_logger,
                iteration,
                &hat_id,
                &output,
                event_loop.registry(),
            );
        }

        // Emit synthetic iteration.summary row to events.jsonl (spec §10).
        log_iteration_summary(
            &mut event_logger,
            iteration,
            &backend_label,
            summary_metrics,
        );

        // Update LoopState peak context-token tracking (spec §11).
        event_loop.record_iteration_tokens(&hat_id, outcome.context_tokens);
        event_loop.log_iteration_performance(
            iteration,
            &hat_id,
            iteration_duration_ms,
            outcome.input_tokens,
            outcome.output_tokens,
        );

        let termination = if let Some(ref reason) = stall_reason {
            event_loop.process_stalled_output(&display_hat, reason)
        } else {
            event_loop.process_output(&hat_id, &output, success)
        };

        // A script that failed after emitting is not trusted: drop what it
        // emitted, so only `<hat>.failed` routes (published below).
        let script_discarded_events = match &script_report {
            Some(report) if !report.succeeded() => event_loop
                .discard_unread_events()
                .inspect_err(|e| warn!(error = %e, "Failed to discard a failed script's events"))
                .unwrap_or(0),
            _ => 0,
        };

        // A text backend terminated by the post-event grace deadline may have
        // completed its semantic handoff successfully even though the process
        // itself was force-terminated. If that apparent failure trips the
        // consecutive-failure limit, defer only that termination until the
        // durable JSONL event has been validated below.
        let defer_consecutive_failures =
            post_event_grace_expired && termination == Some(TerminationReason::ConsecutiveFailures);
        // A budget limit reached by the iteration that just ran must not mask that
        // iteration's own completion (#369). Defer it until this iteration's JSONL
        // events and text fallback have had a chance to complete the loop; if they
        // don't, the termination check at the top of the loop stops it with the
        // same reason before any further backend work starts.
        let defer_budget_limit = matches!(
            termination,
            Some(
                TerminationReason::MaxIterations
                    | TerminationReason::MaxRuntime
                    | TerminationReason::MaxCost
                    | TerminationReason::MaxTokens
            )
        );
        let termination = if defer_consecutive_failures || defer_budget_limit {
            None
        } else {
            termination
        };
        if let Err(e) = event_loop.save_loop_state(&loop_state_path) {
            warn!("Failed to persist loop state: {}", e);
        }
        if let Some(reason) = termination {
            if reason == TerminationReason::LoopStalled {
                let _ = event_loop.discard_unread_events();
            }
            // Per spec: Log "All done! {promise} detected." when completion promise found
            if reason == TerminationReason::CompletionPromise {
                info!(
                    "All done! {} detected.",
                    config.event_loop.completion_promise
                );
            }

            break 'run (reason, ExitMode::Normal);
        }

        // Check for planning session user responses (if in planning mode)
        if let Err(e) = check_planning_session_responses(&mut event_loop) {
            warn!(error = %e, "Failed to check planning session responses");
        }

        if !discard_partial {
            let should_dispatch_plan_created_hooks = event_loop
                .has_pending_plan_events_in_jsonl()
                .inspect_err(|e| {
                    warn!(
                        error = %e,
                        "Failed to inspect unread JSONL events for semantic plan.* topics"
                    )
                })
                .unwrap_or(false);

            if should_dispatch_plan_created_hooks
                && let Some(reason) = hooks
                    .dispatch(
                        &event_loop,
                        HookPhaseEvent::PrePlanCreated,
                        event_loop.state().iteration,
                        selected_hat_context(display_hat.as_str()),
                    )
                    .await?
            {
                break 'run (reason, ExitMode::Normal);
            }

            let pending_human_interact_context = event_loop
                .pending_human_interact_context_in_jsonl()
                .inspect_err(|e| {
                    warn!(
                        error = %e,
                        "Failed to inspect unread JSONL events for human.interact boundary"
                    )
                })
                .ok()
                .flatten();

            if let Some(human_interact_context) = pending_human_interact_context
                && let Some(reason) = hooks
                    .dispatch(
                        &event_loop,
                        HookPhaseEvent::PreHumanInteract,
                        event_loop.state().iteration,
                        HookPayloadContextInput {
                            human_interact: Some(human_interact_context),
                            ..selected_hat_context(display_hat.as_str())
                        },
                    )
                    .await?
            {
                break 'run (reason, ExitMode::Normal);
            }
        }

        // Read events from JSONL, partitioning wave events from regular events.
        // A timed-out or stalled sequential activation is not trusted: discard its unread
        // events and publish `<hat>.timeout` / stall recovery instead of routing partial output.
        let (processed_events, wave_events, hat_timeout_discarded) = if discard_partial {
            let discarded = event_loop
                .discard_unread_events()
                .inspect_err(|e| warn!(error = %e, "Failed to discard an interrupted hat's events"))
                .unwrap_or(0);
            (None, Vec::new(), discarded)
        } else {
            match event_loop.process_events_from_jsonl_with_waves() {
                Ok(result) => (Some(result.processed), result.wave_events, 0),
                Err(e) => {
                    warn!(error = %e, "Failed to read events from JSONL");
                    (None, Vec::new(), 0)
                }
            }
        };

        // Only durable events that survived JSONL processing can turn a
        // post-event grace termination into a successful iteration. The
        // textual `Event emitted:` marker alone is intentionally insufficient.
        let accepted_wave_event =
            ralph_core::detect_wave_events(&wave_events, event_loop.registry()).is_some();
        let accepted_jsonl_event = processed_events
            .as_ref()
            .is_some_and(|events| events.had_events)
            || accepted_wave_event;

        if post_event_grace_expired && accepted_jsonl_event {
            event_loop.reconcile_iteration_success();
        }

        if let Some(human_interact_context) = processed_events
            .as_ref()
            .and_then(|events| events.human_interact_context.clone())
            && let Some(reason) = hooks
                .dispatch(
                    &event_loop,
                    HookPhaseEvent::PostHumanInteract,
                    event_loop.state().iteration,
                    HookPayloadContextInput {
                        human_interact: Some(human_interact_context),
                        ..selected_hat_context(display_hat.as_str())
                    },
                )
                .await?
        {
            break 'run (reason, ExitMode::Normal);
        }

        if processed_events
            .as_ref()
            .is_some_and(|events| events.had_plan_events)
            && let Some(reason) = hooks
                .dispatch(
                    &event_loop,
                    HookPhaseEvent::PostPlanCreated,
                    event_loop.state().iteration,
                    selected_hat_context(display_hat.as_str()),
                )
                .await?
        {
            break 'run (reason, ExitMode::Normal);
        }

        let mut agent_wrote_events = processed_events
            .as_ref()
            .map(|events| events.had_events)
            .unwrap_or(false);

        let mut late_termination_reason: Option<TerminationReason> = None;
        if !agent_wrote_events && output_mentions_ralph_emit(&output) {
            match recover_expected_emit_after_output(&mut event_loop)
                .inspect_err(|e| warn!(error = %e, "Failed to recover expected emit events"))
                .ok()
            {
                Some(LateEventRecovery::PendingWork) => {
                    agent_wrote_events = true;
                }
                Some(LateEventRecovery::Terminate(reason)) => {
                    agent_wrote_events = true;
                    late_termination_reason = Some(reason);
                }
                Some(LateEventRecovery::NoLateEvents) | None => {
                    warn!(
                        hat = %hat_id.as_str(),
                        "Output indicated `ralph emit`, but no event became readable before fallback logic"
                    );
                }
            }
        }

        // Execute wave if wave events detected. Skip it when a budget limit is
        // deferred: the loop is about to stop, so no new workers may start.
        if !wave_events.is_empty() && !defer_budget_limit {
            handle_wave_events(
                &wave_events,
                &mut event_loop,
                &backend,
                &config,
                &ctx,
                &global_swarm_semaphore,
                effective_global_parallel_cap,
                use_colors,
                enable_rpc,
                rpc_event_tx.as_ref(),
                tui_state.as_ref(),
            )
            .await;
        }

        if hat_timed_out {
            let timeout_event =
                event_loop.publish_hat_timeout(&display_hat, timeout_secs, hat_timeout_discarded);
            let triggered = event_loop
                .registry()
                .find_by_trigger(timeout_event.topic.as_str());
            let record =
                EventRecord::new(iteration, display_hat.as_str(), &timeout_event, triggered);
            if let Err(e) = event_logger.log(&record) {
                warn!("Failed to log hat timeout event: {}", e);
            }
            let _ = event_loop.discard_unread_events();
        } else if let Some(ref reason) = stall_reason {
            let stalled_event =
                event_loop.publish_hat_stalled(&display_hat, reason, hat_timeout_discarded);
            let triggered = event_loop
                .registry()
                .find_by_trigger(stalled_event.topic.as_str());
            let record =
                EventRecord::new(iteration, display_hat.as_str(), &stalled_event, triggered);
            if let Err(e) = event_logger.log(&record) {
                warn!("Failed to log hat stalled event: {}", e);
            }
            let _ = event_loop.discard_unread_events();
        } else if let Some(report) = &script_report {
            // A completion or cancel promise is an emission even though Ralph
            // acts on it instead of publishing it (so `had_events` is false).
            let emitted_promise = processed_events
                .as_ref()
                .is_some_and(|events| events.had_promise_events);
            publish_script_outcome(
                &mut event_loop,
                &display_hat,
                report,
                agent_wrote_events || emitted_promise || !wave_events.is_empty(),
                script_discarded_events,
            );
        } else {
            maybe_inject_default_publishes(
                &mut event_loop,
                &display_hat,
                success,
                agent_wrote_events,
                !wave_events.is_empty(),
            );
        }

        // Check cancellation first (no chain validation) — takes priority over completion
        if let Some(reason) = event_loop.check_cancellation_event() {
            info!("Loop cancelled gracefully via loop.cancel event.");

            break 'run (reason, ExitMode::CancelEvent);
        }

        if let Some(reason) =
            late_termination_reason.or_else(|| event_loop.check_completion_event())
        {
            info!(
                "Completion event {} detected.",
                config.event_loop.completion_promise
            );

            break 'run (reason, ExitMode::Normal);
        }

        // Fallback: detect completion promise in output text.
        // Primary path is JSONL events (check_completion_event above).
        // This catches backends that output LOOP_COMPLETE as text — either
        // without `ralph emit` (e.g. kiro-cli) or alongside it (e.g. OpenCode
        // which writes both a JSONL event and prints "Event emitted:" to stdout).
        //
        // We route through check_completion_event() to ensure all safety checks
        // are applied (persistent mode suppression, required_events validation,
        // runtime task verification). No parallel termination path.
        if EventParser::contains_promise(&output, &config.event_loop.completion_promise) {
            event_loop.request_completion_from_text_fallback();
            if let Some(reason) = event_loop.check_completion_event() {
                info!(
                    "Completion promise {} detected in output text.",
                    config.event_loop.completion_promise
                );

                break 'run (reason, ExitMode::Normal);
            }
            // Safety check rejected completion (persistent mode, missing required
            // events, open tasks, etc.) — continue the loop normally.
        }

        // Precheck validation: Warn if no pending events after processing output
        // Per EventLoop doc: "Use has_pending_events after process_output to detect
        // if the LLM failed to publish an event."
        if !event_loop.has_pending_events() {
            let expected = event_loop.get_hat_publishes(&hat_id);
            debug!(
                hat = %hat_id.as_str(),
                expected_topics = ?expected,
                "No pending events after iteration. Agent may have failed to publish a valid event. \
                 Expected one of: {:?}. Loop will terminate on next iteration.",
                expected
            );
        }

        // Cooldown delay between iterations (skip for human events)
        let cooldown = config.event_loop.cooldown_delay_seconds;
        if cooldown > 0 && !defer_budget_limit && !event_loop.has_pending_human_events() {
            debug!(
                delay_seconds = cooldown,
                "Cooldown delay before next iteration"
            );
            tokio::time::sleep(Duration::from_secs(cooldown)).await;
        }
    };

    // An explicit loop.cancel bypasses lifecycle hooks but still publishes loop.terminate.
    if mode != ExitMode::CancelEvent {
        let (phase, _) = loop_termination_phase_events(&reason);
        reason = hooks
            .dispatch_termination(&event_loop, phase, reason)
            .await?;
    }

    let terminate_event = event_loop.publish_terminate_event(&reason);
    log_terminate_event(
        &mut event_logger,
        event_loop.state().iteration,
        &terminate_event,
    );

    if mode != ExitMode::CancelEvent {
        // A stop or restart during a pre-hook suspension can change this phase.
        let (_, phase) = loop_termination_phase_events(&reason);
        reason = hooks
            .dispatch_termination(&event_loop, phase, reason)
            .await?;
    }

    let state = event_loop.state();
    record_termination(
        &reason,
        state,
        Path::new(&config.core.scratchpad.path),
        loop_history.as_ref(),
    );

    if let Some((id, queue)) = &merge_loop {
        finish_merge_loop(queue, id, &reason);
    }
    if let Some(context) = &loop_context {
        if matches!(reason, TerminationReason::CompletionPromise) {
            // Merge loops must never enqueue themselves.
            if merge_loop.is_none() {
                land_loop(context, &prompt_content, auto_merge, loop_history.as_ref());
            }
            if context.is_primary() {
                process_pending_merges(context.repo_root());
            }
        }
        if let Err(e) = LoopRegistry::new(context.repo_root()).deregister_current_process() {
            warn!("Failed to deregister loop from registry: {}", e);
        }
    }

    if !enable_tui && !enable_rpc {
        print_termination(&reason, state, use_colors, Some(&loop_id));
    }
    report_rpc_termination(
        &reason,
        state,
        rpc_dispatcher_started.as_ref(),
        rpc_event_tx.as_ref(),
    );

    if mode == ExitMode::Signal {
        let _ = terminated_tx.send(true);
    } else if let Some(handle) = tui_handle {
        // On natural completion, keep the TUI open until the user quits.
        let _ = handle.await;
    }
    Ok(reason)
}

fn record_termination(
    reason: &TerminationReason,
    state: &ralph_core::LoopState,
    scratchpad: &Path,
    history: Option<&LoopHistory>,
) {
    let scratchpad = scratchpad.exists().then_some(scratchpad);
    if let Err(e) =
        SummaryWriter::default().write(reason, state, scratchpad, get_last_commit_info().as_deref())
    {
        warn!("Failed to write summary file: {}", e);
    }

    if let Some(hist) = history {
        // History uses "completion_promise" where loop.terminate uses "completed".
        let reason_str = match reason {
            TerminationReason::CompletionPromise => "completion_promise",
            _ => reason.as_str(),
        };

        if matches!(reason, TerminationReason::Interrupted) {
            if let Err(e) = hist.record_terminated("SIGTERM") {
                warn!("Failed to record termination in history: {}", e);
            }
        } else if let Err(e) = hist.record_completed(reason_str) {
            warn!("Failed to record completion in history: {}", e);
        }
    }
}

fn finish_merge_loop(queue: &MergeQueue, loop_id: &str, reason: &TerminationReason) {
    if matches!(reason, TerminationReason::CompletionPromise) {
        // Get commit SHA from git rev-parse HEAD
        let commit = Command::new("git")
            .args(["rev-parse", "HEAD"])
            .output()
            .ok()
            .filter(|output| output.status.success())
            .and_then(|output| String::from_utf8(output.stdout).ok())
            .map(|sha| sha.trim().to_owned());

        match commit {
            Some(sha) => {
                if let Err(e) = queue.mark_merged(loop_id, &sha) {
                    warn!(loop_id = %loop_id, error = %e, "Failed to mark merge as completed");
                } else {
                    info!(loop_id = %loop_id, commit = %sha, "Merge completed successfully");
                }
            }
            None => {
                // Per spec: "If commit SHA cannot be resolved, mark as needs-review"
                if let Err(e) =
                    queue.mark_needs_review(loop_id, "merge complete but commit not found")
                {
                    warn!(loop_id = %loop_id, error = %e, "Failed to mark merge as needs-review");
                } else {
                    warn!(loop_id = %loop_id, "Merge completed but could not resolve commit SHA");
                }
            }
        }
    } else {
        // Any non-CompletionPromise termination → needs-review
        let reason_str = match reason {
            TerminationReason::MaxIterations => "max iterations reached",
            TerminationReason::MaxScriptRuns => "max script runs reached",
            TerminationReason::MaxRuntime => "max runtime exceeded",
            TerminationReason::MaxCost => "max cost exceeded",
            TerminationReason::MaxTokens => "max token budget exceeded",
            TerminationReason::ConsecutiveFailures => "consecutive failures",
            TerminationReason::LoopThrashing => "loop thrashing detected",
            TerminationReason::LoopStale => "stale loop detected",
            TerminationReason::LoopStalled => "loop stalled (no progress detected)",
            TerminationReason::ValidationFailure => "validation failure",
            TerminationReason::Stopped => "manually stopped",
            TerminationReason::Interrupted => "interrupted by signal",
            TerminationReason::CompletionPromise => unreachable!(),
            TerminationReason::RestartRequested => "restart requested",
            TerminationReason::WorkspaceGone => "workspace directory removed",
            TerminationReason::Cancelled => "cancelled by human",
        };
        if let Err(e) = queue.mark_needs_review(loop_id, reason_str) {
            warn!(loop_id = %loop_id, error = %e, "Failed to mark merge as needs-review");
        } else {
            info!(loop_id = %loop_id, reason = reason_str, "Merge marked as needs-review");
        }
    }
}

fn land_loop(ctx: &LoopContext, prompt: &str, auto_merge: bool, history: Option<&LoopHistory>) {
    match LoopCompletionHandler::new(auto_merge).handle_completion(ctx, prompt) {
        Ok(CompletionAction::None) => {
            debug!("Loop completed, no action needed");
        }
        Ok(CompletionAction::Landed { landing }) => {
            info!(
                committed = landing.committed,
                handoff = %landing.handoff_path,
                open_tasks = landing.open_task_count,
                "Primary loop landed successfully"
            );
        }
        Ok(CompletionAction::Enqueued { loop_id, landing }) => {
            info!(loop_id = %loop_id, "Loop queued for auto-merge");
            if let Some(ref l) = landing {
                debug!(
                    committed = l.committed,
                    handoff = %l.handoff_path,
                    "Landing completed before enqueue"
                );
            }
            if let Some(hist) = history {
                let _ = hist.record_merge_queued();
            }
            // Worktree loop exits cleanly; merge will be processed
            // when the primary loop completes and checks the queue
        }
        Ok(CompletionAction::ManualMerge {
            loop_id,
            worktree_path,
            landing,
        }) => {
            info!(
                loop_id = %loop_id,
                "Loop completed. To merge manually: cd {} && git merge",
                worktree_path
            );
            if let Some(ref l) = landing {
                debug!(
                    committed = l.committed,
                    handoff = %l.handoff_path,
                    "Landing completed (manual merge mode)"
                );
            }
        }
        Err(e) => {
            warn!("Completion handler failed: {}", e);
        }
    }
}

fn report_rpc_termination(
    reason: &TerminationReason,
    state: &ralph_core::LoopState,
    shared: Option<&RpcSharedState>,
    tx: Option<&tokio::sync::mpsc::Sender<RpcEvent>>,
) {
    // Mark RPC state as completed so get_state reflects termination
    if let Some(shared) = shared {
        shared
            .completed
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    // Emit RPC loop_terminated event
    if let Some(tx) = tx {
        let terminated_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        use ralph_proto::json_rpc::TerminationReason as RpcReason;
        let rpc_reason = match reason {
            TerminationReason::CompletionPromise => RpcReason::Completed,
            TerminationReason::MaxIterations => RpcReason::MaxIterations,
            TerminationReason::MaxScriptRuns => RpcReason::MaxScriptRuns,
            TerminationReason::MaxRuntime => RpcReason::MaxRuntime,
            TerminationReason::MaxCost => RpcReason::MaxCost,
            TerminationReason::ConsecutiveFailures => RpcReason::ConsecutiveFailures,
            TerminationReason::LoopThrashing => RpcReason::LoopThrashing,
            TerminationReason::LoopStale => RpcReason::LoopStale,
            TerminationReason::ValidationFailure => RpcReason::ValidationFailure,
            TerminationReason::Stopped => RpcReason::Stopped,
            TerminationReason::Interrupted => RpcReason::Interrupted,
            TerminationReason::RestartRequested => RpcReason::RestartRequested,
            TerminationReason::WorkspaceGone => RpcReason::WorkspaceGone,
            TerminationReason::Cancelled => RpcReason::Cancelled,
        };

        let accumulated_cost = shared
            .and_then(|s| s.total_cost_usd.lock().ok().map(|g| *g))
            .unwrap_or(0.0);

        let terminate_event = RpcEvent::LoopTerminated {
            reason: rpc_reason,
            exit_code: Some(reason.exit_code()),
            total_iterations: state.iteration,
            duration_ms: state.elapsed().as_millis() as u64,
            total_cost_usd: accumulated_cost,
            terminated_at,
        };
        let _ = tx.try_send(terminate_event);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LateEventRecovery {
    NoLateEvents,
    PendingWork,
    Terminate(TerminationReason),
}

const LATE_EVENT_RECOVERY_MAX_POLLS: u32 = 5;
const LATE_EVENT_RECOVERY_POLL_INTERVAL_MS: u64 = 50;
const EMIT_RECOVERY_MAX_POLLS: u32 = 20;
const EMIT_RECOVERY_POLL_INTERVAL_MS: u64 = 250;

fn poll_for_late_events(
    event_loop: &mut EventLoop,
    max_polls: u32,
    poll_interval_ms: u64,
) -> std::io::Result<LateEventRecovery> {
    for poll_attempt in 0..=max_polls {
        let processed = event_loop.process_events_from_jsonl()?;

        if let Some(reason) = event_loop.check_cancellation_event() {
            return Ok(LateEventRecovery::Terminate(reason));
        }

        if let Some(reason) = event_loop.check_completion_event() {
            return Ok(LateEventRecovery::Terminate(reason));
        }

        if event_loop.has_pending_events() {
            return Ok(LateEventRecovery::PendingWork);
        }

        let observed_events = processed.had_events
            || processed.has_orphans
            || processed.human_interact_context.is_some();

        if observed_events {
            debug!(
                had_events = processed.had_events,
                has_orphans = processed.has_orphans,
                had_human_interact = processed.human_interact_context.is_some(),
                "Late JSONL drain found events but no new pending work"
            );
            return Ok(LateEventRecovery::NoLateEvents);
        }

        if poll_attempt == max_polls {
            break;
        }

        std::thread::sleep(Duration::from_millis(poll_interval_ms));
    }

    Ok(LateEventRecovery::NoLateEvents)
}

fn recover_late_events_before_fallback(
    event_loop: &mut EventLoop,
) -> std::io::Result<LateEventRecovery> {
    poll_for_late_events(
        event_loop,
        LATE_EVENT_RECOVERY_MAX_POLLS,
        LATE_EVENT_RECOVERY_POLL_INTERVAL_MS,
    )
}

fn recover_expected_emit_after_output(
    event_loop: &mut EventLoop,
) -> std::io::Result<LateEventRecovery> {
    poll_for_late_events(
        event_loop,
        EMIT_RECOVERY_MAX_POLLS,
        EMIT_RECOVERY_POLL_INTERVAL_MS,
    )
}

fn output_mentions_ralph_emit(output: &str) -> bool {
    output.contains("ralph emit")
}

/// Shows a script hat's output where a model's output would go: the
/// in-process TUI buffer, the RPC stream (which also feeds a TUI parent
/// process), or the console.
fn show_script_output(
    report: &ScriptHatReport,
    hat_id: &HatId,
    iteration: u32,
    verbosity: Verbosity,
    tui_lines: Option<Arc<std::sync::Mutex<Vec<ratatui::text::Line<'static>>>>>,
    rpc_stdout: Option<Arc<std::sync::Mutex<std::io::Stdout>>>,
) {
    if let Some(lines) = tui_lines {
        let mut handler = TuiStreamHandler::with_lines(verbosity == Verbosity::Verbose, lines);
        handler.on_text(&report.display_markdown(hat_id));
        handler.flush_text_buffer();
    } else if let Some(writer) = rpc_stdout {
        let mut handler = JsonRpcStreamHandler::new(
            writer,
            iteration,
            Some(hat_id.as_str().to_string()),
            Some(SCRIPT_BACKEND.to_string()),
        );
        handler.on_text(&report.display_markdown(hat_id));
    } else if verbosity != Verbosity::Quiet {
        for line in report.display_lines(hat_id) {
            println!("{line}");
        }
    }
}

/// Injects `default_publishes` for a non-script hat turn that succeeded
/// (`exit 0`) without emitting any regular or wave events.
///
/// When a non-script backend exits non-zero (`!success`) without emitting valid
/// events, `default_publishes` is suppressed so downstream hats do not spin on
/// failed/empty work; Ralph's consecutive-failure and fallback recovery path
/// handles retries and termination instead.
fn maybe_inject_default_publishes(
    event_loop: &mut EventLoop,
    display_hat: &HatId,
    success: bool,
    agent_wrote_events: bool,
    has_wave_events: bool,
) -> bool {
    if agent_wrote_events || has_wave_events {
        return false;
    }

    if !success {
        warn!(
            hat = %display_hat.as_str(),
            consecutive_failures = event_loop.state().consecutive_failures,
            "Backend exited non-zero without emitting events; suppressing default_publishes"
        );
        return false;
    }

    // Prefer the displayed execution hat first so a non-emitting turn still
    // falls back to the hat the user actually saw in the banner.
    let mut fallback_hats = Vec::new();
    if display_hat.as_str() != "ralph" {
        fallback_hats.push(display_hat.clone());
    }
    for active_hat_id in event_loop.state().last_active_hat_ids.clone() {
        if !fallback_hats.contains(&active_hat_id) {
            fallback_hats.push(active_hat_id);
        }
    }

    for active_hat_id in &fallback_hats {
        event_loop.check_default_publishes(active_hat_id);
        if event_loop.has_pending_events() {
            return true; // One default is sufficient
        }
    }

    false
}

/// Publishes what a script hat run leads to, once its emitted events have
/// been processed: `<hat>.failed` for a failed command; for one that exited
/// 0 without emitting, `default_publishes` if set, else `<hat>.failed`.
fn publish_script_outcome(
    event_loop: &mut EventLoop,
    hat_id: &HatId,
    report: &ScriptHatReport,
    emitted: bool,
    discarded_events: usize,
) {
    match &report.failure {
        Some(failure) => event_loop.publish_script_failure(hat_id, failure, discarded_events),
        None if emitted => {}
        None => {
            let has_default = event_loop
                .registry()
                .get_config(hat_id)
                .is_some_and(|config| config.default_publishes.is_some());
            if has_default {
                event_loop.check_default_publishes(hat_id);
            } else {
                event_loop.publish_script_failure(hat_id, &ScriptFailure::NoEvents, 0);
            }
        }
    }
}

/// Which hat id a termination hook payload reports. When exactly one hat
/// ran in the most recent processed iteration, report it; otherwise keep
/// the pending-derived id — covering termination before any hat executed
/// as well as parallel configurations, where no single provenance exists.
fn termination_active_hat<'a>(
    last_active_hat_ids: &'a [HatId],
    pending_derived: &'a HatId,
) -> &'a HatId {
    match last_active_hat_ids {
        [hat] => hat,
        _ => pending_derived,
    }
}

fn resolve_display_hat_for_execution(
    event_loop: &EventLoop,
    hat_id: &HatId,
    preview_display_hat: &HatId,
) -> HatId {
    if hat_id.as_str() != "ralph" {
        return hat_id.clone();
    }

    event_loop
        .state()
        .last_active_hat_ids
        .first()
        .cloned()
        .unwrap_or_else(|| preview_display_hat.clone())
}

fn active_hat_context(hat: &str) -> HookPayloadContextInput {
    HookPayloadContextInput {
        active_hat: Some(hat.to_owned()),
        ..Default::default()
    }
}

fn selected_hat_context(hat: &str) -> HookPayloadContextInput {
    HookPayloadContextInput {
        selected_hat: Some(hat.to_owned()),
        ..active_hat_context(hat)
    }
}

fn termination_context(
    reason: &TerminationReason,
    context: HookPayloadContextInput,
) -> HookPayloadContextInput {
    HookPayloadContextInput {
        termination_reason: Some(reason.as_str().to_owned()),
        ..context
    }
}

fn loop_termination_phase_events(reason: &TerminationReason) -> (HookPhaseEvent, HookPhaseEvent) {
    if reason.is_success() {
        (
            HookPhaseEvent::PreLoopComplete,
            HookPhaseEvent::PostLoopComplete,
        )
    } else {
        (HookPhaseEvent::PreLoopError, HookPhaseEvent::PostLoopError)
    }
}

/// Lifecycle hooks share one metadata stream across all phases of a loop.
struct LoopHooks<'a> {
    loop_id: &'a str,
    ctx: &'a LoopContext,
    max_iterations: u32,
    engine: Option<HookEngine>,
    executor: HookExecutor,
    suspend: SuspendStateStore,
    metadata: serde_json::Map<String, serde_json::Value>,
}

impl<'a> LoopHooks<'a> {
    fn new(
        loop_id: &'a str,
        ctx: &'a LoopContext,
        max_iterations: u32,
        config: &ralph_core::HooksConfig,
    ) -> Self {
        Self {
            loop_id,
            ctx,
            max_iterations,
            engine: config.enabled.then(|| HookEngine::new(config)),
            executor: HookExecutor::new(),
            suspend: SuspendStateStore::new(ctx.workspace()),
            metadata: serde_json::Map::new(),
        }
    }

    fn payload(
        &self,
        iteration_current: u32,
        context: HookPayloadContextInput,
    ) -> HookPayloadBuilderInput {
        HookPayloadBuilderInput {
            loop_id: self.loop_id.to_owned(),
            is_primary: self.ctx.is_primary(),
            workspace: self.ctx.workspace().to_path_buf(),
            repo_root: self.ctx.repo_root().to_path_buf(),
            pid: std::process::id(),
            iteration_current,
            iteration_max: self.max_iterations,
            context: HookPayloadContextInput {
                metadata: self.metadata.clone(),
                ..context
            },
        }
    }

    fn run(
        &mut self,
        event_loop: &EventLoop,
        phase_event: HookPhaseEvent,
        iteration: u32,
        context: HookPayloadContextInput,
    ) -> Vec<HookDispatchOutcome> {
        let Some(engine) = &self.engine else {
            return Vec::new();
        };
        let resolved_hooks = engine.resolve_phase_event(phase_event);
        if resolved_hooks.is_empty() {
            return Vec::new();
        }

        let payload_input = self.payload(iteration, context);
        let payload = engine.build_payload(phase_event, payload_input);
        let stdin_payload = match serde_json::to_value(&payload) {
            Ok(value) => value,
            Err(error) => {
                warn!(
                    phase_event = %phase_event,
                    error = %error,
                    "Failed to serialize lifecycle hook payload; skipping phase-event dispatch"
                );
                return Vec::new();
            }
        };

        let outcomes: Vec<_> = resolved_hooks
            .iter()
            .map(|hook| self.run_hook(event_loop, hook, &stdin_payload))
            .collect();
        merge_accumulated_hook_metadata_from_outcomes(&mut self.metadata, &outcomes);
        outcomes
    }

    fn run_hook(
        &self,
        event_loop: &EventLoop,
        hook: &ResolvedHookSpec,
        stdin_payload: &serde_json::Value,
    ) -> HookDispatchOutcome {
        let attempt = |number| self.execute_hook_attempt(event_loop, hook, stdin_payload, number);
        let outcome = attempt(1);
        if outcome.disposition != HookDisposition::Suspend {
            return outcome;
        }

        let phase_event_key = hook.phase_event.as_str();
        let hook_name = hook.name.as_str();
        match hook.suspend_mode {
            HookSuspendMode::WaitForResume => outcome,
            HookSuspendMode::RetryBackoff => run_retry_backoff_policy(
                phase_event_key,
                hook_name,
                &RETRY_BACKOFF_DELAYS_MS,
                |delay, _| {
                    wait_for_retry_backoff_delay_with_signal_poll(self.ctx.workspace(), delay)
                },
                attempt,
                outcome,
            ),
            HookSuspendMode::WaitThenRetry => {
                let state = SuspendStateRecord::new(
                    self.loop_id,
                    hook.phase_event,
                    hook_name,
                    format_suspending_hook_reason(&outcome),
                    hook.suspend_mode,
                    chrono::Utc::now(),
                );
                if let Err(error) = self.suspend.write_suspend_state(&state) {
                    warn!(
                        phase_event = %phase_event_key,
                        hook_name = %hook_name,
                        error = %error,
                        "Failed to persist suspend-state for wait_then_retry; deferring to standard suspend handling"
                    );
                    return outcome;
                }
                warn!(
                    phase_event = %phase_event_key,
                    hook_name = %hook_name,
                    "Lifecycle hook requested suspend(wait_then_retry); entering wait-for-resume gate before single retry"
                );
                run_wait_then_retry_policy(
                    phase_event_key,
                    hook_name,
                    || wait_for_suspend_signal_with_poll(&self.suspend),
                    || {
                        self.suspend
                            .clear_suspend_state()
                            .context("Failed to clear wait_then_retry suspend-state after resume")
                            .map(|_| ())
                    },
                    || attempt(2),
                    outcome,
                )
            }
        }
    }

    fn execute_hook_attempt(
        &self,
        event_loop: &EventLoop,
        hook: &ResolvedHookSpec,
        stdin_payload: &serde_json::Value,
        retry_attempt: u32,
    ) -> HookDispatchOutcome {
        let phase_event = hook.phase_event;
        let phase_event_key = phase_event.as_str();
        let hook_name = hook.name.as_str();
        let on_error = hook.on_error;
        let suspend_mode = hook.suspend_mode;
        let retry_max_attempts = max_retry_attempts_for_suspend_mode(suspend_mode);
        let request = HookRunRequest {
            phase_event: phase_event_key.to_string(),
            hook_name: hook.name.clone(),
            command: hook.command.clone(),
            workspace_root: self.ctx.workspace().to_path_buf(),
            cwd: hook.cwd.clone(),
            env: hook.env.clone(),
            timeout_seconds: hook.timeout_seconds,
            max_output_bytes: hook.max_output_bytes,
            stdin_payload: stdin_payload.clone(),
            own_process_group: false,
        };

        match self.executor.run(request) {
            Ok(run_result) => {
                let run_disposition = classify_hook_disposition(on_error, &run_result);
                let mutation_parse_outcome =
                    parse_hook_mutation_stdout(&hook.mutate, hook_name, &run_result.stdout.content);
                let mutation_failure = if run_disposition == HookDisposition::Pass {
                    mutation_parse_failure(&mutation_parse_outcome)
                } else {
                    None
                };

                let disposition = if mutation_failure.is_some() {
                    disposition_from_on_error(on_error)
                } else {
                    run_disposition
                };

                let failure = if let Some(mutation_failure) = mutation_failure {
                    Some(mutation_failure)
                } else if run_disposition == HookDisposition::Pass {
                    None
                } else {
                    Some(HookDispatchFailure::HookRunFailed {
                        exit_code: run_result.exit_code,
                        timed_out: run_result.timed_out,
                    })
                };

                event_loop.log_hook_run_telemetry(HookRunTelemetryEntry::from_run_result(
                    self.loop_id,
                    phase_event_key,
                    hook_name,
                    disposition,
                    suspend_mode,
                    retry_attempt,
                    retry_max_attempts,
                    &run_result,
                ));

                if disposition == HookDisposition::Pass {
                    debug!(
                        phase_event = %phase_event_key,
                        hook_name = %hook_name,
                        duration_ms = run_result.duration_ms,
                        "Lifecycle hook executed successfully"
                    );
                } else {
                    let failure_detail = format_hook_failure_detail(failure.as_ref());
                    warn!(
                        phase_event = %phase_event_key,
                        hook_name = %hook_name,
                        disposition = ?disposition,
                        exit_code = ?run_result.exit_code,
                        timed_out = run_result.timed_out,
                        failure = %failure_detail,
                        "Lifecycle hook returned non-pass disposition; continuing"
                    );
                }

                HookDispatchOutcome {
                    phase_event,
                    hook_name: hook_name.to_string(),
                    disposition,
                    suspend_mode,
                    failure,
                    mutation_parse_outcome,
                }
            }
            Err(error) => {
                let disposition = disposition_from_on_error(on_error);

                warn!(
                    phase_event = %phase_event_key,
                    hook_name = %hook_name,
                    disposition = ?disposition,
                    error = %error,
                    "Lifecycle hook execution failed; continuing"
                );

                HookDispatchOutcome {
                    phase_event,
                    hook_name: hook_name.to_string(),
                    disposition,
                    suspend_mode,
                    failure: Some(HookDispatchFailure::HookExecutionError {
                        message: error.to_string(),
                    }),
                    mutation_parse_outcome: HookMutationParseOutcome::Disabled,
                }
            }
        }
    }

    // Do not borrow the event loop across the asynchronous suspension wait.
    fn dispatch(
        &mut self,
        event_loop: &EventLoop,
        phase: HookPhaseEvent,
        iteration: u32,
        context: HookPayloadContextInput,
    ) -> impl std::future::Future<Output = Result<Option<TerminationReason>>> + Send {
        let outcomes = self.run(event_loop, phase, iteration, context);
        async move {
            fail_if_blocking(&outcomes)?;
            wait_for_resume_if_suspended(&outcomes, self.loop_id, &self.suspend).await
        }
    }

    fn dispatch_termination(
        &mut self,
        event_loop: &EventLoop,
        phase: HookPhaseEvent,
        reason: TerminationReason,
    ) -> impl std::future::Future<Output = Result<TerminationReason>> + Send {
        // Terminal events have no subscribers. Report the executing hat when
        // unambiguous so authorization hooks see who requested completion.
        let pending = event_loop.get_active_hat_id();
        let hat = termination_active_hat(&event_loop.state().last_active_hat_ids, &pending);
        let context = termination_context(&reason, selected_hat_context(hat.as_str()));
        let outcome = self.dispatch(event_loop, phase, event_loop.state().iteration, context);
        async move { Ok(outcome.await?.unwrap_or(reason)) }
    }
}

const RETRY_BACKOFF_DELAYS_MS: [u64; 3] = [100, 200, 400];
const RETRY_BACKOFF_SIGNAL_POLL_INTERVAL_MS: u64 = 100;
const SUSPEND_WAIT_SIGNAL_POLL_INTERVAL_MS: u64 = 250;
const HOOK_MUTATION_PAYLOAD_METADATA_KEY: &str = "metadata";
const HOOK_MUTATION_METADATA_NAMESPACE_KEY: &str = "hook_metadata";

#[derive(Debug, Clone, PartialEq)]
enum HookMutationParseOutcome {
    Disabled,
    Parsed {
        namespaced_metadata: serde_json::Map<String, serde_json::Value>,
    },
    Invalid(HookMutationParseError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum HookMutationParseError {
    InvalidJson { message: String },
    InvalidSchema { message: String },
}

fn format_hook_mutation_parse_error(error: &HookMutationParseError) -> String {
    match error {
        HookMutationParseError::InvalidJson { message }
        | HookMutationParseError::InvalidSchema { message } => message.clone(),
    }
}

fn parse_hook_mutation_stdout(
    mutate: &HookMutationConfig,
    hook_name: &str,
    stdout: &str,
) -> HookMutationParseOutcome {
    if !mutate.enabled {
        return HookMutationParseOutcome::Disabled;
    }

    let parsed = match serde_json::from_str::<serde_json::Value>(stdout.trim()) {
        Ok(parsed) => parsed,
        Err(error) => {
            return HookMutationParseOutcome::Invalid(HookMutationParseError::InvalidJson {
                message: format!("mutation stdout is not valid JSON: {error}"),
            });
        }
    };

    let Some(payload_object) = parsed.as_object() else {
        return HookMutationParseOutcome::Invalid(HookMutationParseError::InvalidSchema {
            message: "mutation payload must be a JSON object".to_string(),
        });
    };

    if payload_object.len() != 1 || !payload_object.contains_key(HOOK_MUTATION_PAYLOAD_METADATA_KEY)
    {
        let keys = payload_object.keys().cloned().collect::<Vec<_>>();
        return HookMutationParseOutcome::Invalid(HookMutationParseError::InvalidSchema {
            message: format!(
                "mutation payload supports only '{{\"{HOOK_MUTATION_PAYLOAD_METADATA_KEY}\": {{...}}}}'; found keys: {keys:?}"
            ),
        });
    }

    let Some(metadata) = payload_object
        .get(HOOK_MUTATION_PAYLOAD_METADATA_KEY)
        .and_then(serde_json::Value::as_object)
        .cloned()
    else {
        return HookMutationParseOutcome::Invalid(HookMutationParseError::InvalidSchema {
            message: "mutation payload key 'metadata' must contain a JSON object".to_string(),
        });
    };

    let mut namespaced_metadata = serde_json::Map::new();
    if let Err(error) = merge_hook_metadata_namespace(&mut namespaced_metadata, hook_name, metadata)
    {
        return HookMutationParseOutcome::Invalid(error);
    }

    HookMutationParseOutcome::Parsed {
        namespaced_metadata,
    }
}

fn merge_hook_metadata_namespace(
    accumulated_metadata: &mut serde_json::Map<String, serde_json::Value>,
    hook_name: &str,
    metadata: serde_json::Map<String, serde_json::Value>,
) -> std::result::Result<(), HookMutationParseError> {
    if hook_name.trim().is_empty() {
        return Err(HookMutationParseError::InvalidSchema {
            message: "hook metadata namespace requires non-empty hook name".to_string(),
        });
    }

    let namespace = accumulated_metadata
        .entry(HOOK_MUTATION_METADATA_NAMESPACE_KEY.to_string())
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));

    let Some(namespace_object) = namespace.as_object_mut() else {
        return Err(HookMutationParseError::InvalidSchema {
            message: format!(
                "metadata namespace '{HOOK_MUTATION_METADATA_NAMESPACE_KEY}' must be a JSON object"
            ),
        });
    };

    namespace_object.insert(hook_name.to_string(), serde_json::Value::Object(metadata));
    Ok(())
}

fn merge_namespaced_hook_metadata(
    accumulated_metadata: &mut serde_json::Map<String, serde_json::Value>,
    namespaced_metadata: &serde_json::Map<String, serde_json::Value>,
) -> std::result::Result<(), HookMutationParseError> {
    let Some(namespace_object) = namespaced_metadata
        .get(HOOK_MUTATION_METADATA_NAMESPACE_KEY)
        .and_then(serde_json::Value::as_object)
    else {
        return Err(HookMutationParseError::InvalidSchema {
            message: format!(
                "parsed mutation metadata must contain object key '{HOOK_MUTATION_METADATA_NAMESPACE_KEY}'"
            ),
        });
    };

    for (hook_name, metadata_value) in namespace_object {
        let Some(metadata_object) = metadata_value.as_object().cloned() else {
            return Err(HookMutationParseError::InvalidSchema {
                message: format!(
                    "parsed metadata entry for hook '{hook_name}' must be a JSON object"
                ),
            });
        };

        merge_hook_metadata_namespace(accumulated_metadata, hook_name, metadata_object)?;
    }

    Ok(())
}

fn merge_accumulated_hook_metadata_from_outcomes(
    accumulated_hook_metadata: &mut serde_json::Map<String, serde_json::Value>,
    outcomes: &[HookDispatchOutcome],
) {
    for outcome in outcomes {
        let HookMutationParseOutcome::Parsed {
            namespaced_metadata,
        } = &outcome.mutation_parse_outcome
        else {
            continue;
        };

        if let Err(error) =
            merge_namespaced_hook_metadata(accumulated_hook_metadata, namespaced_metadata)
        {
            warn!(
                phase_event = %outcome.phase_event,
                hook_name = %outcome.hook_name,
                error = ?error,
                "Failed to merge parsed hook mutation metadata; ignoring mutation output"
            );
        }
    }
}

fn mutation_parse_failure(
    mutation_parse_outcome: &HookMutationParseOutcome,
) -> Option<HookDispatchFailure> {
    let HookMutationParseOutcome::Invalid(error) = mutation_parse_outcome else {
        return None;
    };

    Some(HookDispatchFailure::InvalidMutationOutput {
        message: format_hook_mutation_parse_error(error),
    })
}

fn max_retry_attempts_for_suspend_mode(suspend_mode: HookSuspendMode) -> u32 {
    match suspend_mode {
        HookSuspendMode::WaitForResume => 1,
        HookSuspendMode::RetryBackoff => RETRY_BACKOFF_DELAYS_MS.len() as u32 + 1,
        HookSuspendMode::WaitThenRetry => 2,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SuspendWaitOutcome {
    Resume,
    Stop,
    Restart,
}

#[derive(Debug, Clone, PartialEq)]
struct HookDispatchOutcome {
    phase_event: HookPhaseEvent,
    hook_name: String,
    disposition: HookDisposition,
    suspend_mode: HookSuspendMode,
    failure: Option<HookDispatchFailure>,
    mutation_parse_outcome: HookMutationParseOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum HookDispatchFailure {
    HookRunFailed {
        exit_code: Option<i32>,
        timed_out: bool,
    },
    HookExecutionError {
        message: String,
    },
    InvalidMutationOutput {
        message: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RetryBackoffDelayOutcome {
    Elapsed,
    StopRequested,
    RestartRequested,
}

fn run_retry_backoff_policy<FWaitForDelay, FRunRetryAttempt>(
    phase_event_key: &str,
    hook_name: &str,
    backoff_delays_ms: &[u64],
    mut wait_for_delay: FWaitForDelay,
    mut run_retry_attempt: FRunRetryAttempt,
    mut outcome: HookDispatchOutcome,
) -> HookDispatchOutcome
where
    FWaitForDelay: FnMut(Duration, usize) -> RetryBackoffDelayOutcome,
    FRunRetryAttempt: FnMut(u32) -> HookDispatchOutcome,
{
    for (retry_attempt, backoff_delay_ms) in backoff_delays_ms.iter().copied().enumerate() {
        match wait_for_delay(Duration::from_millis(backoff_delay_ms), retry_attempt + 1) {
            RetryBackoffDelayOutcome::Elapsed => {}
            RetryBackoffDelayOutcome::StopRequested => {
                info!(
                    phase_event = %phase_event_key,
                    hook_name = %hook_name,
                    retry_attempt = retry_attempt + 1,
                    "Stop requested while waiting for retry_backoff retry; deferring to suspend termination handling"
                );
                break;
            }
            RetryBackoffDelayOutcome::RestartRequested => {
                info!(
                    phase_event = %phase_event_key,
                    hook_name = %hook_name,
                    retry_attempt = retry_attempt + 1,
                    "Restart requested while waiting for retry_backoff retry; deferring to suspend termination handling"
                );
                break;
            }
        }

        outcome = run_retry_attempt(retry_attempt as u32 + 2);

        if outcome.disposition == HookDisposition::Pass {
            info!(
                phase_event = %phase_event_key,
                hook_name = %hook_name,
                retry_attempt = retry_attempt + 1,
                "Lifecycle hook recovered under retry_backoff"
            );
            return outcome;
        }

        if outcome.disposition != HookDisposition::Suspend {
            return outcome;
        }
    }

    warn!(
        phase_event = %phase_event_key,
        hook_name = %hook_name,
        retry_attempts = backoff_delays_ms.len(),
        "Lifecycle hook retry_backoff policy exhausted; entering suspended wait_for_resume fallback"
    );

    outcome
}

fn run_wait_then_retry_policy<FWaitForSignal, FClearSuspendState, FRunRetryAttempt>(
    phase_event_key: &str,
    hook_name: &str,
    mut wait_for_signal: FWaitForSignal,
    mut clear_suspend_state: FClearSuspendState,
    mut run_retry_attempt: FRunRetryAttempt,
    outcome: HookDispatchOutcome,
) -> HookDispatchOutcome
where
    FWaitForSignal: FnMut() -> Result<SuspendWaitOutcome>,
    FClearSuspendState: FnMut() -> Result<()>,
    FRunRetryAttempt: FnMut() -> HookDispatchOutcome,
{
    let wait_outcome = match wait_for_signal() {
        Ok(wait_outcome) => wait_outcome,
        Err(error) => {
            warn!(
                phase_event = %phase_event_key,
                hook_name = %hook_name,
                error = %error,
                "wait_then_retry gate failed while polling suspend signals; deferring to standard suspend handling"
            );
            return outcome;
        }
    };

    match wait_outcome {
        SuspendWaitOutcome::Stop => {
            info!(
                phase_event = %phase_event_key,
                hook_name = %hook_name,
                "Stop requested while waiting under wait_then_retry; deferring to suspend termination handling"
            );
            outcome
        }
        SuspendWaitOutcome::Restart => {
            info!(
                phase_event = %phase_event_key,
                hook_name = %hook_name,
                "Restart requested while waiting under wait_then_retry; deferring to suspend termination handling"
            );
            outcome
        }
        SuspendWaitOutcome::Resume => {
            if let Err(error) = clear_suspend_state() {
                warn!(
                    phase_event = %phase_event_key,
                    hook_name = %hook_name,
                    error = %error,
                    "Failed to clear wait_then_retry suspend-state after resume; deferring to standard suspend handling"
                );
                return outcome;
            }

            let retry_outcome = run_retry_attempt();

            if retry_outcome.disposition == HookDisposition::Pass {
                info!(
                    phase_event = %phase_event_key,
                    hook_name = %hook_name,
                    "Lifecycle hook recovered under wait_then_retry"
                );
            }

            retry_outcome
        }
    }
}

fn wait_for_retry_backoff_delay_with_signal_poll(
    workspace_root: &Path,
    backoff_delay: Duration,
) -> RetryBackoffDelayOutcome {
    if backoff_delay.is_zero() {
        return RetryBackoffDelayOutcome::Elapsed;
    }

    let poll_interval = Duration::from_millis(RETRY_BACKOFF_SIGNAL_POLL_INTERVAL_MS);
    let sleep_started_at = std::time::Instant::now();

    loop {
        if is_stop_requested(workspace_root) {
            return RetryBackoffDelayOutcome::StopRequested;
        }

        if is_restart_requested(workspace_root) {
            return RetryBackoffDelayOutcome::RestartRequested;
        }

        let elapsed = sleep_started_at.elapsed();
        if elapsed >= backoff_delay {
            return RetryBackoffDelayOutcome::Elapsed;
        }

        let remaining = backoff_delay.saturating_sub(elapsed);
        std::thread::sleep(std::cmp::min(remaining, poll_interval));
    }
}

fn wait_for_suspend_signal_with_poll(
    suspend_state_store: &SuspendStateStore,
) -> Result<SuspendWaitOutcome> {
    let poll_interval = Duration::from_millis(SUSPEND_WAIT_SIGNAL_POLL_INTERVAL_MS);

    loop {
        if is_stop_requested(suspend_state_store.workspace_root()) {
            return Ok(SuspendWaitOutcome::Stop);
        }

        if is_restart_requested(suspend_state_store.workspace_root()) {
            return Ok(SuspendWaitOutcome::Restart);
        }

        if suspend_state_store
            .consume_resume_requested()
            .context("Failed to consume resume signal while suspended")?
        {
            return Ok(SuspendWaitOutcome::Resume);
        }

        std::thread::sleep(poll_interval);
    }
}

fn fail_if_blocking(outcomes: &[HookDispatchOutcome]) -> Result<()> {
    let Some(blocking_outcome) = outcomes
        .iter()
        .find(|outcome| outcome.disposition == HookDisposition::Block)
    else {
        return Ok(());
    };

    let boundary = match blocking_outcome.phase_event {
        HookPhaseEvent::PreLoopStart | HookPhaseEvent::PostLoopStart => "loop.start",
        HookPhaseEvent::PreIterationStart | HookPhaseEvent::PostIterationStart => "iteration.start",
        HookPhaseEvent::PrePlanCreated | HookPhaseEvent::PostPlanCreated => "plan.created",
        HookPhaseEvent::PreHumanInteract | HookPhaseEvent::PostHumanInteract => "human.interact",
        HookPhaseEvent::PreLoopComplete
        | HookPhaseEvent::PostLoopComplete
        | HookPhaseEvent::PreLoopError
        | HookPhaseEvent::PostLoopError => "loop termination",
    };
    let reason = format_blocking_hook_reason(blocking_outcome);
    error!(
        phase_event = %blocking_outcome.phase_event,
        hook_name = %blocking_outcome.hook_name,
        reason = %reason,
        "Lifecycle hook blocked {boundary} boundary"
    );

    Err(anyhow::anyhow!(reason))
}

async fn wait_for_resume_if_suspended(
    outcomes: &[HookDispatchOutcome],
    loop_id: &str,
    suspend_state_store: &SuspendStateStore,
) -> Result<Option<TerminationReason>> {
    let Some(suspending_outcome) = outcomes
        .iter()
        .find(|outcome| outcome.disposition == HookDisposition::Suspend)
    else {
        return Ok(None);
    };

    let reason = format_suspending_hook_reason(suspending_outcome);
    let suspend_state = SuspendStateRecord::new(
        loop_id,
        suspending_outcome.phase_event,
        &suspending_outcome.hook_name,
        &reason,
        suspending_outcome.suspend_mode,
        chrono::Utc::now(),
    );

    suspend_state_store
        .write_suspend_state(&suspend_state)
        .with_context(|| {
            format!(
                "Failed to persist suspend-state for hook '{}' at '{}'",
                suspending_outcome.hook_name,
                suspending_outcome.phase_event.as_str()
            )
        })?;

    warn!(
        phase_event = %suspending_outcome.phase_event,
        hook_name = %suspending_outcome.hook_name,
        suspend_mode = ?suspending_outcome.suspend_mode,
        reason = %reason,
        "Lifecycle hook requested suspend; entering wait_for_resume gate"
    );

    loop {
        if consume_stop_requested_signal(suspend_state_store.workspace_root())? {
            clear_suspend_wait_artifacts(suspend_state_store)?;
            info!(
                phase_event = %suspending_outcome.phase_event,
                hook_name = %suspending_outcome.hook_name,
                "Stop requested while suspended; terminating loop"
            );
            return Ok(Some(TerminationReason::Stopped));
        }

        if is_restart_requested(suspend_state_store.workspace_root()) {
            clear_suspend_wait_artifacts(suspend_state_store)?;
            info!(
                phase_event = %suspending_outcome.phase_event,
                hook_name = %suspending_outcome.hook_name,
                "Restart requested while suspended; terminating loop for restart"
            );
            return Ok(Some(TerminationReason::RestartRequested));
        }

        if suspend_state_store
            .consume_resume_requested()
            .context("Failed to consume resume signal while suspended")?
        {
            suspend_state_store
                .clear_suspend_state()
                .context("Failed to clear suspend-state after resume signal")?;

            info!(
                phase_event = %suspending_outcome.phase_event,
                hook_name = %suspending_outcome.hook_name,
                "Resume signal consumed; leaving suspended wait_for_resume state"
            );
            return Ok(None);
        }

        tokio::time::sleep(Duration::from_millis(SUSPEND_WAIT_SIGNAL_POLL_INTERVAL_MS)).await;
    }
}

fn clear_suspend_wait_artifacts(suspend_state_store: &SuspendStateStore) -> Result<()> {
    suspend_state_store
        .clear_suspend_state()
        .context("Failed to clear suspend-state artifact")?;
    suspend_state_store
        .consume_resume_requested()
        .context("Failed to clear stale resume signal")?;
    Ok(())
}

fn is_stop_requested(workspace_root: &Path) -> bool {
    workspace_root.join(".ralph/stop-requested").exists()
}

fn consume_stop_requested_signal(workspace_root: &Path) -> Result<bool> {
    let stop_path = workspace_root.join(".ralph/stop-requested");
    match fs::remove_file(&stop_path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(anyhow::Error::new(error)).with_context(|| {
            format!(
                "Failed to consume stop signal while suspended: {}",
                stop_path.display()
            )
        }),
    }
}

fn is_restart_requested(workspace_root: &Path) -> bool {
    workspace_root.join(".ralph/restart-requested").exists()
}

fn format_suspending_hook_reason(outcome: &HookDispatchOutcome) -> String {
    format!(
        "Lifecycle hook '{}' suspended orchestration at '{}': {}",
        outcome.hook_name,
        outcome.phase_event.as_str(),
        format_hook_failure_detail(outcome.failure.as_ref())
    )
}

fn format_blocking_hook_reason(outcome: &HookDispatchOutcome) -> String {
    format!(
        "Lifecycle hook '{}' blocked orchestration at '{}': {}",
        outcome.hook_name,
        outcome.phase_event.as_str(),
        format_hook_failure_detail(outcome.failure.as_ref())
    )
}

fn format_hook_failure_detail(failure: Option<&HookDispatchFailure>) -> String {
    match failure {
        Some(HookDispatchFailure::HookRunFailed {
            exit_code,
            timed_out,
        }) => {
            if *timed_out {
                "hook timed out".to_string()
            } else if let Some(code) = exit_code {
                format!("hook exited with code {code}")
            } else {
                "hook exited unsuccessfully".to_string()
            }
        }
        Some(HookDispatchFailure::HookExecutionError { message }) => {
            format!("hook execution failed: {message}")
        }
        Some(HookDispatchFailure::InvalidMutationOutput { message }) => {
            format!("invalid mutation output: {message}")
        }
        None => "hook failed without failure details".to_string(),
    }
}

fn classify_hook_disposition(on_error: HookOnError, run_result: &HookRunResult) -> HookDisposition {
    if !run_result.timed_out && run_result.exit_code == Some(0) {
        HookDisposition::Pass
    } else {
        disposition_from_on_error(on_error)
    }
}

fn disposition_from_on_error(on_error: HookOnError) -> HookDisposition {
    match on_error {
        HookOnError::Warn => HookDisposition::Warn,
        HookOnError::Block => HookDisposition::Block,
        HookOnError::Suspend => HookDisposition::Suspend,
    }
}

/// Executes a prompt in PTY mode with raw terminal handling.
/// Converts PTY termination type to loop termination reason.
///
/// In interactive mode, idle timeout signals "iteration complete" rather than
/// "loop stopped", allowing the event loop to process output and continue.
///
/// # Arguments
/// * `termination_type` - The PTY executor's termination type
/// * `interactive` - Whether running in interactive mode
///
/// # Returns
/// * `None` - Continue processing (iteration complete)
/// * `Some(TerminationReason)` - Stop the loop
fn sequential_wall_limit(
    timeout_secs: u64,
    interactive: bool,
    hat_timeout: Option<u32>,
) -> Option<Duration> {
    if interactive {
        hat_timeout.map(|secs| Duration::from_secs(u64::from(secs)))
    } else {
        Some(Duration::from_secs(timeout_secs))
    }
}

fn convert_termination_type(
    termination_type: ralph_adapters::TerminationType,
    interactive: bool,
) -> Option<TerminationReason> {
    match termination_type {
        ralph_adapters::TerminationType::Natural => None,
        ralph_adapters::TerminationType::WallTimeout => None,
        ralph_adapters::TerminationType::Stalled => None,
        ralph_adapters::TerminationType::IdleTimeout => {
            if interactive {
                // In interactive mode, idle timeout signals iteration complete,
                // not loop termination. Let output be processed for events.
                info!("PTY idle timeout in interactive mode, iteration complete");
                None
            } else {
                warn!("PTY idle timeout reached, terminating loop");
                Some(TerminationReason::Stopped)
            }
        }
        ralph_adapters::TerminationType::UserInterrupt
        | ralph_adapters::TerminationType::ForceKill => Some(TerminationReason::Interrupted),
    }
}
#[cfg(test)]
fn detect_solo_output_completion(
    registry: &ralph_core::HatRegistry,
    output: &str,
    completion_promise: &str,
) -> bool {
    registry.is_empty() && EventParser::contains_promise(output, completion_promise)
}

fn normalize_cli_output_for_parsing(
    output_format: BackendOutputFormat,
    raw_output: &str,
) -> String {
    match output_format {
        BackendOutputFormat::StreamJson => extract_claude_stream_text(raw_output),
        BackendOutputFormat::AgyStreamJson => AgyStreamParser::extract_all_text(raw_output),
        BackendOutputFormat::CopilotStreamJson => CopilotStreamParser::extract_all_text(raw_output),
        BackendOutputFormat::OpenCodeStreamJson => {
            OpenCodeStreamParser::extract_all_text(raw_output)
        }
        // Pi-family text now flows from the structured ExecutionResult (the
        // shared processor owns extraction), so no raw re-parse arm is needed.
        _ => raw_output.to_string(),
    }
}

fn extract_claude_stream_text(raw_output: &str) -> String {
    let mut extracted = String::new();

    for line in raw_output.lines() {
        let Some(event) = ClaudeStreamParser::parse_line(line) else {
            continue;
        };

        if let ClaudeStreamEvent::Assistant { message, .. } = event {
            for block in message.content {
                if let ContentBlock::Text { text } = block {
                    extracted.push_str(&text);
                    extracted.push('\n');
                }
            }
        }
    }

    if extracted.is_empty() {
        raw_output.to_string()
    } else {
        extracted
    }
}

/// Resolves the active timestamped events JSONL file path for this run.
///
/// The authoritative source is `.ralph/current-events`, which contains a
/// relative path like `.ralph/events-YYYYMMDD-HHMMSS.jsonl`.
///
/// Falls back to `ctx.events_path()` if the marker is missing/unreadable.
fn resolve_current_events_path(ctx: &LoopContext) -> PathBuf {
    fs::read_to_string(ctx.current_events_marker())
        .ok()
        .map(|relative| {
            let relative = relative.trim().to_string();
            if std::path::Path::new(&relative).is_relative() {
                ctx.workspace().join(relative)
            } else {
                PathBuf::from(relative)
            }
        })
        .unwrap_or_else(|| ctx.events_path())
}

fn prepare_tui_iteration(
    tui_state: &Arc<std::sync::Mutex<ralph_tui::TuiState>>,
    hat_display: String,
    backend: String,
    max_iterations: u32,
) -> Option<Arc<std::sync::Mutex<Vec<ratatui::text::Line<'static>>>>> {
    let Ok(mut state) = tui_state.lock() else {
        return None;
    };
    // Ensure max_iterations is always available for header display, even if
    // state was reset by earlier events.
    state.max_iterations = Some(max_iterations);
    state.start_new_iteration_with_metadata(Some(hat_display), Some(backend));
    state.latest_iteration_lines_handle()
}

/// Execute a prompt via ACP (Agent Client Protocol) for kiro-acp backend.
async fn execute_acp(
    backend: &CliBackend,
    config: &RalphConfig,
    prompt: &str,
    verbosity: Verbosity,
    tui_lines: Option<Arc<std::sync::Mutex<Vec<ratatui::text::Line<'static>>>>>,
    rpc_stdout: Option<Arc<std::sync::Mutex<std::io::Stdout>>>,
    iteration: u32,
    hat: &str,
    backend_name: &str,
) -> Result<ExecutionOutcome> {
    let mut executor = AcpExecutor::new(backend.clone(), config.core.workspace_root.clone());
    let context_window = context_window_for_backend(config, backend_name);
    executor.set_context_window(context_window);
    executor.set_stall_detection(Some(config.event_loop.stall_detection.clone()));

    let pty_result = if let Some(lines) = tui_lines {
        let mut handler = TuiStreamHandler::with_lines(verbosity == Verbosity::Verbose, lines);
        executor.execute(prompt, &mut handler).await?
    } else if let Some(stdout_writer) = rpc_stdout {
        let mut handler = JsonRpcStreamHandler::new(
            stdout_writer,
            iteration,
            Some(hat.to_string()),
            Some(backend_name.to_string()),
        );
        executor.execute(prompt, &mut handler).await?
    } else {
        match verbosity {
            Verbosity::Quiet => {
                let mut handler = QuietStreamHandler;
                executor.execute(prompt, &mut handler).await?
            }
            Verbosity::Normal => {
                let mut handler = ConsoleStreamHandler::new(false);
                executor.execute(prompt, &mut handler).await?
            }
            Verbosity::Verbose => {
                let mut handler = ConsoleStreamHandler::new(true);
                executor.execute(prompt, &mut handler).await?
            }
        }
    };

    let stall_reason = pty_result
        .stall
        .as_ref()
        .map(ralph_adapters::StallTrigger::summary);
    let context_tokens = context_tokens_from_pty_result(&pty_result);
    let output = if stall_reason.is_some() {
        String::new()
    } else if pty_result.extracted_text.is_empty() {
        pty_result.stripped_output
    } else {
        pty_result.extracted_text
    };

    Ok(ExecutionOutcome {
        output,
        success: pty_result.success && stall_reason.is_none(),
        post_event_grace_expired: false,
        timed_out: false,
        stall_reason,
        termination: None,
        total_cost_usd: pty_result.total_cost_usd,
        input_tokens: pty_result.input_tokens,
        output_tokens: pty_result.output_tokens,
        cache_read_tokens: pty_result.cache_read_tokens,
        cache_write_tokens: pty_result.cache_write_tokens,
        context_window: reported_or_configured_context_window(
            pty_result.context_window,
            context_window,
        ),
        context_tokens,
        num_turns: pty_result.num_turns,
    })
}

async fn execute_pty(
    executor: Option<&mut PtyExecutor>,
    backend: &CliBackend,
    config: &RalphConfig,
    prompt: &str,
    interactive: bool,
    wall_limit: Option<Duration>,
    interrupt_rx: tokio::sync::watch::Receiver<bool>,
    verbosity: Verbosity,
    tui_lines: Option<Arc<std::sync::Mutex<Vec<ratatui::text::Line<'static>>>>>,
    rpc_stdout: Option<Arc<std::sync::Mutex<std::io::Stdout>>>,
    iteration: u32,
    hat: &str,
    backend_name: &str,
) -> Result<ExecutionOutcome> {
    use crossterm::terminal::{disable_raw_mode, enable_raw_mode};

    // Use provided executor or create a new one
    // If executor is provided, TUI is connected and owns raw mode management
    let tui_connected = executor.is_some();
    let mut temp_executor;
    let exec = if let Some(e) = executor {
        // Update the executor's backend to use hat-level configuration
        // This is critical for hat-level backend support - without this update,
        // the executor would continue using the global backend it was created with
        e.set_backend(backend.clone());
        e
    } else {
        let idle_timeout_secs = if interactive {
            config.cli.idle_timeout_secs
        } else {
            0
        };
        let pty_config = PtyConfig {
            interactive,
            idle_timeout_secs,
            workspace_root: config.core.workspace_root.clone(),
            ..PtyConfig::from_env()
        };
        temp_executor = PtyExecutor::new(backend.clone(), pty_config);
        &mut temp_executor
    };

    if let Some(limit) = wall_limit {
        exec.set_wall_limit(limit);
    } else {
        exec.clear_wall_limit();
    }

    // Set TUI mode flag when TUI is connected (tui_lines is Some)
    // This replaces the broken output_rx.is_none() detection in PtyExecutor
    if tui_lines.is_some() {
        exec.set_tui_mode(true);
    }

    // Resolved context-window ceiling (tokens) is threaded into SessionResult so
    // downstream renderers can show `Context: NN% (KK/200K)`. Re-resolved each
    // call because the executor instance may be reused across iterations and
    // the user may flip `event_loop.context_window_tokens` between runs.
    let context_window = context_window_for_backend(config, backend_name);
    exec.set_context_window(context_window);
    exec.set_stall_detection(Some(config.event_loop.stall_detection.clone()));

    // Enter raw mode for interactive mode to capture keystrokes
    // Skip if TUI is connected - TUI owns raw mode and will manage it
    if interactive && !tui_connected {
        enable_raw_mode().context("Failed to enable raw mode")?;
    }

    // Use scopeguard to ensure raw mode is restored on any exit path
    // Skip if TUI is connected - TUI owns raw mode
    let _guard = scopeguard::guard((interactive, tui_connected), |(is_interactive, tui)| {
        if is_interactive && !tui {
            let _ = disable_raw_mode();
        }
    });

    // Run PTY executor with shared interrupt channel
    let result = if interactive && tui_lines.is_none() && rpc_stdout.is_none() {
        // Raw interactive mode only when not using TUI or RPC (TUI/RPC handle their own I/O)
        exec.run_interactive(prompt, interrupt_rx).await
    } else if let Some(lines) = tui_lines {
        // TUI mode: use TuiStreamHandler to capture output for TUI display
        let verbose = verbosity == Verbosity::Verbose;
        let mut handler = TuiStreamHandler::with_lines(verbose, lines);
        exec.run_observe_streaming(prompt, interrupt_rx, &mut handler)
            .await
    } else if let Some(stdout_writer) = rpc_stdout {
        // RPC mode: use JsonRpcStreamHandler for JSON-lines output
        let mut handler = JsonRpcStreamHandler::new(
            stdout_writer,
            iteration,
            Some(hat.to_string()),
            Some(backend_name.to_string()),
        );
        exec.run_observe_streaming(prompt, interrupt_rx, &mut handler)
            .await
    } else {
        // Use streaming handler for non-interactive mode (respects verbosity)
        // Use PrettyStreamHandler for StreamJson backends (Claude) on TTY for markdown rendering
        // Use ConsoleStreamHandler for Text format backends (Kiro, Gemini, etc.) for immediate output
        let use_pretty = (backend.output_format == BackendOutputFormat::StreamJson
            || backend.output_format == BackendOutputFormat::AgyStreamJson)
            && stdout().is_terminal();

        match verbosity {
            Verbosity::Quiet => {
                let mut handler = QuietStreamHandler;
                exec.run_observe_streaming(prompt, interrupt_rx, &mut handler)
                    .await
            }
            Verbosity::Normal => {
                if use_pretty {
                    let mut handler = PrettyStreamHandler::new(false);
                    exec.run_observe_streaming(prompt, interrupt_rx, &mut handler)
                        .await
                } else {
                    let mut handler = ConsoleStreamHandler::new(false);
                    exec.run_observe_streaming(prompt, interrupt_rx, &mut handler)
                        .await
                }
            }
            Verbosity::Verbose => {
                if use_pretty {
                    let mut handler = PrettyStreamHandler::new(true);
                    exec.run_observe_streaming(prompt, interrupt_rx, &mut handler)
                        .await
                } else {
                    let mut handler = ConsoleStreamHandler::new(true);
                    exec.run_observe_streaming(prompt, interrupt_rx, &mut handler)
                        .await
                }
            }
        }
    };

    match result {
        Ok(pty_result) => {
            let stall_reason = pty_result
                .stall
                .as_ref()
                .map(ralph_adapters::StallTrigger::summary);
            let wall_timed_out = pty_result.termination
                == ralph_adapters::TerminationType::WallTimeout
                && stall_reason.is_none();
            let context_tokens = context_tokens_from_pty_result(&pty_result);
            let termination = convert_termination_type(pty_result.termination, interactive);

            // Use extracted_text for event parsing when available (NDJSON backends like Claude),
            // otherwise fall back to stripped_output (non-JSON backends or interactive mode).
            // This fixes event parsing for Claude's stream-json output where event tags like
            // <event topic="..."> are inside JSON string values and not directly visible.
            let output_for_parsing = if wall_timed_out || stall_reason.is_some() {
                String::new()
            } else if pty_result.extracted_text.is_empty() {
                pty_result.stripped_output
            } else {
                pty_result.extracted_text
            };
            Ok(ExecutionOutcome {
                output: output_for_parsing,
                success: pty_result.success && !wall_timed_out && stall_reason.is_none(),
                post_event_grace_expired: false,
                timed_out: wall_timed_out,
                stall_reason,
                termination,
                total_cost_usd: pty_result.total_cost_usd,
                input_tokens: pty_result.input_tokens,
                output_tokens: pty_result.output_tokens,
                cache_read_tokens: pty_result.cache_read_tokens,
                cache_write_tokens: pty_result.cache_write_tokens,
                context_window: reported_or_configured_context_window(
                    pty_result.context_window,
                    context_window,
                ),
                context_tokens,
                num_turns: pty_result.num_turns,
            })
        }
        Err(e) => {
            // PTY allocation may have failed - log and continue with error
            warn!("PTY execution failed: {}, continuing with error status", e);
            Err(anyhow::Error::new(e))
        }
    }
}

/// Logs events parsed from output to the event history file.
///
/// When an event has no subscriber (orphan), also logs an `event.orphaned`
/// system event to help Ralph understand the misconfiguration.
fn log_events_from_output(
    logger: &mut EventLogger,
    iteration: u32,
    hat_id: &HatId,
    output: &str,
    registry: &ralph_core::HatRegistry,
) {
    let parser = EventParser::new();
    let events = parser.parse(output);

    for event in events {
        // Determine which hat will be triggered by this event
        let triggered = registry.find_by_trigger(event.topic.as_str());

        // Per spec: Log "Published {topic} -> triggers {hat}" at DEBUG level
        if let Some(triggered_hat) = triggered {
            debug!("Published {} -> triggers {}", event.topic, triggered_hat);
        } else {
            debug!(
                "Published {} -> no hat triggered (orphan event)",
                event.topic
            );

            // Emit event.orphaned system event so Ralph sees the problem
            // Collect valid events (all hat subscriptions except wildcards)
            let valid_events: Vec<String> = registry
                .all()
                .flat_map(|hat| hat.subscriptions.iter())
                .map(|t| t.as_str().to_string())
                .filter(|t| t != "*")
                .collect::<std::collections::HashSet<_>>()
                .into_iter()
                .collect();

            warn!(
                topic = %event.topic,
                source = %hat_id.as_str(),
                valid_events = ?valid_events,
                "Event has no subscriber - logging event.orphaned"
            );

            let orphan_event = Event::new(
                "event.orphaned",
                format!(
                    "Event '{}' has no subscriber hat. Valid events to publish: {:?}",
                    event.topic, valid_events
                ),
            )
            .with_source(hat_id.clone());

            let orphan_record = EventRecord::new(iteration, "loop", &orphan_event, None::<&HatId>);
            if let Err(e) = logger.log(&orphan_record) {
                warn!("Failed to log event.orphaned: {}", e);
            }
        }

        let record = EventRecord::new(iteration, hat_id.to_string(), &event, triggered);

        if let Err(e) = logger.log(&record) {
            warn!("Failed to log event {}: {}", event.topic, e);
        }
    }
}

/// Logs the loop.terminate system event to the event history.
///
/// Per spec: loop.terminate is an observer-only event published on loop exit.
fn log_terminate_event(logger: &mut EventLogger, iteration: u32, event: &Event) {
    // loop.terminate is published by the orchestrator, not a hat
    // No hat can trigger on it (it's observer-only)
    let record = EventRecord::new(iteration, "loop", event, None::<&HatId>);

    if let Err(e) = logger.log(&record) {
        warn!("Failed to log loop.terminate event: {}", e);
    }
}

/// Metrics captured once per iteration and emitted as the synthetic
/// `iteration.summary` events.jsonl row.
#[derive(Clone, Copy)]
struct IterationSummaryMetrics {
    duration_ms: u64,
    total_cost_usd: f64,
    num_turns: u32,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
    context_window: u64,
    context_tokens: u64,
}

/// Emits a synthetic `iteration.summary` event to events.jsonl once per iteration.
///
/// Payload fields are stable per spec §10 so downstream consumers
/// (`ralph events --topic iteration.summary`, dashboards) can rely on them.
fn log_iteration_summary(
    logger: &mut EventLogger,
    iteration: u32,
    backend: &str,
    metrics: IterationSummaryMetrics,
) {
    let context_pct = if metrics.context_window > 0 {
        metrics
            .context_tokens
            .saturating_mul(100)
            .saturating_div(metrics.context_window)
    } else {
        0
    };
    let payload = serde_json::json!({
        "backend": backend,
        "duration_ms": metrics.duration_ms,
        "cost_usd": metrics.total_cost_usd,
        "num_turns": metrics.num_turns,
        "input_tokens": metrics.input_tokens,
        "output_tokens": metrics.output_tokens,
        "cache_read_tokens": metrics.cache_read_tokens,
        "cache_write_tokens": metrics.cache_write_tokens,
        "context_window": metrics.context_window,
        "context_tokens": metrics.context_tokens,
        "context_pct": context_pct,
    });
    let event = Event::new(
        "iteration.summary",
        serde_json::to_string(&payload).unwrap_or_default(),
    );
    let record = EventRecord::new(iteration, "loop", &event, None::<&HatId>);
    if let Err(e) = logger.log(&record) {
        warn!("Failed to log iteration.summary event: {}", e);
    }
}

/// Gets the last commit info (short SHA and subject) for the summary file.
fn get_last_commit_info_with_cmd(git_cmd: &OsStr) -> Option<String> {
    let output = Command::new(git_cmd)
        .args(["log", "-1", "--format=%h: %s"])
        .output()
        .ok()?;

    if output.status.success() {
        let info = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if info.is_empty() { None } else { Some(info) }
    } else {
        None
    }
}

fn get_last_commit_info() -> Option<String> {
    get_last_commit_info_with_cmd(OsStr::new("git"))
}

/// Resolves prompt content with proper precedence.
///
/// Precedence (highest to lowest):
/// 1. CLI -p "text" (inline prompt text)
/// 2. CLI -P path (prompt file path)
/// 3. Config event_loop.prompt (inline prompt text)
/// 4. Config event_loop.prompt_file (prompt file path)
/// 5. Default PROMPT.md
///
/// Note: CLI overrides are already applied to config before this function is called.
fn resolve_prompt_content(event_loop_config: &ralph_core::EventLoopConfig) -> Result<String> {
    debug!(
        inline_prompt = ?event_loop_config.prompt.as_ref().map(|s| format!("{}...", &s[..s.len().min(50)])),
        prompt_file = %event_loop_config.prompt_file,
        "Resolving prompt content"
    );

    // Check for inline prompt first (CLI -p or config prompt)
    if let Some(ref inline_text) = event_loop_config.prompt {
        debug!(len = inline_text.len(), "Using inline prompt text");
        return Ok(inline_text.clone());
    }

    // Check for prompt file (CLI -P or config prompt_file or default)
    let prompt_file = &event_loop_config.prompt_file;
    if !prompt_file.is_empty() {
        let path = std::path::Path::new(prompt_file);
        debug!(path = %prompt_file, exists = path.exists(), "Checking prompt file");
        if path.exists() {
            let content = std::fs::read_to_string(path)
                .with_context(|| format!("Failed to read prompt file: {}", prompt_file))?;
            debug!(path = %prompt_file, len = content.len(), "Read prompt from file");
            return Ok(content);
        } else {
            // File specified but doesn't exist - error with helpful message
            anyhow::bail!(
                "Prompt file '{}' not found. Check the path or use -p \"text\" for inline prompt.",
                prompt_file
            );
        }
    }

    // No valid prompt source found
    anyhow::bail!(
        "No prompt specified. Use -p \"text\" for inline prompt, -P path for file, \
         or create PROMPT.md in the current directory."
    )
}

/// Checks for planning session user responses and publishes them as events.
///
/// When running in planning mode (RALPH_PLANNING_SESSION_ID is set),
/// this function reads the conversation file for new user responses and
/// publishes them as `user.response` events to the event loop.
fn check_planning_session_responses(event_loop: &mut EventLoop) -> Result<()> {
    // Get the planning session ID from environment
    let session_id = match std::env::var("RALPH_PLANNING_SESSION_ID") {
        Ok(id) => id,
        Err(_) => return Ok(()), // Not in planning mode
    };
    check_planning_session_responses_for_session(event_loop, &session_id)
}

fn check_planning_session_responses_for_session(
    event_loop: &mut EventLoop,
    session_id: &str,
) -> Result<()> {
    // Get loop context to find the conversation file path
    let ctx = match event_loop.loop_context() {
        Some(ctx) => ctx,
        None => return Ok(()), // No context, can't find conversation file
    };

    let conversation_path = ctx.planning_conversation_path(session_id);

    // Read conversation entries and look for new responses
    // We track which response IDs we've already processed to avoid duplicates

    // Track processed response IDs (static to persist across iterations)
    static PROCESSED_RESPONSES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

    let conversation_content = match fs::read_to_string(&conversation_path) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()), // File doesn't exist yet
        Err(e) => {
            warn!(
                session_id = %session_id,
                error = %e,
                "Failed to read planning conversation file"
            );
            return Ok(());
        }
    };

    let mut processed = PROCESSED_RESPONSES.lock().unwrap();

    for line in conversation_content.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }

        // Parse the conversation entry
        let entry: ralph_core::planning_session::ConversationEntry =
            match serde_json::from_str(line) {
                Ok(entry) => entry,
                Err(e) => {
                    warn!(
                        session_id = %session_id,
                        line = %line,
                        error = %e,
                        "Failed to parse conversation entry"
                    );
                    continue;
                }
            };

        // Only process user_response entries
        if entry.entry_type != ralph_core::planning_session::ConversationType::UserResponse {
            continue;
        }

        // Check if we've already processed this response
        let response_key = format!("{}:{}", entry.id, entry.ts);
        if processed.contains(&response_key) {
            continue;
        }

        // Publish as user.response event
        let event = Event::new(
            "user.response",
            format!("[id: {}] {}", entry.id, entry.text),
        );
        event_loop.bus().publish(event.clone());

        info!(
            session_id = %session_id,
            response_id = %entry.id,
            "Published user response from planning session"
        );

        // Mark as processed
        processed.push(response_key);
    }

    Ok(())
}

/// Processes pending merges from the merge queue.
///
/// Called when the primary loop completes successfully. Spawns merge-ralph
/// processes for each queued loop in FIFO order.
fn process_pending_merges_with_command(repo_root: &Path, ralph_cmd: &OsStr) {
    let queue = MergeQueue::new(repo_root);

    // Get all pending merges
    let pending = match queue.list_by_state(ralph_core::merge_queue::MergeState::Queued) {
        Ok(entries) => entries,
        Err(e) => {
            warn!("Failed to read merge queue: {}", e);
            return;
        }
    };

    if pending.is_empty() {
        debug!("No pending merges in queue");
        return;
    }

    info!(
        count = pending.len(),
        "Processing pending merges from queue"
    );

    // Get the merge-loop preset content
    let preset = match crate::presets::get_preset("merge-loop") {
        Some(p) => p,
        None => {
            warn!("merge-loop preset not found, pending merges will remain queued");
            return;
        }
    };

    // Write a core-only merge config once (shared by all merge loops).
    let mut core_value: serde_yaml::Value = match serde_yaml::from_str(preset.content) {
        Ok(value) => value,
        Err(e) => {
            warn!(
                error = %e,
                "Failed to parse merge-loop preset, pending merges will remain queued"
            );
            return;
        }
    };

    if let Some(mapping) = core_value.as_mapping_mut() {
        let hats_key = serde_yaml::Value::String("hats".to_string());
        let events_key = serde_yaml::Value::String("events".to_string());
        mapping.remove(&hats_key);
        mapping.remove(&events_key);
    }

    let core_yaml = match serde_yaml::to_string(&core_value) {
        Ok(yaml) => yaml,
        Err(e) => {
            warn!(
                error = %e,
                "Failed to serialize core-only merge config, pending merges will remain queued"
            );
            return;
        }
    };

    let config_path = repo_root.join(".ralph/merge-loop-config.yml");
    if let Err(e) = fs::write(&config_path, core_yaml) {
        warn!(
            error = %e,
            "Failed to write merge config, pending merges will remain queued"
        );
        return;
    }

    // Process each pending merge
    for entry in pending {
        let loop_id = &entry.loop_id;

        info!(loop_id = %loop_id, "Spawning merge-ralph process");

        // Redirect subprocess stdio to a log file to prevent TUI corruption.
        // If log file creation fails, fall back to Stdio::null rather than
        // inheriting the parent's terminal (which would corrupt the TUI).
        let (stdout_stdio, stderr_stdio, log_path) =
            match create_merge_subprocess_log_file(repo_root, loop_id) {
                Ok((file, path)) => match file.try_clone() {
                    Ok(file_clone) => (Stdio::from(file_clone), Stdio::from(file), Some(path)),
                    Err(e) => {
                        warn!(
                            loop_id = %loop_id,
                            error = %e,
                            "Failed to clone log file handle, subprocess output will be discarded"
                        );
                        (Stdio::null(), Stdio::null(), None)
                    }
                },
                Err(e) => {
                    warn!(
                        loop_id = %loop_id,
                        error = %e,
                        "Failed to create subprocess log file, output will be discarded"
                    );
                    (Stdio::null(), Stdio::null(), None)
                }
            };

        match Command::new(ralph_cmd)
            .current_dir(repo_root)
            .args([
                "run",
                "-c",
                ".ralph/merge-loop-config.yml",
                "-H",
                "builtin:merge-loop",
                "--exclusive",
                "--no-tui",
                "-p",
                &format!("Merge loop {} from branch ralph/{}", loop_id, loop_id),
            ])
            .env("RALPH_MERGE_LOOP_ID", loop_id)
            .stdout(stdout_stdio)
            .stderr(stderr_stdio)
            .spawn()
        {
            Ok(child) => {
                if let Some(path) = log_path {
                    info!(
                        loop_id = %loop_id,
                        pid = child.id(),
                        log_file = %path.display(),
                        "merge-ralph spawned successfully"
                    );
                } else {
                    info!(
                        loop_id = %loop_id,
                        pid = child.id(),
                        "merge-ralph spawned successfully"
                    );
                }
            }
            Err(e) => {
                warn!(
                    loop_id = %loop_id,
                    error = %e,
                    "Failed to spawn merge-ralph, loop will remain queued for manual retry"
                );
            }
        }
    }
}

/// Creates a timestamped log file for a merge subprocess under `.ralph/diagnostics/logs/`.
///
/// Uses the loop_id in the filename for easier identification when debugging.
/// Participates in the existing log rotation scheme.
fn create_merge_subprocess_log_file(
    repo_root: &Path,
    loop_id: &str,
) -> std::io::Result<(File, PathBuf)> {
    use chrono::Local;

    let logs_dir = repo_root.join(".ralph").join("diagnostics").join("logs");
    fs::create_dir_all(&logs_dir)?;

    let _ = ralph_core::diagnostics::rotate_logs(&logs_dir, 10);

    let timestamp = Local::now().format("%Y-%m-%dT%H-%M-%S");
    let log_path = logs_dir.join(format!("ralph-merge-{}-{}.log", loop_id, timestamp));
    let file = File::create(&log_path)?;

    Ok((file, log_path))
}

fn process_pending_merges(repo_root: &Path) {
    process_pending_merges_with_command(repo_root, OsStr::new("ralph"));
}

/// Public wrapper for CLI invocation of process_pending_merges.
///
/// Called by `ralph loops process` command to process the merge queue.
pub fn process_pending_merges_cli(repo_root: &Path) {
    process_pending_merges(repo_root);
}

/// Start a loop from an external caller (e.g., the bot daemon).
///
/// Loads config from `ralph.yml`, applies the given prompt, acquires the
/// loop lock, and runs the orchestration loop headlessly. The caller is
/// responsible for Telegram interaction — the spawned loop has `robot.enabled`
/// disabled to prevent a second Telegram poller from conflicting.
///
/// Returns `Ok(TerminationReason)` on completion or `Err` on fatal errors.
pub async fn start_loop(
    prompt: String,
    workspace_root: PathBuf,
    config_path: Option<PathBuf>,
) -> Result<TerminationReason> {
    use crate::{ColorMode, ConfigSource, load_config_with_overrides};

    // Load config from file or defaults
    let config_source = config_path.unwrap_or_else(|| workspace_root.join("ralph.yml"));
    let sources = vec![ConfigSource::File(config_source)];
    let mut config = load_config_with_overrides(&sources)?;

    // Set workspace root to the provided path
    config.core.workspace_root = workspace_root.clone();

    // Apply the prompt
    config.event_loop.prompt = Some(prompt);
    config.event_loop.prompt_file = String::new();

    // Keep robot.enabled as-is from config. When the daemon starts a loop,
    // the loop's own TelegramService handles all Telegram interaction
    // (commands, guidance, responses, check-ins). The daemon stops polling
    // while the loop runs, so there's no conflict.

    // Force autonomous headless mode (no TUI, no interactive)
    config.cli.default_mode = "autonomous".to_string();

    // Normalize and validate
    config.normalize();
    let warnings = config
        .validate()
        .context("Configuration validation failed")?;
    for warning in &warnings {
        tracing::warn!("{}", warning);
    }

    // Auto-detect backend if needed
    if config.cli.backend == "auto" {
        let priority = config.get_agent_priority();
        let detected = ralph_adapters::detect_backend(&priority, |backend| {
            config.adapter_settings(backend).enabled
        });
        match detected {
            Ok(backend) => {
                info!("Auto-detected backend: {}", backend);
                config.cli.backend = backend;
            }
            Err(e) => return Err(anyhow::Error::new(e)),
        }
    }

    // Ensure scratchpad directory exists
    crate::ensure_scratchpad_directory(&config)?;

    // Acquire the loop lock (primary loop)
    let prompt_summary = config.event_loop.prompt.as_deref().unwrap_or("[daemon]");
    let prompt_summary = ralph_core::truncate_with_ellipsis(prompt_summary, 100);

    let _lock_guard = ralph_core::LoopLock::try_acquire(&workspace_root, &prompt_summary)
        .context("Failed to acquire loop lock — another loop may be running")?;

    let loop_context = ralph_core::LoopContext::primary(workspace_root);

    // Run the loop headlessly
    run_loop_impl(
        config,
        LoopOptions {
            color_mode: ColorMode::Never,
            loop_context: Some(loop_context),
            ..LoopOptions::default()
        },
    )
    .await
}

/// Creates a robot service for human-in-the-loop communication.
///
/// Called by `run_loop_impl` when `robot.enabled` is true and this is the primary loop.
/// Returns `None` if the service cannot be created or started.
fn create_robot_service(
    config: &RalphConfig,
    context: &LoopContext,
) -> Option<Box<dyn ralph_proto::RobotService>> {
    let workspace_root = context.workspace().to_path_buf();
    let timeout_secs = config.robot.timeout_seconds.unwrap_or(300);
    let loop_id = context
        .loop_id()
        .map(String::from)
        .unwrap_or_else(|| "main".to_string());

    if config.robot.mode.is_web() {
        let service = WebRobotService::new(workspace_root, timeout_secs, loop_id);
        if let Err(e) = service.start() {
            warn!(error = %e, "Failed to start web robot service");
            return None;
        }
        info!(
            timeout_secs = service.timeout_secs(),
            "Web robot human-in-the-loop service active"
        );
        return Some(Box::new(service));
    }

    let bot_token = config.robot.resolve_bot_token();
    let api_url = config.robot.resolve_api_url();

    match ralph_telegram::TelegramService::new(
        workspace_root,
        bot_token,
        api_url,
        timeout_secs,
        loop_id,
    ) {
        Ok(service) => {
            if let Err(e) = service.start() {
                warn!(error = %e, "Failed to start robot service");
                return None;
            }
            info!(
                bot_token = %service.bot_token_masked(),
                timeout_secs = service.timeout_secs(),
                "Robot human-in-the-loop service active"
            );
            Some(Box::new(service))
        }
        Err(e) => {
            warn!(error = %e, "Failed to create robot service");
            None
        }
    }
}

// ── Wave Execution ──────────────────────────────────────────────────────────

/// Push a styled line to a TUI wave worker's output buffer.
fn push_to_wave_worker_buffer(
    state: &Arc<std::sync::Mutex<ralph_tui::TuiState>>,
    worker_idx: usize,
    lines: &[Line<'static>],
) {
    let Ok(s) = state.lock() else { return };
    let Some(ref wave) = s.wave_active else {
        return;
    };
    let Some(buffer) = wave.worker_buffers.get(worker_idx) else {
        return;
    };
    let handle = buffer.lines_handle();
    let Ok(mut buf_lines) = handle.lock() else {
        return;
    };
    buf_lines.extend_from_slice(lines);
}

/// Push a line to the latest iteration's output in the TUI.
fn push_to_tui_iteration(state: &Arc<std::sync::Mutex<ralph_tui::TuiState>>, line: Line<'static>) {
    let Ok(s) = state.lock() else { return };
    let Some(handle) = s.latest_iteration_lines_handle() else {
        return;
    };
    let Ok(mut lines) = handle.lock() else { return };
    lines.push(line);
}

/// Bundled output channels for wave progress reporting.
struct WaveOutputs<'a> {
    use_colors: bool,
    /// Show wave progress on CLI (no TUI, no RPC).
    show_cli: bool,
    rpc_tx: Option<&'a tokio::sync::mpsc::Sender<RpcEvent>>,
    tui: Option<&'a Arc<std::sync::Mutex<ralph_tui::TuiState>>>,
}

/// Execute a batch of simultaneously triggered, isolation-safe hats
/// concurrently under the Tier 1 global semaphore.
///
/// Returns `true` if interrupted by Ctrl+C / SIGTERM so the caller exits cleanly.
async fn handle_parallel_hat_batch(
    batch: Vec<ralph_core::ParallelHatDispatch>,
    iteration: u32,
    event_loop: &mut ralph_core::EventLoop,
    backend: &CliBackend,
    config: &RalphConfig,
    ctx: &LoopContext,
    global_semaphore: &Arc<tokio::sync::Semaphore>,
    interrupt_rx: &tokio::sync::watch::Receiver<bool>,
    use_colors: bool,
    enable_rpc: bool,
    _rpc_event_tx: Option<&tokio::sync::mpsc::Sender<RpcEvent>>,
    tui_state: Option<&Arc<std::sync::Mutex<ralph_tui::TuiState>>>,
) -> bool {
    use ralph_core::{IsolationMode, SwarmTrailStore, TrailKind};

    let main_events_file = resolve_current_events_path(ctx);
    let wave_dir = main_events_file
        .parent()
        .unwrap_or(Path::new(".ralph"))
        .to_path_buf();
    let _ = fs::create_dir_all(&wave_dir);
    let batch_id = format!("ph-{iteration}");
    let workspace_root = config.core.workspace_root.clone();
    let has_read_only = batch
        .iter()
        .any(|d| d.hat_config.effective_isolation() == IsolationMode::ReadOnly);
    let has_sibling_writer = batch
        .iter()
        .any(|d| d.hat_config.effective_isolation() != IsolationMode::ReadOnly);
    let pre_status = if has_read_only {
        match crate::swarm_runner::snapshot_read_only_state(&workspace_root) {
            Ok(snapshot) => Some(snapshot),
            Err(err) => {
                let violations: Vec<ralph_core::Event> = batch
                    .iter()
                    .filter(|d| d.hat_config.effective_isolation() == IsolationMode::ReadOnly)
                    .map(|d| ralph_core::Event {
                        topic: format!("{}.scope_violation", d.hat_id.as_str()),
                        payload: Some(format!(
                            "read_only guard snapshot failed before parallel batch (fail-closed): {err}"
                        )),
                        ts: chrono::Utc::now().to_rfc3339(),
                        wave_id: None,
                        wave_index: None,
                        wave_total: None,
                    })
                    .collect();
                if let Err(e) = append_events_atomically(&violations, &main_events_file) {
                    warn!(error = %e, "Failed to emit read_only snapshot failure events");
                }
                if let Ok(reread) = event_loop.process_events_from_jsonl_with_waves()
                    && reread.processed.had_events
                {
                    event_loop.reset_stale_topic_counter();
                }
                return false;
            }
        }
    } else {
        None
    };

    let trail_store = SwarmTrailStore::new(&workspace_root);
    let trail_ttl_secs = config.event_loop.swarm.trail_ttl_secs;
    let stall_detection = config.event_loop.stall_detection.clone();

    let names: Vec<&str> = batch.iter().map(|d| d.hat_id.as_str()).collect();
    info!(
        iteration,
        hats = %names.join(", "),
        "Executing heterogeneous parallel hat batch"
    );
    if tui_state.is_none() && !enable_rpc {
        print_iteration_separator(
            iteration,
            &format!("parallel: {}", names.join(" || ")),
            event_loop.state().elapsed(),
            event_loop.state().model_iterations(),
            config.event_loop.max_iterations,
            use_colors,
        );
    }

    let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
    let active_pids: Arc<std::sync::Mutex<std::collections::HashMap<u32, i32>>> =
        Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
    let created_worktrees: Arc<
        std::sync::Mutex<std::collections::HashMap<u32, crate::swarm_runner::WaveWorktreeInfo>>,
    > = Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
    let worktree_git_lock = Arc::new(std::sync::Mutex::new(()));

    let mut join_set = tokio::task::JoinSet::new();
    let mut batch_timeout = Duration::from_mins(1);
    let mut hat_by_index: Vec<(ralph_proto::HatId, ralph_core::HatConfig)> = Vec::new();
    let mut fallback_events: Vec<ralph_core::Event> = Vec::new();

    for (idx, dispatch) in batch.into_iter().enumerate() {
        let index = idx as u32;
        let worker_backend_name = dispatch
            .hat_config
            .backend
            .as_ref()
            .map(ralph_core::HatBackend::settings_name)
            .unwrap_or_else(|| config.cli.backend.clone());
        let hat_timeout_secs =
            config.per_worker_timeout_secs(dispatch.hat_config.timeout, &worker_backend_name);
        let hat_timeout = Duration::from_secs(hat_timeout_secs);
        batch_timeout = batch_timeout.max(hat_timeout + Duration::from_secs(30));

        let (mut worker_backend, _) = match resolve_hat_backend(
            dispatch.hat_id.as_str(),
            Some(&dispatch.hat_config),
            &config.cli,
            backend,
        ) {
            Ok(pair) => pair,
            Err(e) => {
                warn!(hat = %dispatch.hat_id, error = %e, "Failed to resolve backend for parallel hat");
                fallback_events.push(ralph_core::Event {
                    topic: format!("{}.failed", dispatch.hat_id.as_str()),
                    payload: Some(format!("Backend resolution failed: {e}")),
                    ts: chrono::Utc::now().to_rfc3339(),
                    wave_id: None,
                    wave_index: None,
                    wave_total: None,
                });
                continue;
            }
        };

        let worker_events_file =
            wave_dir.join(format!("parallel-{}-{}.jsonl", iteration, dispatch.hat_id));
        worker_backend.env_vars.extend([
            ("RALPH_PARALLEL_HAT".into(), dispatch.hat_id.as_str().into()),
            (
                "RALPH_EVENTS_FILE".into(),
                worker_events_file.display().to_string(),
            ),
        ]);

        hat_by_index.push((dispatch.hat_id.clone(), dispatch.hat_config.clone()));
        let hat_id = dispatch.hat_id;
        let hat_cfg = dispatch.hat_config;
        let prompt = dispatch.prompt;
        let sem = Arc::clone(global_semaphore);
        let mut my_cancel_rx = cancel_rx.clone();
        let pids = Arc::clone(&active_pids);
        let worktrees = Arc::clone(&created_worktrees);
        let wt_lock = Arc::clone(&worktree_git_lock);
        let ws_root = workspace_root.clone();
        let trail = trail_store.clone();
        let bid = batch_id.clone();
        let stall_cfg = stall_detection.clone();
        let (dummy_tx, _) = tokio::sync::mpsc::unbounded_channel();

        join_set.spawn(async move {
            let _permit = tokio::select! {
                _ = my_cancel_rx.changed() => {
                    return (
                        index,
                        hat_id,
                        Err(("cancelled before start".to_string(), Duration::ZERO)),
                        crate::swarm_runner::WaveWorkerMeta { cancelled: true, ..Default::default() },
                    );
                }
                res = sem.acquire_owned() => match res {
                    Ok(permit) => permit,
                    Err(_) => {
                        return (
                            index,
                            hat_id,
                            Err(("global semaphore closed".to_string(), Duration::ZERO)),
                            crate::swarm_runner::WaveWorkerMeta::default(),
                        );
                    }
                }
            };

            if *my_cancel_rx.borrow() {
                return (
                    index,
                    hat_id,
                    Err(("cancelled before spawn".to_string(), Duration::ZERO)),
                    crate::swarm_runner::WaveWorkerMeta {
                        cancelled: true,
                        ..Default::default()
                    },
                );
            }

            let mut worker_cwd = ws_root.clone();
            let mut worktree_info = None;
            if hat_cfg.effective_isolation() == IsolationMode::Worktree
                && crate::swarm_runner::is_git_repo(&ws_root)
            {
                let created = {
                    let _g = wt_lock.lock().unwrap_or_else(|e| e.into_inner());
                    crate::swarm_runner::create_wave_worktree(&ws_root, &bid, index)
                };
                match created {
                    Ok(wt) => {
                        let pre_existing_untracked =
                            crate::swarm_runner::snapshot_untracked_files(&wt.path);
                        let info = crate::swarm_runner::WaveWorktreeInfo {
                            path: wt.path.clone(),
                            branch: wt.branch,
                            pre_existing_untracked,
                        };
                        worker_cwd = wt.path;
                        worktree_info = Some(info.clone());
                        if let Ok(mut guard) = worktrees.lock() {
                            guard.insert(index, info);
                        }
                    }
                    Err(e) => {
                        return (
                            index,
                            hat_id,
                            Err((format!("worktree setup failed: {e}"), Duration::ZERO)),
                            crate::swarm_runner::WaveWorkerMeta::default(),
                        );
                    }
                }
            }

            let _ = trail.record(
                &bid,
                index,
                TrailKind::Lease,
                hat_id.as_str(),
                trail_ttl_secs,
                None,
            );

            let (idx_out, outcome, mut meta) = run_wave_worker_with_options(
                index,
                &worker_backend,
                &prompt,
                &worker_events_file,
                hat_timeout,
                worker_cwd,
                stall_cfg,
                my_cancel_rx,
                pids,
                dummy_tx,
                None,
                None,
            )
            .await;
            meta.worktree = worktree_info;
            let _ = trail.release_worker_leases(&bid, index, trail_ttl_secs);
            (idx_out, hat_id, outcome, meta)
        });
    }

    let deadline = tokio::time::Instant::now() + batch_timeout;
    let mut interrupt_rx_clone = interrupt_rx.clone();
    let mut interrupted = false;
    let mut completed_events: Vec<ralph_core::Event> = fallback_events;
    let mut winning_worktrees: Vec<(
        u32,
        ralph_proto::HatId,
        crate::swarm_runner::WaveWorktreeInfo,
    )> = Vec::new();
    let mut reported: std::collections::HashSet<u32> = std::collections::HashSet::new();

    while !join_set.is_empty() {
        let joined = tokio::select! {
            _ = interrupt_rx_clone.changed() => {
                interrupted = true;
                let _ = cancel_tx.send(true);
                break;
            }
            item = tokio::time::timeout_at(deadline, join_set.join_next()) => match item {
                Ok(Some(res)) => res,
                Ok(None) => break,
                Err(_) => {
                    warn!(timeout_secs = batch_timeout.as_secs(), "Parallel hat batch hit timeout, cancelling remaining hats");
                    let _ = cancel_tx.send(true);
                    break;
                }
            }
        };

        match joined {
            Ok((index, hat_id, Ok((events, _duration, success)), meta)) => {
                reported.insert(index);
                event_loop.record_tokens(&hat_id, meta.tokens);
                if let Some(reason) = meta.stalled {
                    completed_events.push(ralph_core::Event {
                        topic: format!("{}.timeout", hat_id.as_str()),
                        payload: Some(format!("stalled: {reason}")),
                        ts: chrono::Utc::now().to_rfc3339(),
                        wave_id: None,
                        wave_index: None,
                        wave_total: None,
                    });
                } else if success {
                    if let Some(wt) = meta.worktree {
                        winning_worktrees.push((index, hat_id.clone(), wt));
                    }
                    completed_events.extend(events);
                } else {
                    completed_events.extend(events);
                }
            }
            Ok((index, hat_id, Err((err, _duration)), meta)) => {
                reported.insert(index);
                event_loop.record_tokens(&hat_id, meta.tokens);
                let suffix = if meta.stalled.is_some() || err.contains("timed out") {
                    "timeout"
                } else {
                    "failed"
                };
                completed_events.push(ralph_core::Event {
                    topic: format!("{}.{}", hat_id.as_str(), suffix),
                    payload: Some(err),
                    ts: chrono::Utc::now().to_rfc3339(),
                    wave_id: None,
                    wave_index: None,
                    wave_total: None,
                });
            }
            Err(join_err) => {
                warn!(error = %join_err, "Parallel hat task panicked");
            }
        }
    }

    if !join_set.is_empty() {
        let drain_deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        while !join_set.is_empty() {
            match tokio::time::timeout_at(drain_deadline, join_set.join_next()).await {
                Ok(Some(Ok((index, hat_id, outcome, meta)))) => {
                    reported.insert(index);
                    event_loop.record_tokens(&hat_id, meta.tokens);
                    if let Ok((events, _, true)) = outcome
                        && !interrupted
                    {
                        completed_events.extend(events);
                    }
                }
                Ok(Some(Err(_))) => {}
                Ok(None) | Err(_) => break,
            }
        }
        join_set.abort_all();
        #[cfg(unix)]
        if let Ok(pids) = active_pids.lock() {
            for pid in pids.values() {
                crate::swarm_runner::force_kill_pid_group(*pid);
            }
        }
    }

    for (idx, (hat_id, _)) in hat_by_index.iter().enumerate() {
        let index = idx as u32;
        if !reported.contains(&index) {
            let _ = trail_store.release_worker_leases(&batch_id, index, trail_ttl_secs);
            if !interrupted {
                completed_events.push(ralph_core::Event {
                    topic: format!("{}.timeout", hat_id.as_str()),
                    payload: Some("Parallel hat cancelled on batch timeout".to_string()),
                    ts: chrono::Utc::now().to_rfc3339(),
                    wave_id: None,
                    wave_index: None,
                    wave_total: None,
                });
            }
        }
    }

    // Check `read_only` mutation invariants BEFORE merging any sibling `worktree`
    // branches into `workspace_root`. When a `read_only` hat runs concurrently
    // with a sibling writer (e.g. `build_planner || invariant_author`), ignore
    // `.ralph-invariants/` mutations authored by that sibling writer while still
    // catching any writes outside `.ralph-invariants/` (e.g. `src/foo.js`).
    if let Some(before) = pre_status {
        let raw_mutations =
            crate::swarm_runner::detect_read_only_mutations(&before, &workspace_root);
        let mutations = crate::swarm_runner::filter_sibling_invariant_mutations(
            raw_mutations,
            has_sibling_writer,
        );
        if !mutations.is_empty() {
            if has_sibling_writer {
                let ro_passed_topics: std::collections::HashSet<String> = hat_by_index
                    .iter()
                    .filter(|(_, cfg)| cfg.effective_isolation() == IsolationMode::ReadOnly)
                    .flat_map(|(id, cfg)| {
                        std::iter::once(format!("{}.passed", id.as_str())).chain(
                            cfg.publishes
                                .iter()
                                .filter(|t| t.ends_with(".passed"))
                                .cloned(),
                        )
                    })
                    .collect();
                completed_events.retain(|ev| !ro_passed_topics.contains(&ev.topic));
            } else {
                completed_events.retain(|ev| !ev.topic.ends_with(".passed"));
            }
            for (hat_id, hat_cfg) in &hat_by_index {
                if hat_cfg.effective_isolation() == IsolationMode::ReadOnly {
                    completed_events.push(ralph_core::Event {
                        topic: format!("{}.scope_violation", hat_id.as_str()),
                        payload: Some(format!(
                            "read_only parallel batch mutated files: {}",
                            mutations.join(", ")
                        )),
                        ts: chrono::Utc::now().to_rfc3339(),
                        wave_id: None,
                        wave_index: None,
                        wave_total: None,
                    });
                }
            }
        }
    }

    winning_worktrees.sort_by_key(|(idx, _, _)| *idx);
    for (index, hat_id, wt) in winning_worktrees {
        match crate::swarm_runner::commit_and_merge_wave_worktree(
            &workspace_root,
            &wt,
            &batch_id,
            index,
        ) {
            Ok(crate::swarm_runner::WorktreeMergeOutcome::Conflict { details }) => {
                completed_events.push(ralph_core::Event {
                    topic: "merge.conflict".to_string(),
                    payload: Some(format!(
                        "Parallel hat '{}' (index {}) conflicted during merge: {}",
                        hat_id.as_str(),
                        index,
                        details
                    )),
                    ts: chrono::Utc::now().to_rfc3339(),
                    wave_id: None,
                    wave_index: None,
                    wave_total: None,
                });
            }
            Ok(_) => {}
            Err(e) => {
                warn!(hat = %hat_id, error = %e, "Failed to merge parallel hat worktree");
            }
        }
    }

    if let Ok(mut wts) = created_worktrees.lock() {
        for (_, info) in wts.drain() {
            crate::swarm_runner::cleanup_wave_worktree(&workspace_root, &info);
        }
    }

    if !completed_events.is_empty() && !interrupted {
        if let Err(e) = append_events_atomically(&completed_events, &main_events_file) {
            warn!(error = %e, "Failed to merge parallel hat events to events file");
        }
        let batch_hat_ids: Vec<HatId> = hat_by_index.iter().map(|(id, _)| id.clone()).collect();
        if let Ok(reread) = event_loop.process_parallel_hat_results_from_jsonl(&batch_hat_ids)
            && reread.processed.had_events
        {
            event_loop.reset_stale_topic_counter();
        }
    }

    interrupted
}

fn append_events_atomically(events: &[ralph_core::Event], events_file: &Path) -> Result<()> {
    use std::io::Write;
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(events_file)
        .with_context(|| format!("Failed to open events file: {}", events_file.display()))?;
    let mut buf = String::new();
    for event in events {
        buf.push_str(&serde_json::to_string(event)?);
        buf.push('\n');
    }
    file.write_all(buf.as_bytes())?;
    Ok(())
}

/// Handle wave events: detect, execute, merge results, and update UI.
///
/// Orchestrates the full wave lifecycle — detection, parallel execution,
/// result merging back to the events file, and re-reading for aggregator
/// activation. Updates CLI, RPC, and TUI outputs as appropriate.
async fn handle_wave_events(
    wave_events: &[ralph_core::Event],
    event_loop: &mut ralph_core::EventLoop,
    backend: &CliBackend,
    config: &RalphConfig,
    ctx: &LoopContext,
    global_semaphore: &Arc<tokio::sync::Semaphore>,
    effective_global_parallel_cap: u32,
    use_colors: bool,
    enable_rpc: bool,
    rpc_event_tx: Option<&tokio::sync::mpsc::Sender<RpcEvent>>,
    tui_state: Option<&Arc<std::sync::Mutex<ralph_tui::TuiState>>>,
) {
    let Some(detected) = ralph_core::detect_wave_events(wave_events, event_loop.registry()) else {
        return;
    };

    info!(
        wave_id = %detected.wave_id,
        total = detected.total,
        hat = %detected.target_hat,
        concurrency = detected.hat_config.concurrency,
        "Wave detected, executing parallel workers"
    );

    let out = WaveOutputs {
        use_colors,
        show_cli: tui_state.is_none() && !enable_rpc,
        rpc_tx: rpc_event_tx,
        tui: tui_state,
    };

    let worker_backend_name = detected
        .hat_config
        .backend
        .as_ref()
        .map(ralph_core::HatBackend::settings_name)
        .unwrap_or_else(|| config.cli.backend.clone());
    let wave_timeout_secs =
        config.per_worker_timeout_secs(detected.hat_config.timeout, &worker_backend_name);

    let aggregate_config =
        ralph_core::resolve_aggregate_config(&detected.hat_config, event_loop.registry());
    let aggregate_wait = aggregate_config
        .as_ref()
        .map(|cfg| Duration::from_secs(u64::from(cfg.timeout)));

    if out.show_cli {
        print_wave_header(
            &detected.hat_config.name,
            detected.total as usize,
            wave_timeout_secs,
            out.use_colors,
        );
    }
    if let Some(tx) = out.rpc_tx {
        let _ = tx.try_send(RpcEvent::WaveStarted {
            hat_name: detected.hat_config.name.clone(),
            worker_count: detected.total,
            timeout_secs: wave_timeout_secs,
        });
    }
    if let Some(state) = out.tui {
        if let Ok(mut s) = state.lock() {
            info!(
                hat = %detected.hat_config.name,
                workers = detected.total,
                "Setting wave_active on TUI state"
            );
            s.wave_active = Some(ralph_tui::state::WaveInfo::new(
                detected.hat_config.name.clone(),
                detected.total,
            ));
            s.wave_active_iteration_idx = Some(s.iterations.len().saturating_sub(1));
            if let Some(ref wave) = s.wave_active {
                for (i, buffer) in wave.worker_buffers.iter().enumerate() {
                    if let Ok(mut buf_lines) = buffer.lines_handle().lock() {
                        buf_lines.push(Line::from(Span::styled(
                            format!("Worker {}/{}: launching...", i + 1, detected.total),
                            Style::default().fg(Color::DarkGray),
                        )));
                    }
                }
            }
        }
        let header_line = Line::from(vec![
            Span::styled("── WAVE: ", Style::default().fg(Color::Magenta)),
            Span::styled(
                format!(
                    "{} | {} workers | timeout {}s",
                    detected.hat_config.name, detected.total, wave_timeout_secs
                ),
                Style::default().fg(Color::Magenta),
            ),
            Span::styled(
                " ──────────────────────",
                Style::default().fg(Color::Magenta),
            ),
        ]);
        push_to_tui_iteration(state, header_line);
    }

    let global_tokens_counter = Arc::new(std::sync::atomic::AtomicU64::new(
        event_loop.state().cumulative_tokens,
    ));
    let hat_tokens_counter = Arc::new(std::sync::atomic::AtomicU64::new(
        event_loop.state().tokens_for_hat(&detected.target_hat),
    ));
    let prior_global_tokens = event_loop.state().cumulative_tokens;
    let trail_store = ralph_core::SwarmTrailStore::new(&config.core.workspace_root);

    let opts = crate::swarm_runner::WaveExecutionOptions {
        workspace_root: config.core.workspace_root.clone(),
        global_semaphore: Some(Arc::clone(global_semaphore)),
        global_tokens: Some((
            Arc::clone(&global_tokens_counter),
            config.event_loop.swarm.max_tokens,
        )),
        hat_tokens: Some((
            Arc::clone(&hat_tokens_counter),
            detected.hat_config.token_budget,
        )),
        recent_failures: event_loop.state().consecutive_failures,
        global_max_workers: effective_global_parallel_cap,
        trail_ttl_secs: config.event_loop.swarm.trail_ttl_secs,
        stall_detection: config.event_loop.stall_detection.clone(),
        aggregate_config,
        trail_store: Some(trail_store.clone()),
    };

    let main_events_file = resolve_current_events_path(ctx);
    let wave_result = execute_wave_with_options(
        &detected,
        backend,
        &config.cli,
        wave_timeout_secs,
        aggregate_wait,
        &main_events_file,
        out.show_cli,
        out.use_colors,
        out.rpc_tx.cloned(),
        out.tui.map(Arc::clone),
        opts,
    )
    .await;

    let wave_tokens_delta = global_tokens_counter
        .load(std::sync::atomic::Ordering::Relaxed)
        .saturating_sub(prior_global_tokens);
    if wave_tokens_delta > 0 {
        event_loop.record_tokens(&detected.target_hat, wave_tokens_delta);
    }

    match wave_result {
        Ok(completed) => {
            if out.show_cli {
                print_wave_summary(
                    completed.results.len(),
                    completed.failures.len(),
                    completed.duration,
                    out.use_colors,
                );
            }
            if let Some(tx) = out.rpc_tx {
                let _ = tx.try_send(RpcEvent::WaveCompleted {
                    succeeded: completed.results.len(),
                    failed: completed.failures.len(),
                    duration_ms: completed.duration.as_millis() as u64,
                });
            }
            if let Some(state) = out.tui {
                if let Ok(mut s) = state.lock() {
                    let wave_iter_idx = s.wave_active_iteration_idx.take();
                    if let Some(wave) = s.wave_active.take() {
                        let target_idx =
                            wave_iter_idx.unwrap_or(s.iterations.len().saturating_sub(1));
                        if let Some(buf) = s.iterations.get_mut(target_idx) {
                            buf.wave_info = Some(wave);
                        }
                    }
                }
                let secs = completed.duration.as_secs();
                let color = if completed.failures.is_empty() {
                    Color::Green
                } else {
                    Color::Yellow
                };
                let line = Line::from(Span::styled(
                    format!(
                        "── Wave complete: {} succeeded, {} failed ({}s) ──────────────────────",
                        completed.results.len(),
                        completed.failures.len(),
                        secs,
                    ),
                    Style::default().fg(color),
                ));
                push_to_tui_iteration(state, line);
            }

            info!(
                wave_id = %completed.wave_id,
                results = completed.results.len(),
                failures = completed.failures.len(),
                duration_ms = completed.duration.as_millis() as u64,
                "Wave completed"
            );

            if let Err(e) = merge_wave_results_to_events_file_with_total(
                &completed,
                &main_events_file,
                &detected.hat_config.publishes,
                Some(detected.total),
            ) {
                warn!(error = %e, "Failed to merge wave results to events file");
            }

            if let Ok(findings) =
                trail_store.deduplicated_findings(Some(&completed.wave_id), chrono::Utc::now())
                && findings.iter().any(|f| f.seen_by.len() > 1)
                && let Ok(summary) = trail_store
                    .format_deduplicated_context(Some(&completed.wave_id), chrono::Utc::now())
            {
                let summary_ev = ralph_core::Event {
                    topic: "swarm.trail.summary".to_string(),
                    payload: Some(summary),
                    ts: chrono::Utc::now().to_rfc3339(),
                    wave_id: Some(completed.wave_id.clone()),
                    wave_index: None,
                    wave_total: None,
                };
                let _ = append_events_atomically(&[summary_ev], &main_events_file);
            }

            if let Ok(reread) = event_loop.process_wave_results_from_jsonl(&detected.target_hat)
                && reread.processed.had_events
            {
                info!("Published wave result events to bus for aggregator");
                event_loop.reset_stale_topic_counter();
            }
        }
        Err(e) => {
            warn!(error = %e, "Wave execution failed");
        }
    }
}

/// Resolves the backend a model hat launches with, and the backend name used
/// for timeout settings.
///
/// Order: the hat's backend (else the global one), then the hat's
/// `backend_args`, then its model and effort (hat-level, else `cli`). Model
/// and effort come last so an explicit flag in the args wins.
///
/// # Errors
/// Fails closed when the hat's backend is invalid, rather than substituting
/// the global backend.
pub(crate) fn resolve_hat_backend(
    hat_id: &str,
    hat: Option<&ralph_core::HatConfig>,
    cli: &ralph_core::CliConfig,
    global_backend: &CliBackend,
) -> Result<(CliBackend, String)> {
    let (mut backend, backend_name) = match hat.and_then(|h| h.backend.as_ref()) {
        Some(hat_backend) => {
            let resolved = CliBackend::from_hat_backend(hat_backend)
                .with_context(|| format!("Invalid backend for hat '{hat_id}'"))?;
            debug!(
                "Using hat-level backend for '{}': {:?}",
                hat_id, hat_backend
            );
            (resolved, hat_backend.settings_name())
        }
        None => {
            debug!("Using global backend for '{}': {}", hat_id, cli.backend);
            (global_backend.clone(), cli.backend.clone())
        }
    };

    if let Some(args) = hat.and_then(|h| h.backend_args.as_ref()) {
        backend.args.extend(args.iter().cloned());
    }

    if let Some(model) = hat
        .and_then(|h| h.model.as_deref())
        .or(cli.model.as_deref())
        && !backend.apply_model(model)
    {
        debug!(
            "Backend '{}' has no model flag; ignoring model '{}' for '{}'",
            backend_name, model, hat_id
        );
    }

    if let Some(effort) = hat.and_then(|h| h.effort).or(cli.effort)
        && !backend.apply_effort(effort.as_str())
    {
        debug!(
            "Backend '{}' has no effort control; ignoring effort '{}' for '{}'",
            backend_name,
            effort.as_str(),
            hat_id
        );
    }

    Ok((backend, backend_name))
}

/// Test-only backwards-compatible wrapper around [`execute_wave_with_options`].
#[cfg(test)]
async fn execute_wave(
    wave: &ralph_core::DetectedWave,
    global_backend: &CliBackend,
    cli: &ralph_core::CliConfig,
    wave_timeout_secs: u64,
    aggregate_wait: Option<Duration>,
    main_events_file: &Path,
    show_progress: bool,
    use_colors: bool,
    rpc_event_tx: Option<tokio::sync::mpsc::Sender<RpcEvent>>,
    tui_state: Option<Arc<std::sync::Mutex<ralph_tui::TuiState>>>,
) -> Result<ralph_core::CompletedWave> {
    execute_wave_with_options(
        wave,
        global_backend,
        cli,
        wave_timeout_secs,
        aggregate_wait,
        main_events_file,
        show_progress,
        use_colors,
        rpc_event_tx,
        tui_state,
        crate::swarm_runner::WaveExecutionOptions::default(),
    )
    .await
}

/// Execute a detected wave with bounded `JoinSet` concurrency, cancellation,
/// `ProgressWatchdog`, isolation (`read_only` / `worktree`), 3-tier caps,
/// early-exit `AggregateMode`, and stigmergic trail lease management.
async fn execute_wave_with_options(
    wave: &ralph_core::DetectedWave,
    global_backend: &CliBackend,
    cli: &ralph_core::CliConfig,
    wave_timeout_secs: u64,
    aggregate_wait: Option<Duration>,
    main_events_file: &Path,
    show_progress: bool,
    use_colors: bool,
    rpc_event_tx: Option<tokio::sync::mpsc::Sender<RpcEvent>>,
    tui_state: Option<Arc<std::sync::Mutex<ralph_tui::TuiState>>>,
    opts: crate::swarm_runner::WaveExecutionOptions,
) -> Result<ralph_core::CompletedWave> {
    use ralph_core::{
        AggregateMode, IsolationMode, TrailKind, WaveTracker, WaveWorkerContext,
        build_wave_worker_prompt, effective_worker_limit,
    };

    let effective_concurrency = effective_worker_limit(
        &wave.hat_config,
        wave.events.len() as u32,
        opts.recent_failures,
        opts.global_max_workers,
    );
    let wave_semaphore = Arc::new(tokio::sync::Semaphore::new(effective_concurrency));
    let wave_timeout = Duration::from_secs(wave_timeout_secs);

    let max_in_flight = wave
        .hat_config
        .max_in_flight
        .map(|cap| cap as usize)
        .unwrap_or(wave.events.len());
    let dispatch_count = wave.events.len().min(max_in_flight);

    let mut tracker = WaveTracker::new();
    tracker.register_wave(wave.wave_id.clone(), wave.total);

    let wave_dir = main_events_file
        .parent()
        .unwrap_or(Path::new(".ralph"))
        .to_path_buf();
    let _ = fs::create_dir_all(&wave_dir);

    let payload_previews: Vec<String> = wave
        .events
        .iter()
        .map(|e| e.payload.as_deref().unwrap_or("").replace('\n', " "))
        .collect();

    let (progress_tx, mut progress_rx) =
        tokio::sync::mpsc::unbounded_channel::<(u32, bool, Duration)>();

    let effective_isolation = wave.hat_config.effective_isolation();
    let pre_wave_status = if effective_isolation == IsolationMode::ReadOnly {
        match crate::swarm_runner::snapshot_read_only_state(&opts.workspace_root) {
            Ok(snapshot) => Some(snapshot),
            Err(err) => {
                let msg = format!(
                    "read_only guard snapshot failed before wave '{}' (fail-closed): {err}",
                    wave.wave_id
                );
                let mut tracker = WaveTracker::new();
                tracker.register_wave(wave.wave_id.clone(), wave.total);
                for idx in 0..wave.total {
                    tracker.record_failure(&wave.wave_id, idx, msg.clone(), Duration::ZERO);
                }
                let mut completed = tracker
                    .take_wave_results(&wave.wave_id)
                    .ok_or_else(|| anyhow::anyhow!("Wave {} not found in tracker", wave.wave_id))?;
                completed.results.push(ralph_core::WaveResult {
                    index: wave.total,
                    events: vec![ralph_proto::Event::new(
                        format!("{}.scope_violation", wave.target_hat.as_str()),
                        msg,
                    )],
                });
                return Ok(completed);
            }
        }
    } else {
        None
    };

    let aggregate_mode = opts
        .aggregate_config
        .as_ref()
        .map(|cfg| cfg.mode.clone())
        .unwrap_or(AggregateMode::WaitForAll);

    let mut prepared_workers = Vec::with_capacity(dispatch_count);
    for (index, event) in wave.events.iter().take(dispatch_count).enumerate() {
        let index = index as u32;
        let worker_events_file = wave_dir.join(format!("wave-{}-{}.jsonl", wave.wave_id, index));
        let ctx = WaveWorkerContext {
            wave_id: wave.wave_id.clone(),
            wave_index: index,
            wave_total: wave.total,
            result_topics: wave.hat_config.publishes.clone(),
        };
        let prompt = build_wave_worker_prompt(&wave.hat_config, event, &ctx);

        let (mut worker_backend, _) = resolve_hat_backend(
            &wave.hat_config.name,
            Some(&wave.hat_config),
            cli,
            global_backend,
        )
        .context("aborting wave (fail-closed)")?;

        #[cfg(test)]
        {
            for (key, value) in &global_backend.env_vars {
                if !worker_backend
                    .env_vars
                    .iter()
                    .any(|(existing, _)| existing == key)
                {
                    worker_backend.env_vars.push((key.clone(), value.clone()));
                }
            }
        }

        worker_backend.env_vars.extend([
            ("RALPH_WAVE_WORKER".into(), "1".into()),
            ("RALPH_WAVE_ID".into(), wave.wave_id.clone()),
            ("RALPH_WAVE_INDEX".into(), index.to_string()),
            (
                "RALPH_EVENTS_FILE".into(),
                worker_events_file.display().to_string(),
            ),
        ]);

        let scope = event
            .payload
            .as_deref()
            .and_then(|p| p.lines().next())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(wave.target_hat.as_str())
            .chars()
            .take(120)
            .collect::<String>();

        prepared_workers.push((index, worker_backend, prompt, worker_events_file, scope));
    }

    let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
    let active_pids: Arc<std::sync::Mutex<std::collections::HashMap<u32, i32>>> =
        Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
    let created_worktrees: Arc<
        std::sync::Mutex<std::collections::HashMap<u32, crate::swarm_runner::WaveWorktreeInfo>>,
    > = Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
    let worktree_git_lock = Arc::new(std::sync::Mutex::new(()));

    let mut join_set = tokio::task::JoinSet::new();
    for (index, worker_backend, prompt, worker_events_path, scope) in prepared_workers {
        let wave_sem = Arc::clone(&wave_semaphore);
        let global_sem = opts.global_semaphore.clone();
        let mut my_cancel_rx = cancel_rx.clone();
        let pids = Arc::clone(&active_pids);
        let worktrees = Arc::clone(&created_worktrees);
        let wt_lock = Arc::clone(&worktree_git_lock);
        let ws_root = opts.workspace_root.clone();
        let trail = opts.trail_store.clone();
        let ttl = opts.trail_ttl_secs;
        let stall_cfg = opts.stall_detection.clone();
        let global_tokens = opts.global_tokens.clone();
        let hat_tokens = opts.hat_tokens.clone();
        let wave_id = wave.wave_id.clone();
        let hat_id_str = wave.target_hat.as_str().to_string();
        let tx = progress_tx.clone();
        let worker_rpc_tx = rpc_event_tx.clone();
        let worker_tui_state = tui_state.clone();

        join_set.spawn(async move {
            let _wave_permit = tokio::select! {
                _ = my_cancel_rx.changed() => {
                    return (
                        index,
                        Err(("Cancelled before acquiring wave permit".to_string(), Duration::ZERO)),
                        crate::swarm_runner::WaveWorkerMeta { cancelled: true, ..Default::default() },
                    );
                }
                res = wave_sem.acquire_owned() => match res {
                    Ok(permit) => permit,
                    Err(_) => {
                        return (
                            index,
                            Err(("Wave semaphore closed".to_string(), Duration::ZERO)),
                            crate::swarm_runner::WaveWorkerMeta::default(),
                        );
                    }
                }
            };

            let _global_permit = if let Some(gsem) = global_sem {
                Some(tokio::select! {
                    _ = my_cancel_rx.changed() => {
                        return (
                            index,
                            Err(("Cancelled before acquiring global permit".to_string(), Duration::ZERO)),
                            crate::swarm_runner::WaveWorkerMeta { cancelled: true, ..Default::default() },
                        );
                    }
                    res = gsem.acquire_owned() => match res {
                        Ok(permit) => permit,
                        Err(_) => {
                            return (
                                index,
                                Err(("Global swarm semaphore closed".to_string(), Duration::ZERO)),
                                crate::swarm_runner::WaveWorkerMeta::default(),
                            );
                        }
                    }
                })
            } else {
                None
            };

            if *my_cancel_rx.borrow() {
                return (
                    index,
                    Err(("Cancelled before spawn".to_string(), Duration::ZERO)),
                    crate::swarm_runner::WaveWorkerMeta {
                        cancelled: true,
                        ..Default::default()
                    },
                );
            }

            if let Some((ref counter, Some(limit))) = global_tokens {
                let used = counter.load(std::sync::atomic::Ordering::Relaxed);
                if used >= limit {
                    return (
                        index,
                        Err((
                            format!("Global max_tokens budget exhausted ({used} >= {limit})"),
                            Duration::ZERO,
                        )),
                        crate::swarm_runner::WaveWorkerMeta::default(),
                    );
                }
            }
            if let Some((ref counter, Some(limit))) = hat_tokens {
                let used = counter.load(std::sync::atomic::Ordering::Relaxed);
                if used >= limit {
                    return (
                        index,
                        Err((
                            format!("Hat '{hat_id_str}' token_budget exhausted ({used} >= {limit})"),
                            Duration::ZERO,
                        )),
                        crate::swarm_runner::WaveWorkerMeta::default(),
                    );
                }
            }

            let mut worker_cwd = ws_root.clone();
            let mut worktree_info = None;
            if effective_isolation == IsolationMode::Worktree
                && crate::swarm_runner::is_git_repo(&ws_root)
            {
                let created = {
                    let _guard = wt_lock.lock().unwrap_or_else(|e| e.into_inner());
                    crate::swarm_runner::create_wave_worktree(&ws_root, &wave_id, index)
                };
                match created {
                    Ok(wt) => {
                        let pre_existing_untracked =
                            crate::swarm_runner::snapshot_untracked_files(&wt.path);
                        let info = crate::swarm_runner::WaveWorktreeInfo {
                            path: wt.path.clone(),
                            branch: wt.branch,
                            pre_existing_untracked,
                        };
                        worker_cwd = wt.path;
                        worktree_info = Some(info.clone());
                        if let Ok(mut guard) = worktrees.lock() {
                            guard.insert(index, info);
                        }
                    }
                    Err(e) => {
                        return (
                            index,
                            Err((format!("Worktree isolation failed: {e}"), Duration::ZERO)),
                            crate::swarm_runner::WaveWorkerMeta::default(),
                        );
                    }
                }
            }

            if let Some(ref store) = trail {
                let _ = store.record(&wave_id, index, TrailKind::Lease, &scope, ttl, None);
            }

            let (idx_out, outcome, mut meta) = run_wave_worker_with_options(
                index,
                &worker_backend,
                &prompt,
                &worker_events_path,
                wave_timeout,
                worker_cwd,
                stall_cfg,
                my_cancel_rx,
                pids,
                tx,
                worker_rpc_tx,
                worker_tui_state,
            )
            .await;

            if meta.tokens > 0 {
                if let Some((ref counter, _)) = global_tokens {
                    counter.fetch_add(meta.tokens, std::sync::atomic::Ordering::Relaxed);
                }
                if let Some((ref counter, _)) = hat_tokens {
                    counter.fetch_add(meta.tokens, std::sync::atomic::Ordering::Relaxed);
                }
            }

            if let Some(ref store) = trail {
                let _ = store.release_worker_leases(&wave_id, index, ttl);
                if let Ok((ref events, _, _)) = outcome {
                    for ev in events {
                        let kind = if crate::swarm_runner::is_veto_event(ev) {
                            TrailKind::Veto
                        } else {
                            TrailKind::Finding
                        };
                        let _ = store.record(
                            &wave_id,
                            index,
                            kind,
                            ev.topic.as_str(),
                            ttl,
                            ev.payload.as_deref(),
                        );
                    }
                }
            }

            meta.worktree = worktree_info;
            (idx_out, outcome, meta)
        });
    }

    drop(progress_tx);

    let total = wave.total;
    let previews = payload_previews;
    let progress_handle = tokio::spawn(async move {
        while let Some((index, success, duration)) = progress_rx.recv().await {
            let preview = previews
                .get(index as usize)
                .map(|s| s.as_str())
                .unwrap_or("");
            if show_progress {
                print_wave_worker_done(index, total, duration, success, preview, use_colors);
            }
            if let Some(ref tx) = rpc_event_tx {
                let _ = tx.try_send(RpcEvent::WaveWorkerDone {
                    index,
                    total,
                    duration_ms: duration.as_millis() as u64,
                    success,
                    payload_preview: preview.to_string(),
                });
            }
            if let Some(ref state) = tui_state {
                if let Ok(mut s) = state.lock()
                    && let Some(ref mut wave) = s.wave_active
                {
                    wave.completed += 1;
                }
                let secs = duration.as_secs();
                let (icon, color) = if success {
                    ("\u{2713}", Color::Green)
                } else {
                    ("\u{2717}", Color::Red)
                };
                let status_word = if success { "done" } else { "failed" };
                let truncated_preview = if preview.len() > 60 {
                    &preview[..ralph_core::floor_char_boundary(preview, 60)]
                } else {
                    preview
                };
                let line = Line::from(vec![
                    Span::styled(format!("  {} ", icon), Style::default().fg(color)),
                    Span::raw(format!(
                        "Worker {}/{} {} ({}s) — {}",
                        index + 1,
                        total,
                        status_word,
                        secs,
                        truncated_preview
                    )),
                ]);
                push_to_tui_iteration(state, line);
            }
        }
    });

    let batches = u64::from(dispatch_count as u32)
        .div_ceil(effective_concurrency as u64)
        .max(1);
    let mut aggregate_timeout = aggregate_wait.unwrap_or_else(|| {
        Duration::from_secs(wave_timeout.as_secs().saturating_mul(batches))
            + Duration::from_secs(30)
    });
    if let Some(wall_budget) = wave.hat_config.wall_budget_secs {
        aggregate_timeout = aggregate_timeout.min(Duration::from_secs(u64::from(wall_budget)));
    }
    let deadline = tokio::time::Instant::now() + aggregate_timeout;

    let mut reported_indices = std::collections::HashSet::new();
    let mut succeeded_count: u32 = 0;
    let mut failed_count: u32 = 0;
    let mut completed_worktrees: Vec<(u32, crate::swarm_runner::WaveWorktreeInfo)> = Vec::new();
    let mut scope_violation_events: Vec<ralph_proto::Event> = Vec::new();
    let mut first_verified_winner: Option<u32> = None;
    let mut timed_out_aggregate = false;
    let mut cancelled_early = false;

    while !join_set.is_empty() {
        let joined = match tokio::time::timeout_at(deadline, join_set.join_next()).await {
            Ok(Some(res)) => res,
            Ok(None) => break,
            Err(_) => {
                timed_out_aggregate = true;
                warn!(
                    timeout_secs = aggregate_timeout.as_secs(),
                    completed = reported_indices.len(),
                    "Wave aggregate timeout reached — preserving completed results and cancelling remaining workers"
                );
                let _ = cancel_tx.send(true);
                break;
            }
        };

        match joined {
            Ok((index, Ok((events, duration, success)), meta)) => {
                reported_indices.insert(index);

                if let Some(ref before) = pre_wave_status {
                    let mutations = crate::swarm_runner::detect_read_only_mutations(
                        before,
                        &opts.workspace_root,
                    );
                    if !mutations.is_empty() {
                        let scope_topic = format!("{}.scope_violation", wave.target_hat.as_str());
                        let msg = format!(
                            "read_only wave worker {} mutated files: {}",
                            index,
                            mutations.join(", ")
                        );
                        let ev = ralph_core::Event {
                            topic: scope_topic,
                            payload: Some(msg.clone()),
                            ts: chrono::Utc::now().to_rfc3339(),
                            wave_id: Some(wave.wave_id.clone()),
                            wave_index: Some(index),
                            wave_total: Some(wave.total),
                        };
                        scope_violation_events.push(ralph_proto::Event::from(ev));
                        tracker.record_failure(&wave.wave_id, index, msg, duration);
                        failed_count += 1;
                        if matches!(aggregate_mode, AggregateMode::VetoOnFail { .. }) {
                            cancelled_early = true;
                            if matches!(
                                aggregate_mode,
                                AggregateMode::VetoOnFail {
                                    cancel_remaining: true
                                }
                            ) {
                                let _ = cancel_tx.send(true);
                            }
                            break;
                        }
                        continue;
                    }
                }

                let has_veto = events.iter().any(crate::swarm_runner::is_veto_event);
                let proto_events: Vec<ralph_proto::Event> =
                    events.into_iter().map(ralph_proto::Event::from).collect();

                match aggregate_mode.clone() {
                    AggregateMode::FirstVerified {
                        gate,
                        cancel_remaining,
                    } => {
                        if success {
                            let check_cwd = meta
                                .worktree
                                .as_ref()
                                .map(|wt| wt.path.as_path())
                                .unwrap_or(opts.workspace_root.as_path());
                            match crate::swarm_runner::run_first_verified_gate(
                                &gate,
                                check_cwd,
                                wave_timeout,
                            )
                            .await
                            {
                                Ok(true) => {
                                    if let Some(ref store) = opts.trail_store {
                                        let _ = store.record(
                                            &wave.wave_id,
                                            index,
                                            TrailKind::Verified,
                                            &gate.join(" "),
                                            opts.trail_ttl_secs,
                                            Some("first_verified gate passed"),
                                        );
                                    }
                                    tracker.record_result(&wave.wave_id, index, proto_events);
                                    if let Some(wt) = meta.worktree {
                                        completed_worktrees.push((index, wt));
                                    }
                                    first_verified_winner = Some(index);
                                    cancelled_early = true;
                                    if cancel_remaining {
                                        let _ = cancel_tx.send(true);
                                    }
                                    break;
                                }
                                Ok(false) => {
                                    tracker.record_failure(
                                        &wave.wave_id,
                                        index,
                                        "first_verified gate exited non-zero".to_string(),
                                        duration,
                                    );
                                    failed_count += 1;
                                }
                                Err(err) => {
                                    tracker.record_failure(
                                        &wave.wave_id,
                                        index,
                                        format!("first_verified gate error: {err}"),
                                        duration,
                                    );
                                    failed_count += 1;
                                }
                            }
                        } else {
                            tracker.record_result(&wave.wave_id, index, proto_events);
                            failed_count += 1;
                        }
                    }
                    AggregateMode::Quorum {
                        min,
                        cancel_remaining,
                    } => {
                        tracker.record_result(&wave.wave_id, index, proto_events);
                        if success {
                            succeeded_count += 1;
                            if let Some(wt) = meta.worktree {
                                completed_worktrees.push((index, wt));
                            }
                        } else {
                            failed_count += 1;
                        }
                        let remaining = (dispatch_count as u32)
                            .saturating_sub(succeeded_count.saturating_add(failed_count));
                        if succeeded_count >= min || succeeded_count.saturating_add(remaining) < min
                        {
                            cancelled_early = true;
                            if cancel_remaining {
                                let _ = cancel_tx.send(true);
                            }
                            break;
                        }
                    }
                    AggregateMode::VetoOnFail { cancel_remaining } => {
                        tracker.record_result(&wave.wave_id, index, proto_events);
                        if !success || has_veto {
                            cancelled_early = true;
                            if cancel_remaining {
                                let _ = cancel_tx.send(true);
                            }
                            break;
                        }
                        succeeded_count += 1;
                        if let Some(wt) = meta.worktree {
                            completed_worktrees.push((index, wt));
                        }
                    }
                    AggregateMode::WaitForAll => {
                        tracker.record_result(&wave.wave_id, index, proto_events);
                        if success {
                            succeeded_count += 1;
                            if let Some(wt) = meta.worktree {
                                completed_worktrees.push((index, wt));
                            }
                        } else {
                            failed_count += 1;
                        }
                    }
                }
            }
            Ok((index, Err((error, duration)), _meta)) => {
                reported_indices.insert(index);
                tracker.record_failure(&wave.wave_id, index, error, duration);
                failed_count += 1;

                match aggregate_mode {
                    AggregateMode::VetoOnFail { cancel_remaining } => {
                        cancelled_early = true;
                        if cancel_remaining {
                            let _ = cancel_tx.send(true);
                        }
                        break;
                    }
                    AggregateMode::Quorum {
                        min,
                        cancel_remaining,
                    } => {
                        let remaining = (dispatch_count as u32)
                            .saturating_sub(succeeded_count.saturating_add(failed_count));
                        if succeeded_count.saturating_add(remaining) < min {
                            cancelled_early = true;
                            if cancel_remaining {
                                let _ = cancel_tx.send(true);
                            }
                            break;
                        }
                    }
                    AggregateMode::WaitForAll | AggregateMode::FirstVerified { .. } => {}
                }
            }
            Err(join_err) => {
                warn!(error = %join_err, "Wave worker task panicked");
            }
        }
    }

    if !join_set.is_empty() {
        let _ = cancel_tx.send(true);
        let drain_deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        while !join_set.is_empty() {
            match tokio::time::timeout_at(drain_deadline, join_set.join_next()).await {
                Ok(Some(Ok(_) | Err(_))) => {}
                Ok(None) | Err(_) => break,
            }
        }
        if !join_set.is_empty() {
            join_set.abort_all();
            #[cfg(unix)]
            if let Ok(pids) = active_pids.lock() {
                for pid in pids.values() {
                    crate::swarm_runner::force_kill_pid_group(*pid);
                }
            }
        }
    }

    let _ = progress_handle.await;

    for i in 0..wave.total {
        if !reported_indices.contains(&i) {
            if let Some(ref store) = opts.trail_store {
                let _ = store.release_worker_leases(&wave.wave_id, i, opts.trail_ttl_secs);
            }
            let reason = if (i as usize) >= dispatch_count {
                format!("Skipped by max_in_flight ({max_in_flight})")
            } else if let Some(winner) = first_verified_winner {
                format!("Cancelled after first_verified winner worker {winner}")
            } else if cancelled_early {
                "Cancelled early by aggregate stop-signal".to_string()
            } else if timed_out_aggregate {
                "Cancelled by aggregate timeout".to_string()
            } else {
                "Worker panicked or was cancelled".to_string()
            };
            if !cancelled_early || (i as usize) >= dispatch_count {
                warn!(worker = i, wave_id = %wave.wave_id, reason = %reason, "Worker did not report — recording synthetic failure");
                tracker.record_failure(&wave.wave_id, i, reason, aggregate_timeout);
            }
        }
    }

    completed_worktrees.sort_by_key(|(idx, _)| *idx);
    let mut merge_conflict_events: Vec<ralph_proto::Event> = Vec::new();
    for (index, wt) in &completed_worktrees {
        if let Some(winner) = first_verified_winner
            && *index != winner
        {
            continue;
        }
        match crate::swarm_runner::commit_and_merge_wave_worktree(
            &opts.workspace_root,
            wt,
            &wave.wave_id,
            *index,
        ) {
            Ok(crate::swarm_runner::WorktreeMergeOutcome::Conflict { details }) => {
                warn!(
                    wave_id = %wave.wave_id,
                    worker = *index,
                    "Wave worktree merge conflict detected"
                );
                merge_conflict_events.push(ralph_proto::Event::new(
                    "merge.conflict",
                    format!(
                        "Wave '{}' worker {} merge conflict (aborted cleanly, no overwrite): {}",
                        wave.wave_id, index, details
                    ),
                ));
            }
            Ok(_) => {}
            Err(e) => {
                merge_conflict_events.push(ralph_proto::Event::new(
                    "merge.conflict",
                    format!(
                        "Wave '{}' worker {} merge error: {}",
                        wave.wave_id, index, e
                    ),
                ));
            }
        }
    }

    if let Ok(mut wts) = created_worktrees.lock() {
        for (_, info) in wts.drain() {
            crate::swarm_runner::cleanup_wave_worktree(&opts.workspace_root, &info);
        }
    }

    let mut completed = tracker
        .take_wave_results(&wave.wave_id)
        .ok_or_else(|| anyhow::anyhow!("Wave {} not found in tracker", wave.wave_id))?;
    let mut extra_events = scope_violation_events;
    extra_events.extend(merge_conflict_events);
    if !extra_events.is_empty() {
        completed.results.push(ralph_core::WaveResult {
            index: wave.total,
            events: extra_events,
        });
    }
    Ok(completed)
}

type WaveWorkerOutcome =
    std::result::Result<(Vec<ralph_core::Event>, Duration, bool), (String, Duration)>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WaveWorkerExecutionMode {
    Pty,
    Acp,
}

fn wave_worker_execution_mode(output_format: BackendOutputFormat) -> WaveWorkerExecutionMode {
    match output_format {
        BackendOutputFormat::Acp => WaveWorkerExecutionMode::Acp,
        _ => WaveWorkerExecutionMode::Pty,
    }
}

struct WaveWorkerStreamHandler {
    worker_index: u32,
    rpc_tx: Option<tokio::sync::mpsc::Sender<RpcEvent>>,
    tui_state: Option<Arc<std::sync::Mutex<ralph_tui::TuiState>>>,
}

impl WaveWorkerStreamHandler {
    fn new(
        worker_index: u32,
        rpc_tx: Option<tokio::sync::mpsc::Sender<RpcEvent>>,
        tui_state: Option<Arc<std::sync::Mutex<ralph_tui::TuiState>>>,
    ) -> Self {
        Self {
            worker_index,
            rpc_tx,
            tui_state,
        }
    }

    fn emit_delta(&self, delta: impl Into<String>) {
        let delta = delta.into();
        if delta.is_empty() {
            return;
        }

        if let Some(ref rpc_tx) = self.rpc_tx {
            let _ = rpc_tx.try_send(RpcEvent::WaveWorkerTextDelta {
                worker_index: self.worker_index,
                delta: delta.clone(),
            });
        }

        if let Some(ref state) = self.tui_state {
            let tui_lines = ralph_tui::text_to_lines(&delta);
            push_to_wave_worker_buffer(state, self.worker_index as usize, &tui_lines);
        }
    }
}

impl StreamHandler for WaveWorkerStreamHandler {
    fn on_text(&mut self, text: &str) {
        self.emit_delta(text);
    }

    fn on_tool_call(&mut self, name: &str, _id: &str, input: &serde_json::Value) {
        self.emit_delta(format!("⚙ {name}({input})\n"));
    }

    fn on_tool_result(&mut self, _id: &str, output: &str) {
        if output.is_empty() {
            return;
        }
        self.emit_delta(format!("→ {}\n", truncate_wave_worker_preview(output)));
    }

    fn on_error(&mut self, error: &str) {
        if error.is_empty() {
            return;
        }
        self.emit_delta(format!("✗ {}\n", truncate_wave_worker_preview(error)));
    }

    fn on_complete(&mut self, _result: &ralph_adapters::SessionResult) {}
}

async fn run_wave_worker_with_options(
    index: u32,
    worker_backend: &CliBackend,
    prompt: &str,
    worker_events_path: &Path,
    wave_timeout: Duration,
    cwd: PathBuf,
    stall_detection: ralph_core::StallDetectionConfig,
    cancel_rx: tokio::sync::watch::Receiver<bool>,
    active_pids: Arc<std::sync::Mutex<std::collections::HashMap<u32, i32>>>,
    tx: tokio::sync::mpsc::UnboundedSender<(u32, bool, Duration)>,
    worker_rpc_tx: Option<tokio::sync::mpsc::Sender<RpcEvent>>,
    worker_tui_state: Option<Arc<std::sync::Mutex<ralph_tui::TuiState>>>,
) -> (u32, WaveWorkerOutcome, crate::swarm_runner::WaveWorkerMeta) {
    match wave_worker_execution_mode(worker_backend.output_format) {
        WaveWorkerExecutionMode::Pty => {
            run_wave_worker_pty(
                index,
                worker_backend,
                prompt,
                worker_events_path,
                wave_timeout,
                cwd,
                stall_detection,
                cancel_rx,
                active_pids,
                tx,
                worker_rpc_tx,
                worker_tui_state,
            )
            .await
        }
        WaveWorkerExecutionMode::Acp => {
            run_wave_worker_acp(
                index,
                worker_backend,
                prompt,
                worker_events_path,
                wave_timeout,
                cwd,
                stall_detection,
                cancel_rx,
                tx,
                worker_rpc_tx,
                worker_tui_state,
            )
            .await
        }
    }
}

enum AcpWaveExecutionResult {
    Completed(std::result::Result<(bool, u64), String>),
    TimedOut,
    Cancelled,
}

#[cfg(test)]
#[derive(Clone, Debug)]
enum MockAcpExecution {
    Success {
        success: bool,
        events: Vec<ralph_core::Event>,
    },
    Error {
        error: String,
        events: Vec<ralph_core::Event>,
    },
    Timeout {
        events: Vec<ralph_core::Event>,
    },
}

#[cfg(test)]
impl MockAcpExecution {
    fn success(success: bool, events: Vec<ralph_core::Event>) -> Self {
        Self::Success { success, events }
    }

    fn error(error: impl Into<String>, events: Vec<ralph_core::Event>) -> Self {
        Self::Error {
            error: error.into(),
            events,
        }
    }

    fn timeout(events: Vec<ralph_core::Event>) -> Self {
        Self::Timeout { events }
    }

    fn write_capture(&self, worker_backend: &CliBackend, prompt: &str, worker_events_path: &Path) {
        let capture_path = PathBuf::from(format!("{}.capture", worker_events_path.display()));
        let env = worker_backend
            .env_vars
            .iter()
            .cloned()
            .collect::<std::collections::BTreeMap<_, _>>();
        let capture = serde_json::json!({
            "command": worker_backend.command.as_str(),
            "args": &worker_backend.args,
            "env": env,
            "prompt": prompt,
        });
        std::fs::write(
            &capture_path,
            serde_json::to_string(&capture).expect("serialize mock ACP invocation"),
        )
        .expect("write mock ACP invocation");
    }

    fn write_events(&self, worker_events_path: &Path) {
        let events = match self {
            Self::Success { events, .. }
            | Self::Error { events, .. }
            | Self::Timeout { events } => events,
        };

        if events.is_empty() {
            let _ = fs::remove_file(worker_events_path);
            return;
        }

        let content = events
            .iter()
            .map(|event| serde_json::to_string(event).expect("serialize mock ACP event"))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(worker_events_path, format!("{content}\n")).expect("write mock ACP events");
    }
}

#[cfg(test)]
static MOCK_ACP_EXECUTIONS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::VecDeque<MockAcpExecution>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::VecDeque::new()));

#[cfg(test)]
static MOCK_ACP_EXECUTION_SERIAL: std::sync::LazyLock<std::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(()));

async fn execute_wave_worker_acp_prompt(
    index: u32,
    worker_backend: &CliBackend,
    prompt: &str,
    _worker_events_path: &Path,
    wave_timeout: Duration,
    cwd: PathBuf,
    stall_detection: ralph_core::StallDetectionConfig,
    mut cancel_rx: tokio::sync::watch::Receiver<bool>,
    worker_rpc_tx: Option<tokio::sync::mpsc::Sender<RpcEvent>>,
    worker_tui_state: Option<Arc<std::sync::Mutex<ralph_tui::TuiState>>>,
) -> AcpWaveExecutionResult {
    #[cfg(test)]
    {
        if let Some(mock) = {
            let mut queued = MOCK_ACP_EXECUTIONS.lock().expect("mock ACP execution lock");
            queued.pop_front()
        } {
            mock.write_capture(worker_backend, prompt, _worker_events_path);
            mock.write_events(_worker_events_path);
            return match mock {
                MockAcpExecution::Success { success, .. } => {
                    AcpWaveExecutionResult::Completed(Ok((success, 0)))
                }
                MockAcpExecution::Error { error, .. } => {
                    AcpWaveExecutionResult::Completed(Err(error))
                }
                MockAcpExecution::Timeout { .. } => AcpWaveExecutionResult::TimedOut,
            };
        }
    }

    let mut executor = AcpExecutor::new(worker_backend.clone(), cwd);
    executor.set_stall_detection(Some(stall_detection));
    let mut handler = WaveWorkerStreamHandler::new(index, worker_rpc_tx, worker_tui_state);

    tokio::select! {
        _ = cancel_rx.changed() => AcpWaveExecutionResult::Cancelled,
        res = tokio::time::timeout(wave_timeout, executor.execute(prompt, &mut handler)) => match res {
            Ok(Ok(result)) => AcpWaveExecutionResult::Completed(Ok((
                result.success,
                result.input_tokens.saturating_add(result.output_tokens),
            ))),
            Ok(Err(e)) => AcpWaveExecutionResult::Completed(Err(e.to_string())),
            Err(_) => AcpWaveExecutionResult::TimedOut,
        }
    }
}

async fn run_wave_worker_acp(
    index: u32,
    worker_backend: &CliBackend,
    prompt: &str,
    worker_events_path: &Path,
    wave_timeout: Duration,
    cwd: PathBuf,
    stall_detection: ralph_core::StallDetectionConfig,
    cancel_rx: tokio::sync::watch::Receiver<bool>,
    tx: tokio::sync::mpsc::UnboundedSender<(u32, bool, Duration)>,
    worker_rpc_tx: Option<tokio::sync::mpsc::Sender<RpcEvent>>,
    worker_tui_state: Option<Arc<std::sync::Mutex<ralph_tui::TuiState>>>,
) -> (u32, WaveWorkerOutcome, crate::swarm_runner::WaveWorkerMeta) {
    let start = std::time::Instant::now();
    let result = execute_wave_worker_acp_prompt(
        index,
        worker_backend,
        prompt,
        worker_events_path,
        wave_timeout,
        cwd,
        stall_detection,
        cancel_rx,
        worker_rpc_tx,
        worker_tui_state,
    )
    .await;
    let duration = start.elapsed();
    let events = read_worker_events(worker_events_path);
    let _ = fs::remove_file(worker_events_path);

    match result {
        AcpWaveExecutionResult::Completed(Ok((success, tokens))) => {
            let _ = tx.send((index, success, duration));
            (
                index,
                Ok((events, duration, success)),
                crate::swarm_runner::WaveWorkerMeta {
                    tokens,
                    ..Default::default()
                },
            )
        }
        AcpWaveExecutionResult::Completed(Err(error)) => {
            let stalled = error
                .to_lowercase()
                .contains("stall")
                .then(|| error.clone());
            let _ = tx.send((index, false, duration));
            (
                index,
                Err((format!("ACP worker failed: {error}"), duration)),
                crate::swarm_runner::WaveWorkerMeta {
                    stalled,
                    ..Default::default()
                },
            )
        }
        AcpWaveExecutionResult::Cancelled => {
            let _ = tx.send((index, false, duration));
            (
                index,
                Err(("ACP worker cancelled".to_string(), duration)),
                crate::swarm_runner::WaveWorkerMeta {
                    cancelled: true,
                    ..Default::default()
                },
            )
        }
        AcpWaveExecutionResult::TimedOut if events.is_empty() => {
            let _ = tx.send((index, false, duration));
            (
                index,
                Err((
                    format!(
                        "Worker timed out after {}s without emitting events",
                        wave_timeout.as_secs()
                    ),
                    duration,
                )),
                crate::swarm_runner::WaveWorkerMeta::default(),
            )
        }
        AcpWaveExecutionResult::TimedOut => {
            let _ = tx.send((index, false, duration));
            (
                index,
                Ok((events, duration, false)),
                crate::swarm_runner::WaveWorkerMeta::default(),
            )
        }
    }
}

#[cfg(test)]
fn forced_test_wave_pty_failure<'a>(worker_backend: &'a CliBackend, key: &str) -> Option<&'a str> {
    worker_backend
        .env_vars
        .iter()
        .find_map(|(name, value)| (name == key).then_some(value.as_str()))
}

async fn run_wave_worker_pty(
    index: u32,
    worker_backend: &CliBackend,
    prompt: &str,
    worker_events_path: &Path,
    wave_timeout: Duration,
    cwd: PathBuf,
    stall_detection: ralph_core::StallDetectionConfig,
    mut cancel_rx: tokio::sync::watch::Receiver<bool>,
    active_pids: Arc<std::sync::Mutex<std::collections::HashMap<u32, i32>>>,
    tx: tokio::sync::mpsc::UnboundedSender<(u32, bool, Duration)>,
    worker_rpc_tx: Option<tokio::sync::mpsc::Sender<RpcEvent>>,
    worker_tui_state: Option<Arc<std::sync::Mutex<ralph_tui::TuiState>>>,
) -> (u32, WaveWorkerOutcome, crate::swarm_runner::WaveWorkerMeta) {
    let start = std::time::Instant::now();

    let (cmd, args, stdin_input, _temp_file_guard) = worker_backend.build_command(prompt, false);
    let mut stdin_prompt_file = None;

    let output_format = worker_backend.output_format;

    #[cfg(test)]
    if let Some(error) =
        forced_test_wave_pty_failure(worker_backend, "RALPH_TEST_FORCE_PTY_OPEN_FAIL")
    {
        let duration = start.elapsed();
        let _ = fs::remove_file(worker_events_path);
        let _ = tx.send((index, false, duration));
        return (
            index,
            Err((format!("PTY open failed: {error}"), duration)),
            crate::swarm_runner::WaveWorkerMeta::default(),
        );
    }

    let pty_system = portable_pty::native_pty_system();
    let pty_pair = match pty_system.openpty(portable_pty::PtySize {
        rows: 24,
        cols: 120,
        pixel_width: 0,
        pixel_height: 0,
    }) {
        Ok(pair) => pair,
        Err(e) => {
            let duration = start.elapsed();
            let _ = fs::remove_file(worker_events_path);
            let _ = tx.send((index, false, duration));
            return (
                index,
                Err((format!("PTY open failed: {e}"), duration)),
                crate::swarm_runner::WaveWorkerMeta::default(),
            );
        }
    };

    let (spawn_cmd, spawn_args) = if let Some(input) = stdin_input.as_ref() {
        let mut prompt_file = match tempfile::NamedTempFile::new() {
            Ok(file) => file,
            Err(e) => {
                let duration = start.elapsed();
                let _ = fs::remove_file(worker_events_path);
                let _ = tx.send((index, false, duration));
                return (
                    index,
                    Err((
                        format!("PTY stdin temp file creation failed: {e}"),
                        duration,
                    )),
                    crate::swarm_runner::WaveWorkerMeta::default(),
                );
            }
        };
        if let Err(e) = std::io::Write::write_all(&mut prompt_file, input.as_bytes()) {
            let duration = start.elapsed();
            let _ = fs::remove_file(worker_events_path);
            let _ = tx.send((index, false, duration));
            return (
                index,
                Err((format!("PTY stdin temp file write failed: {e}"), duration)),
                crate::swarm_runner::WaveWorkerMeta::default(),
            );
        }

        let wrapper_args = std::iter::once("-c".to_string())
            .chain(std::iter::once(
                r#"prompt_file="$1"; shift; exec "$@" < "$prompt_file""#.to_string(),
            ))
            .chain(std::iter::once("sh".to_string()))
            .chain(std::iter::once(prompt_file.path().display().to_string()))
            .chain(std::iter::once(cmd.clone()))
            .chain(args.iter().cloned())
            .collect::<Vec<_>>();
        stdin_prompt_file = Some(prompt_file);
        ("sh".to_string(), wrapper_args)
    } else {
        (cmd.clone(), args.clone())
    };

    let mut cmd_builder = portable_pty::CommandBuilder::new(&spawn_cmd);
    cmd_builder.args(&spawn_args);
    cmd_builder.cwd(&cwd);
    for (key, value) in &worker_backend.env_vars {
        cmd_builder.env(key, value);
    }
    cmd_builder.env("TERM", "dumb");
    cmd_builder.env("NO_COLOR", "1");

    let mut child = match pty_pair.slave.spawn_command(cmd_builder) {
        Ok(child) => child,
        Err(e) => {
            let duration = start.elapsed();
            let _ = fs::remove_file(worker_events_path);
            let _ = tx.send((index, false, duration));
            return (
                index,
                Err((format!("PTY spawn failed: {e}"), duration)),
                crate::swarm_runner::WaveWorkerMeta::default(),
            );
        }
    };
    drop(pty_pair.slave);

    if let Some(pid_raw) = child.process_id().and_then(|id| i32::try_from(id).ok())
        && let Ok(mut guard) = active_pids.lock()
    {
        guard.insert(index, pid_raw);
    }

    if let Some(input) = stdin_input
        && stdin_prompt_file.is_none()
        && let Ok(mut writer) = pty_pair.master.take_writer()
    {
        let _ = writer.write_all(input.as_bytes());
        let _ = writer.write_all(b"\n");
        let _ = writer.flush();
    }

    #[cfg(test)]
    if let Some(error) =
        forced_test_wave_pty_failure(worker_backend, "RALPH_TEST_FORCE_PTY_READER_FAIL")
    {
        #[cfg(unix)]
        crate::swarm_runner::terminate_wave_worker_pty_group(&mut child).await;
        if let Ok(mut guard) = active_pids.lock() {
            guard.remove(&index);
        }
        let duration = start.elapsed();
        let _ = fs::remove_file(worker_events_path);
        let _ = tx.send((index, false, duration));
        return (
            index,
            Err((format!("PTY reader failed: {error}"), duration)),
            crate::swarm_runner::WaveWorkerMeta::default(),
        );
    }

    let pty_reader = match pty_pair.master.try_clone_reader() {
        Ok(reader) => reader,
        Err(e) => {
            #[cfg(unix)]
            crate::swarm_runner::terminate_wave_worker_pty_group(&mut child).await;
            if let Ok(mut guard) = active_pids.lock() {
                guard.remove(&index);
            }
            let duration = start.elapsed();
            let _ = fs::remove_file(worker_events_path);
            let _ = tx.send((index, false, duration));
            return (
                index,
                Err((format!("PTY reader failed: {e}"), duration)),
                crate::swarm_runner::WaveWorkerMeta::default(),
            );
        }
    };

    let (line_tx, mut line_rx) = tokio::sync::mpsc::channel::<String>(256);
    let reader_handle = std::thread::spawn(move || {
        use std::io::BufRead;
        let reader = std::io::BufReader::new(pty_reader);
        for line in reader.lines() {
            match line {
                Ok(line) => {
                    if line_tx.blocking_send(line).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    let mut watchdog = ralph_adapters::ProgressWatchdog::new(stall_detection, Some(cwd));
    let mut watchdog_state = crate::swarm_runner::WaveStreamWatchdogState::new();
    let mut timed_out = false;
    let mut cancelled = false;
    let mut stalled_reason: Option<String> = None;
    let worker_deadline = tokio::time::Instant::now() + wave_timeout;
    let mut line_count: u64 = 0;

    loop {
        if *cancel_rx.borrow() {
            cancelled = true;
            break;
        }
        let next_line = tokio::select! {
            _ = cancel_rx.changed() => {
                cancelled = true;
                break;
            }
            res = tokio::time::timeout_at(worker_deadline, line_rx.recv()) => match res {
                Ok(Some(line)) => line,
                Ok(None) => break,
                Err(_) => {
                    timed_out = true;
                    break;
                }
            }
        };

        line_count += 1;
        if line_count == 1 {
            info!(
                worker = index,
                line_len = next_line.len(),
                ?output_format,
                "Wave worker: first stdout line received"
            );
        }

        watchdog_state.observe_line(&next_line, output_format, &mut watchdog);
        if let Some(trigger) = watchdog.take_tripped() {
            warn!(
                worker = index,
                trigger = %trigger,
                "Wave worker ProgressWatchdog tripped — terminating process group"
            );
            stalled_reason = Some(trigger.summary());
            break;
        }

        if let Some(delta) = extract_readable_delta(&next_line, output_format) {
            if let Some(ref rpc_tx) = worker_rpc_tx {
                let _ = rpc_tx.try_send(RpcEvent::WaveWorkerTextDelta {
                    worker_index: index,
                    delta: delta.clone(),
                });
            }
            if let Some(ref state) = worker_tui_state {
                let tui_lines = ralph_tui::text_to_lines(&delta);
                push_to_wave_worker_buffer(state, index as usize, &tui_lines);
            }
        }
    }

    if timed_out || cancelled || stalled_reason.is_some() {
        #[cfg(unix)]
        crate::swarm_runner::terminate_wave_worker_pty_group(&mut child).await;
        #[cfg(not(unix))]
        {
            let _ = child.kill();
        }
    }

    let wait_bound = Duration::from_secs(5);
    let (status, _) = match tokio::time::timeout(
        wait_bound,
        tokio::task::spawn_blocking(move || {
            let status = child.wait();
            let _ = reader_handle.join();
            (status, ())
        }),
    )
    .await
    {
        Ok(Ok((status, ()))) => (status, ()),
        Ok(Err(_)) => (Err(std::io::Error::other("join task panicked")), ()),
        Err(_) => {
            warn!(
                worker = index,
                wait_bound_secs = wait_bound.as_secs(),
                "Wave worker child.wait() did not return after group kill"
            );
            (
                Err(std::io::Error::other(
                    "wave worker did not exit after group kill",
                )),
                (),
            )
        }
    };

    if let Ok(mut guard) = active_pids.lock() {
        guard.remove(&index);
    }

    let success = status
        .map(|s| s.success() && !timed_out && !cancelled && stalled_reason.is_none())
        .unwrap_or(false);
    let duration = start.elapsed();
    let tokens = watchdog_state.observed_tokens();
    let meta = crate::swarm_runner::WaveWorkerMeta {
        tokens,
        stalled: stalled_reason.clone(),
        cancelled,
        ..Default::default()
    };

    let events = read_worker_events(worker_events_path);
    let _ = fs::remove_file(worker_events_path);

    if let Some(reason) = stalled_reason {
        let _ = tx.send((index, false, duration));
        (
            index,
            Err((format!("Worker stalled: {reason}"), duration)),
            meta,
        )
    } else if cancelled {
        let _ = tx.send((index, false, duration));
        (index, Err(("Worker cancelled".to_string(), duration)), meta)
    } else if timed_out && events.is_empty() {
        let _ = tx.send((index, false, duration));
        (
            index,
            Err((
                format!(
                    "Worker timed out after {}s without emitting events",
                    wave_timeout.as_secs()
                ),
                duration,
            )),
            meta,
        )
    } else {
        let _ = tx.send((index, success, duration));
        (index, Ok((events, duration, success)), meta)
    }
}

fn truncate_wave_worker_preview(text: &str) -> String {
    if text.len() > 200 {
        let end = ralph_core::floor_char_boundary(text, 200);
        format!("{}…", &text[..end])
    } else {
        text.to_string()
    }
}

/// Extract a human-readable text delta from a single stdout line.
fn extract_readable_delta(line: &str, output_format: BackendOutputFormat) -> Option<String> {
    match output_format {
        BackendOutputFormat::Text | BackendOutputFormat::Acp => Some(format!("{line}\n")),
        BackendOutputFormat::StreamJson => {
            use ralph_adapters::{ClaudeStreamEvent, ClaudeStreamParser, ContentBlock};
            match ClaudeStreamParser::parse_line(line) {
                Some(ClaudeStreamEvent::Assistant { message, .. }) => {
                    let mut text = String::new();
                    for block in message.content {
                        match block {
                            ContentBlock::Text { text: t } => {
                                text.push_str(&t);
                                text.push('\n');
                            }
                            ContentBlock::ToolUse { name, input, .. } => {
                                text.push_str(&format!("⚙ {name}({input})\n"));
                            }
                        }
                    }
                    if text.is_empty() { None } else { Some(text) }
                }
                Some(ClaudeStreamEvent::User { message }) => {
                    let mut text = String::new();
                    for block in message.content {
                        let ralph_adapters::UserContentBlock::ToolResult { content, .. } = block;
                        if !content.is_empty() {
                            text.push_str(&format!(
                                "→ {}\n",
                                truncate_wave_worker_preview(&content)
                            ));
                        }
                    }
                    if text.is_empty() { None } else { Some(text) }
                }
                _ => None,
            }
        }
        BackendOutputFormat::CopilotStreamJson => {
            CopilotStreamParser::extract_text(line).map(|text| {
                if text.ends_with('\n') {
                    text
                } else {
                    format!("{text}\n")
                }
            })
        }
        BackendOutputFormat::PiStreamJson | BackendOutputFormat::OmpStreamJson => {
            match PiFamilyStreamParser::parse_line(line) {
                Some(PiFamilyEvent::MessageUpdate {
                    assistant_message_event: PiFamilyAssistantEvent::TextDelta { delta },
                }) => Some(delta),
                Some(PiFamilyEvent::MessageUpdate {
                    assistant_message_event: PiFamilyAssistantEvent::Error { reason },
                }) => Some(format!("✗ {}\n", truncate_wave_worker_preview(&reason))),
                Some(PiFamilyEvent::ToolExecutionStart {
                    tool_name, args, ..
                }) => Some(format!("⚙ {tool_name}({args})\n")),
                Some(PiFamilyEvent::ToolExecutionEnd {
                    result, is_error, ..
                }) => {
                    let output = result
                        .content
                        .iter()
                        .filter_map(|block| match block {
                            PiFamilyContentBlock::Text { text } => Some(text.as_str()),
                            PiFamilyContentBlock::Other => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    if output.is_empty() {
                        None
                    } else if is_error {
                        Some(format!("✗ {}\n", truncate_wave_worker_preview(&output)))
                    } else {
                        Some(format!("→ {}\n", truncate_wave_worker_preview(&output)))
                    }
                }
                _ => None,
            }
        }
        BackendOutputFormat::AgyStreamJson => {
            use ralph_adapters::AgyStreamEvent;
            match AgyStreamParser::parse_line(line) {
                Some(AgyStreamEvent::StepUpdate { step_update }) => {
                    if step_update.step_type.as_deref() == Some("agent_response") {
                        step_update.text_delta
                    } else if step_update.step_type.as_deref() == Some("tool") {
                        if let Some(tool_info) = step_update.tool_info {
                            if step_update.state.as_deref() == Some("ACTIVE") {
                                let name = tool_info
                                    .name
                                    .or(step_update.tool_name)
                                    .unwrap_or_else(|| "tool".to_string());
                                let params =
                                    tool_info.parameters.unwrap_or(serde_json::Value::Null);
                                Some(format!("⚙ {name}({params})\n"))
                            } else if step_update.state.as_deref() == Some("DONE") {
                                tool_info.output.map(|out| {
                                    format!("→ {}\n", truncate_wave_worker_preview(&out))
                                })
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                }
                _ => None,
            }
        }
        BackendOutputFormat::OpenCodeStreamJson => {
            use ralph_adapters::OpenCodeStreamEvent;
            match OpenCodeStreamParser::parse_line(line) {
                Some(OpenCodeStreamEvent::Text { part, .. }) if !part.text.is_empty() => {
                    Some(part.text)
                }
                Some(OpenCodeStreamEvent::ToolUse { part, .. }) => {
                    let name = part.tool.unwrap_or_else(|| "tool".to_string());
                    let state = part.state?;
                    match state.status.as_deref() {
                        Some("completed") => state
                            .output
                            .map(|out| format!("→ {}\n", truncate_wave_worker_preview(&out))),
                        Some("error") => state
                            .error
                            .or(state.output)
                            .map(|err| format!("✗ {}\n", truncate_wave_worker_preview(&err))),
                        _ => Some(format!(
                            "⚙ {name}({})\n",
                            state.input.unwrap_or(serde_json::Value::Null)
                        )),
                    }
                }
                Some(OpenCodeStreamEvent::Error { error, .. }) => {
                    let msg = error
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| error.to_string());
                    Some(format!("✗ {}\n", truncate_wave_worker_preview(&msg)))
                }
                _ => None,
            }
        }
    }
}

/// Read events from a per-worker events file.
fn read_worker_events(path: &Path) -> Vec<ralph_core::Event> {
    let Ok(content) = fs::read_to_string(path) else {
        return Vec::new();
    };

    content
        .lines()
        .filter_map(|line| serde_json::from_str::<ralph_core::Event>(line).ok())
        .collect()
}

/// Merge wave result events into the main events file.
///
/// Appends all result events to the main JSONL file so the aggregator hat
/// picks them up on the next iteration.
#[cfg(test)]
fn merge_wave_results_to_events_file(
    completed: &ralph_core::CompletedWave,
    events_file: &Path,
    publish_topics: &[String],
) -> Result<()> {
    merge_wave_results_to_events_file_with_total(completed, events_file, publish_topics, None)
}

fn merge_wave_results_to_events_file_with_total(
    completed: &ralph_core::CompletedWave,
    events_file: &Path,
    publish_topics: &[String],
    wave_total: Option<u32>,
) -> Result<()> {
    use std::io::Write;

    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(events_file)
        .with_context(|| format!("Failed to open events file: {}", events_file.display()))?;

    let ts = chrono::Utc::now().to_rfc3339();

    // Build all records into a single buffer, then write_all once for atomic
    // append (consistent with EventLogger::log and write_wave_events).
    let mut buf = String::new();

    for result in &completed.results {
        for event in &result.events {
            let mut record = serde_json::json!({
                "topic": event.topic.as_str(),
                "payload": event.payload,
                "ts": ts,
                "wave_id": completed.wave_id,
                "wave_index": result.index,
            });
            if let Some(total) = wave_total {
                record["wave_total"] = serde_json::Value::Number(total.into());
            }
            buf.push_str(&serde_json::to_string(&record)?);
            buf.push('\n');
        }
    }

    // Also write failure events so the aggregator knows about partial results
    for failure in &completed.failures {
        let mut record = serde_json::json!({
            "topic": "wave.worker.failed",
            "payload": format!("Worker {} failed: {}", failure.index, failure.error),
            "ts": ts,
            "wave_id": completed.wave_id,
            "wave_index": failure.index,
        });
        if let Some(total) = wave_total {
            record["wave_total"] = serde_json::Value::Number(total.into());
        }
        buf.push_str(&serde_json::to_string(&record)?);
        buf.push('\n');

        // Emit synthetic events on the hat's publish topics so downstream
        // aggregators can still trigger even when workers fail/timeout
        for topic in publish_topics {
            let mut record = serde_json::json!({
                "topic": topic,
                "payload": format!(
                    "## Worker {} (FAILED)\n\nError: {}",
                    failure.index, failure.error
                ),
                "ts": ts,
                "wave_id": completed.wave_id,
                "wave_index": failure.index,
            });
            if let Some(total) = wave_total {
                record["wave_total"] = serde_json::Value::Number(total.into());
            }
            buf.push_str(&serde_json::to_string(&record)?);
            buf.push('\n');
        }
    }

    file.write_all(buf.as_bytes())?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::CwdGuard;
    use ralph_core::HatRegistry;
    use ralph_core::planning_session::{ConversationEntry, ConversationType};
    use ralph_proto::{Hat, Topic};
    use std::ffi::OsStr;
    use std::sync::Arc;
    use std::sync::Mutex;

    #[test]
    fn test_report_rpc_termination_preserves_reason_and_exit_code() {
        use super::TerminationReason::*;

        let cases = [
            (CompletionPromise, "completed", 0),
            (MaxIterations, "max_iterations", 2),
            (MaxScriptRuns, "max_script_runs", 2),
            (MaxRuntime, "max_runtime", 2),
            (MaxCost, "max_cost", 2),
            (ConsecutiveFailures, "consecutive_failures", 1),
            (LoopThrashing, "loop_thrashing", 1),
            (LoopStale, "loop_stale", 1),
            (ValidationFailure, "validation_failure", 1),
            (Stopped, "stopped", 1),
            (Interrupted, "interrupted", 130),
            (RestartRequested, "restart_requested", 3),
            (WorkspaceGone, "workspace_gone", 1),
            (Cancelled, "cancelled", 0),
        ];
        let state = ralph_core::LoopState::default();
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);

        for (reason, expected_reason, expected_code) in cases {
            report_rpc_termination(&reason, &state, None, Some(&tx));
            let event = serde_json::to_value(rx.try_recv().unwrap()).unwrap();
            assert_eq!(event["type"], "loop_terminated", "{reason:?}");
            assert_eq!(event["reason"], expected_reason, "{reason:?}");
            assert_eq!(event["reason"], reason.as_str(), "{reason:?}");
            assert_eq!(event["exit_code"], expected_code, "{reason:?}");
            assert_eq!(event["exit_code"], reason.exit_code(), "{reason:?}");
        }
    }

    #[test]
    fn test_context_tokens_from_pty_result_uses_live_peak_without_cache_double_count() {
        let pty_result = ralph_adapters::PtyExecutionResult {
            output: String::new(),
            stripped_output: String::new(),
            extracted_text: String::new(),
            success: true,
            exit_code: Some(0),
            termination: ralph_adapters::TerminationType::Natural,
            total_cost_usd: 0.0,
            input_tokens: 90_000,
            output_tokens: 1_200,
            cache_read_tokens: 30_000,
            cache_write_tokens: 10_000,
            num_turns: 3,
            protocol_error: None,
            context_window: 200_000,
            stall: None,
        };

        assert_eq!(context_tokens_from_pty_result(&pty_result), 90_000);
    }

    #[test]
    fn test_stream_reported_context_window_beats_configured_one() {
        let mut config = RalphConfig::default();
        config.event_loop.context_window_tokens = None;
        let default = context_window_for_backend(&config, "claude");
        assert_eq!(default, 200_000);
        assert_eq!(
            reported_or_configured_context_window(1_000_000, default),
            1_000_000
        );

        // The stream also beats an explicit override: it is the running
        // model's actual window.
        config.event_loop.context_window_tokens = Some(128_000);
        let overridden = context_window_for_backend(&config, "claude");
        assert_eq!(
            reported_or_configured_context_window(1_000_000, overridden),
            1_000_000
        );

        // Nothing reported: the configured window stands.
        assert_eq!(
            reported_or_configured_context_window(0, overridden),
            128_000
        );
        assert_eq!(reported_or_configured_context_window(0, default), 200_000);
    }

    #[test]
    fn test_context_window_for_backend_uses_effective_hat_backend() {
        let mut config = RalphConfig::default();
        config.cli.backend = "kiro".to_string();
        config.event_loop.context_window_tokens = None;

        assert_eq!(context_window_for_backend(&config, "kiro"), 0);
        assert_eq!(context_window_for_backend(&config, "pi"), 200_000);
        assert_eq!(context_window_for_backend(&config, "claude"), 200_000);
    }

    #[test]
    fn test_resolve_loop_id_fresh_generates_new() {
        let temp = tempfile::TempDir::new().unwrap();
        let ctx = ralph_core::LoopContext::primary(temp.path().to_path_buf());
        ctx.ensure_ralph_dir().unwrap();

        let id = resolve_loop_id(&ctx, false, None);
        assert!(
            id.starts_with("primary-"),
            "Fresh run should generate primary-{{timestamp}}, got: {}",
            id
        );
    }

    #[test]
    fn test_resolve_loop_id_continue_reuses_marker() {
        let temp = tempfile::TempDir::new().unwrap();
        let ctx = ralph_core::LoopContext::primary(temp.path().to_path_buf());
        ctx.ensure_ralph_dir().unwrap();

        // Write a marker from a "previous run"
        std::fs::write(
            ctx.ralph_dir().join("current-loop-id"),
            "primary-20260303-100000",
        )
        .unwrap();

        let id = resolve_loop_id(&ctx, true, None);
        assert_eq!(
            id, "primary-20260303-100000",
            "--continue should reuse existing loop ID"
        );
    }

    #[test]
    fn test_resolve_loop_id_continue_explicit_overrides_marker() {
        let temp = tempfile::TempDir::new().unwrap();
        let ctx = ralph_core::LoopContext::primary(temp.path().to_path_buf());
        ctx.ensure_ralph_dir().unwrap();

        std::fs::write(
            ctx.ralph_dir().join("current-loop-id"),
            "primary-20260303-100000",
        )
        .unwrap();

        let id = resolve_loop_id(&ctx, true, Some("custom-loop-42"));
        assert_eq!(
            id, "custom-loop-42",
            "--loop-id should override the marker file"
        );
    }

    #[test]
    fn test_resolve_loop_id_continue_no_marker_generates_new() {
        let temp = tempfile::TempDir::new().unwrap();
        let ctx = ralph_core::LoopContext::primary(temp.path().to_path_buf());
        ctx.ensure_ralph_dir().unwrap();

        // No marker file exists
        let id = resolve_loop_id(&ctx, true, None);
        assert!(
            id.starts_with("primary-"),
            "--continue without marker should fall back to generating new ID, got: {}",
            id
        );
    }

    #[test]
    fn test_create_robot_service_uses_web_mode_without_telegram_token() {
        let temp = tempfile::TempDir::new().unwrap();
        let ctx = ralph_core::LoopContext::primary(temp.path().to_path_buf());
        let mut config = RalphConfig::default();
        config.robot.enabled = true;
        config.robot.mode = ralph_core::RobotMode::Web;
        config.robot.timeout_seconds = Some(0);

        let service = create_robot_service(&config, &ctx).expect("web robot service");
        let question_id = service
            .send_question("Need approval?")
            .expect("send question through trait object");

        assert_eq!(question_id, 1);
        assert!(
            temp.path().join(".ralph/api/robot-question.json").exists(),
            "web mode should write question file"
        );

        service.stop();
    }

    #[test]
    fn test_prepare_tui_iteration_seeds_max_iterations() {
        let state = Arc::new(Mutex::new(ralph_tui::TuiState::new()));

        let lines = prepare_tui_iteration(&state, "Planner".to_string(), "claude".to_string(), 42);

        assert!(lines.is_some(), "should return a lines handle");
        let state = state.lock().expect("state lock");
        assert_eq!(state.max_iterations, Some(42));
        assert_eq!(state.total_iterations(), 1);
    }

    #[cfg(unix)]
    fn write_fake_executable(dir: &Path, name: &str, body: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        let script = format!("#!/bin/sh\n{}\n", body);
        std::fs::write(&path, script).expect("write script");
        let mut perms = std::fs::metadata(&path).expect("metadata").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).expect("chmod");
        path
    }

    #[cfg(unix)]
    static FAKE_PATH_BACKEND_SERIAL: std::sync::LazyLock<std::sync::Mutex<()>> =
        std::sync::LazyLock::new(|| std::sync::Mutex::new(()));

    #[cfg(unix)]
    static FAKE_PATH_BACKEND_BIN: std::sync::LazyLock<
        std::sync::Mutex<Option<std::path::PathBuf>>,
    > = std::sync::LazyLock::new(|| std::sync::Mutex::new(None));

    #[cfg(unix)]
    struct FakePathBackendsGuard {
        _guard: std::sync::MutexGuard<'static, ()>,
        _temp_dir: tempfile::TempDir,
        installed_paths: Vec<std::path::PathBuf>,
    }

    #[cfg(unix)]
    impl Drop for FakePathBackendsGuard {
        fn drop(&mut self) {
            for path in &self.installed_paths {
                let _ = std::fs::remove_file(path);
            }
            *FAKE_PATH_BACKEND_BIN
                .lock()
                .expect("fake PATH backend bin lock") = None;
        }
    }

    #[cfg(unix)]
    fn install_fake_path_backends(backends: &[(&str, &str)]) -> FakePathBackendsGuard {
        let guard = FAKE_PATH_BACKEND_SERIAL
            .lock()
            .expect("fake PATH backend serial lock");
        let temp_dir = tempfile::tempdir().expect("fake backend temp dir");
        let bin_dir = temp_dir.path().join("bin");
        std::fs::create_dir_all(&bin_dir).expect("fake backend bin dir");

        let mut installed_paths = Vec::with_capacity(backends.len());
        for (name, body) in backends {
            let path = bin_dir.join(name);
            assert!(
                !path.exists(),
                "expected fake backend slot to be free: {}",
                path.display()
            );
            installed_paths.push(write_fake_executable(&bin_dir, name, body));
        }
        *FAKE_PATH_BACKEND_BIN
            .lock()
            .expect("fake PATH backend bin lock") = Some(bin_dir.clone());

        FakePathBackendsGuard {
            _guard: guard,
            _temp_dir: temp_dir,
            installed_paths,
        }
    }

    #[cfg(test)]
    struct MockAcpExecutionGuard {
        _guard: std::sync::MutexGuard<'static, ()>,
    }

    #[cfg(test)]
    impl Drop for MockAcpExecutionGuard {
        fn drop(&mut self) {
            MOCK_ACP_EXECUTIONS
                .lock()
                .expect("mock ACP execution queue")
                .clear();
        }
    }

    #[cfg(test)]
    fn install_mock_acp_executions(executions: Vec<MockAcpExecution>) -> MockAcpExecutionGuard {
        let guard = MOCK_ACP_EXECUTION_SERIAL
            .lock()
            .expect("mock ACP execution serial lock");
        *MOCK_ACP_EXECUTIONS
            .lock()
            .expect("mock ACP execution queue") = executions.into_iter().collect();
        MockAcpExecutionGuard { _guard: guard }
    }

    #[cfg(unix)]
    fn hook_spec_with_command_and_on_error_and_suspend_mode(
        name: &str,
        command: Vec<String>,
        on_error: HookOnError,
        suspend_mode: Option<HookSuspendMode>,
    ) -> ralph_core::HookSpec {
        ralph_core::HookSpec {
            name: name.to_string(),
            command,
            cwd: None,
            env: std::collections::HashMap::new(),
            timeout_seconds: None,
            max_output_bytes: None,
            on_error: Some(on_error),
            suspend_mode,
            mutate: ralph_core::HookMutationConfig::default(),
            extra: std::collections::HashMap::new(),
        }
    }

    #[cfg(unix)]
    fn hook_spec_with_command_and_on_error(
        name: &str,
        command: Vec<String>,
        on_error: HookOnError,
    ) -> ralph_core::HookSpec {
        hook_spec_with_command_and_on_error_and_suspend_mode(name, command, on_error, None)
    }

    #[cfg(unix)]
    fn hook_spec_with_command(name: &str, command: Vec<String>) -> ralph_core::HookSpec {
        hook_spec_with_command_and_on_error(name, command, HookOnError::Warn)
    }

    #[cfg(unix)]
    fn recording_hook(name: &str, log_path: &Path) -> ralph_core::HookSpec {
        hook_spec_with_command(
            name,
            vec![
                "sh".to_string(),
                "-c".to_string(),
                r#"payload="$(cat)"
phase="$(printf '%s' "$payload" | grep -o '"phase_event":"[^"]*"' | cut -d'"' -f4)"
printf '%s|%s\n' "$1" "$phase" >> "$2""#
                    .to_string(),
                "hook-recorder".to_string(),
                name.to_string(),
                log_path.to_string_lossy().into_owned(),
            ],
        )
    }

    #[cfg(unix)]
    fn payload_recording_hook(name: &str, log_path: &Path) -> ralph_core::HookSpec {
        hook_spec_with_command(
            name,
            vec![
                "sh".to_string(),
                "-c".to_string(),
                r#"payload="$(cat)"
printf '%s\n' "$payload" >> "$1""#
                    .to_string(),
                "hook-payload-recorder".to_string(),
                log_path.to_string_lossy().into_owned(),
            ],
        )
    }

    #[cfg(unix)]
    fn test_hooks(
        ctx: &LoopContext,
        events: std::collections::HashMap<HookPhaseEvent, Vec<ralph_core::HookSpec>>,
    ) -> LoopHooks<'_> {
        LoopHooks::new(
            "loop-test",
            ctx,
            5,
            &ralph_core::HooksConfig {
                enabled: true,
                events,
                ..Default::default()
            },
        )
    }

    fn task_context(active_hat: &str) -> HookPayloadContextInput {
        HookPayloadContextInput {
            selected_hat: Some("builder".to_string()),
            selected_task: Some("task-123".to_string()),
            ..active_hat_context(active_hat)
        }
    }

    #[cfg(unix)]
    fn dispatch_test_event_loop(workspace_root: &Path) -> EventLoop {
        let mut config = RalphConfig::default();
        config.core.workspace_root = workspace_root.to_path_buf();
        EventLoop::new(config)
    }

    #[cfg(unix)]
    fn dispatch_test_event_loop_with_context(workspace_root: &Path) -> (EventLoop, LoopContext) {
        let mut config = RalphConfig::default();
        config.core.workspace_root = workspace_root.to_path_buf();
        let context = LoopContext::primary(workspace_root.to_path_buf());
        let event_loop = EventLoop::with_context(config, context.clone());
        (event_loop, context)
    }

    fn dispatch_test_event_loop_from_yaml_with_context(
        workspace_root: &Path,
        yaml: &str,
    ) -> (EventLoop, LoopContext) {
        let mut config: RalphConfig = serde_yaml::from_str(yaml).expect("parse config");
        config.core.workspace_root = workspace_root.to_path_buf();
        let context = LoopContext::primary(workspace_root.to_path_buf());
        let event_loop = EventLoop::with_context(config, context.clone());
        (event_loop, context)
    }

    #[cfg(unix)]
    fn dispatch_test_event_loop_with_diagnostics(workspace_root: &Path) -> EventLoop {
        let mut config = RalphConfig::default();
        config.core.workspace_root = workspace_root.to_path_buf();
        let diagnostics =
            ralph_core::diagnostics::DiagnosticsCollector::with_enabled(workspace_root, true)
                .expect("create diagnostics collector");
        EventLoop::with_diagnostics(config, diagnostics)
    }

    #[cfg(unix)]
    fn read_hook_run_telemetry_entries(workspace_root: &Path) -> Vec<HookRunTelemetryEntry> {
        let diagnostics_root = workspace_root.join(".ralph").join("diagnostics");
        let mut session_dirs: Vec<_> = std::fs::read_dir(&diagnostics_root)
            .expect("read diagnostics root")
            .filter_map(Result::ok)
            .collect();
        session_dirs.sort_by_key(|entry| entry.path());

        let latest_session = session_dirs
            .last()
            .expect("at least one diagnostics session should exist");
        let hook_runs_path = latest_session.path().join("hook-runs.jsonl");
        let content = std::fs::read_to_string(&hook_runs_path).expect("read hook-runs.jsonl");

        content
            .lines()
            .map(|line| serde_json::from_str(line).expect("parse hook run telemetry entry"))
            .collect()
    }

    #[cfg(unix)]
    fn read_hook_log(log_path: &Path) -> Vec<String> {
        std::fs::read_to_string(log_path)
            .expect("read hook log")
            .lines()
            .map(str::to_string)
            .collect()
    }

    #[cfg(unix)]
    fn read_hook_payload_log(log_path: &Path) -> Vec<serde_json::Value> {
        std::fs::read_to_string(log_path)
            .expect("read hook payload log")
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).expect("parse hook payload JSON"))
            .collect()
    }

    fn suspend_outcome_with_mode(
        phase_event: HookPhaseEvent,
        hook_name: &str,
        suspend_mode: HookSuspendMode,
    ) -> HookDispatchOutcome {
        HookDispatchOutcome {
            phase_event,
            hook_name: hook_name.to_string(),
            disposition: HookDisposition::Suspend,
            suspend_mode,
            failure: Some(HookDispatchFailure::HookRunFailed {
                exit_code: Some(41),
                timed_out: false,
            }),

            mutation_parse_outcome: HookMutationParseOutcome::Disabled,
        }
    }

    fn suspend_outcome(phase_event: HookPhaseEvent, hook_name: &str) -> HookDispatchOutcome {
        suspend_outcome_with_mode(phase_event, hook_name, HookSuspendMode::WaitForResume)
    }

    fn block_on_test_future<F>(future: F) -> F::Output
    where
        F: std::future::Future,
    {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("build tokio runtime")
            .block_on(future)
    }

    #[cfg(unix)]
    #[test]
    fn test_dispatch_phase_event_hooks_routes_by_phase_and_preserves_order() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let log_path = temp_dir.path().join("hook-dispatch.log");

        let mut events = std::collections::HashMap::new();
        events.insert(
            HookPhaseEvent::PreIterationStart,
            vec![
                recording_hook("pre-iteration-first", &log_path),
                recording_hook("pre-iteration-second", &log_path),
            ],
        );
        events.insert(
            HookPhaseEvent::PostLoopStart,
            vec![recording_hook("post-loop-only", &log_path)],
        );

        let event_loop = dispatch_test_event_loop(temp_dir.path());
        let loop_ctx = LoopContext::primary(temp_dir.path().to_path_buf());
        let mut hooks = test_hooks(&loop_ctx, events);

        hooks.run(
            &event_loop,
            HookPhaseEvent::PreIterationStart,
            1,
            task_context("ralph"),
        );

        assert_eq!(
            read_hook_log(&log_path),
            vec![
                "pre-iteration-first|pre.iteration.start".to_string(),
                "pre-iteration-second|pre.iteration.start".to_string(),
            ]
        );

        hooks.run(
            &event_loop,
            HookPhaseEvent::PostLoopStart,
            1,
            active_hat_context("ralph"),
        );

        assert_eq!(
            read_hook_log(&log_path),
            vec![
                "pre-iteration-first|pre.iteration.start".to_string(),
                "pre-iteration-second|pre.iteration.start".to_string(),
                "post-loop-only|post.loop.start".to_string(),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_ac13_mutation_disabled_json_output_is_inert_for_accumulator_and_downstream_payloads() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let payload_log_path = temp_dir
            .path()
            .join("hook-metadata-disabled-payloads.jsonl");

        let mut disabled_mutation_spec = hook_spec_with_command(
            "metadata-emitter",
            vec![
                "sh".to_string(),
                "-c".to_string(),
                "printf '%s' '{\"metadata\":{\"risk_score\":0.72}}'".to_string(),
            ],
        );
        disabled_mutation_spec.mutate = hook_mutation_config(false);

        let mut events = std::collections::HashMap::new();
        events.insert(HookPhaseEvent::PreLoopStart, vec![disabled_mutation_spec]);
        events.insert(
            HookPhaseEvent::PostLoopStart,
            vec![payload_recording_hook(
                "payload-recorder",
                &payload_log_path,
            )],
        );

        let event_loop = dispatch_test_event_loop(temp_dir.path());
        let loop_ctx = LoopContext::primary(temp_dir.path().to_path_buf());
        let mut hooks = test_hooks(&loop_ctx, events);
        hooks
            .metadata
            .insert("upstream".to_string(), serde_json::json!("preserved"));

        let metadata_before_merge = hooks.metadata.clone();
        let pre_outcomes = hooks.run(
            &event_loop,
            HookPhaseEvent::PreLoopStart,
            0,
            active_hat_context("planner"),
        );

        assert_eq!(pre_outcomes.len(), 1);
        assert_eq!(pre_outcomes[0].disposition, HookDisposition::Pass);
        assert_eq!(pre_outcomes[0].failure, None);
        assert_eq!(
            pre_outcomes[0].mutation_parse_outcome,
            HookMutationParseOutcome::Disabled
        );

        assert_eq!(hooks.metadata, metadata_before_merge);

        hooks.run(
            &event_loop,
            HookPhaseEvent::PostLoopStart,
            0,
            active_hat_context("planner"),
        );

        let payloads = read_hook_payload_log(&payload_log_path);
        assert_eq!(payloads.len(), 1);
        assert_eq!(
            payloads[0]["metadata"]["accumulated"],
            serde_json::json!({"upstream":"preserved"})
        );

        let payload_accumulated = payloads[0]["metadata"]["accumulated"]
            .as_object()
            .expect("metadata.accumulated object");
        assert!(!payload_accumulated.contains_key("hook_metadata"));
    }

    #[cfg(unix)]
    #[test]
    fn test_ac14_mutation_enabled_updates_only_namespaced_metadata_in_downstream_payloads() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let payload_log_path = temp_dir.path().join("hook-metadata-enabled-payloads.jsonl");

        let mut mutation_spec = hook_spec_with_command(
            "metadata-emitter",
            vec![
                "sh".to_string(),
                "-c".to_string(),
                "printf '%s' '{\"metadata\":{\"risk_score\":0.72,\"gates\":[\"policy_check\"]}}'"
                    .to_string(),
            ],
        );
        mutation_spec.mutate = hook_mutation_config(true);

        let mut events = std::collections::HashMap::new();
        events.insert(HookPhaseEvent::PreLoopStart, vec![mutation_spec]);
        events.insert(
            HookPhaseEvent::PostLoopStart,
            vec![payload_recording_hook(
                "payload-recorder",
                &payload_log_path,
            )],
        );

        let event_loop = dispatch_test_event_loop(temp_dir.path());
        let loop_ctx = LoopContext::primary(temp_dir.path().to_path_buf());
        let mut hooks = test_hooks(&loop_ctx, events);
        hooks
            .metadata
            .insert("upstream".to_string(), serde_json::json!("preserved"));

        let pre_outcomes = hooks.run(
            &event_loop,
            HookPhaseEvent::PreLoopStart,
            0,
            active_hat_context("planner"),
        );
        assert!(matches!(
            pre_outcomes[0].mutation_parse_outcome,
            HookMutationParseOutcome::Parsed { .. }
        ));

        assert_eq!(
            serde_json::Value::Object(hooks.metadata.clone()),
            serde_json::json!({
                "upstream": "preserved",
                "hook_metadata": {
                    "metadata-emitter": {
                        "risk_score": 0.72,
                        "gates": ["policy_check"]
                    }
                }
            })
        );

        hooks.run(
            &event_loop,
            HookPhaseEvent::PostLoopStart,
            0,
            active_hat_context("planner"),
        );

        let payloads = read_hook_payload_log(&payload_log_path);
        assert_eq!(payloads.len(), 1);
        let payload = &payloads[0];

        assert_eq!(payload["phase_event"], serde_json::json!("post.loop.start"));
        assert_eq!(
            payload["context"]["active_hat"],
            serde_json::json!("planner")
        );
        assert_eq!(
            payload["metadata"]["accumulated"],
            serde_json::json!({
                "upstream": "preserved",
                "hook_metadata": {
                    "metadata-emitter": {
                        "risk_score": 0.72,
                        "gates": ["policy_check"]
                    }
                }
            })
        );

        let payload_object = payload.as_object().expect("payload object");
        assert!(!payload_object.contains_key("prompt"));
        assert!(!payload_object.contains_key("events"));
        assert!(!payload_object.contains_key("config"));

        let context = payload["context"]
            .as_object()
            .expect("payload context object");
        assert!(!context.contains_key("prompt"));
        assert!(!context.contains_key("events"));
        assert!(!context.contains_key("config"));

        let payload_accumulated = payload["metadata"]["accumulated"]
            .as_object()
            .expect("metadata.accumulated object");
        assert!(!payload_accumulated.contains_key("risk_score"));
        assert!(!payload_accumulated.contains_key("gates"));
    }

    #[cfg(unix)]
    #[test]
    fn test_dispatch_phase_event_hooks_noop_when_disabled_or_unconfigured() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let log_path = temp_dir.path().join("hook-noop.log");

        let mut events = std::collections::HashMap::new();
        events.insert(
            HookPhaseEvent::PreIterationStart,
            vec![recording_hook("should-not-run", &log_path)],
        );

        let event_loop = dispatch_test_event_loop(temp_dir.path());
        let loop_ctx = LoopContext::primary(temp_dir.path().to_path_buf());
        let mut disabled_hooks = LoopHooks::new(
            "loop-test",
            &loop_ctx,
            5,
            &ralph_core::HooksConfig {
                enabled: false,
                events: events.clone(),
                ..Default::default()
            },
        );
        let disabled_outcomes = disabled_hooks.run(
            &event_loop,
            HookPhaseEvent::PreIterationStart,
            1,
            task_context("ralph"),
        );

        let empty_outcomes = test_hooks(&loop_ctx, std::collections::HashMap::new()).run(
            &event_loop,
            HookPhaseEvent::PreIterationStart,
            1,
            task_context("ralph"),
        );

        let mismatched_phase_outcomes = test_hooks(&loop_ctx, events).run(
            &event_loop,
            HookPhaseEvent::PostLoopStart,
            1,
            active_hat_context("ralph"),
        );

        assert!(
            disabled_outcomes.is_empty(),
            "disabled hooks must be a no-op"
        );
        assert!(
            empty_outcomes.is_empty(),
            "empty hooks config must be a no-op"
        );
        assert!(
            mismatched_phase_outcomes.is_empty(),
            "dispatching a phase without hooks must be a no-op"
        );
        assert!(
            !log_path.exists(),
            "hook log should not be created on no-op paths"
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_dispatch_phase_event_hooks_returns_dispositions_and_failure_context() {
        let temp_dir = tempfile::tempdir().expect("temp dir");

        let mut events = std::collections::HashMap::new();
        events.insert(
            HookPhaseEvent::PreLoopStart,
            vec![
                hook_spec_with_command(
                    "hook-pass",
                    vec!["sh".to_string(), "-c".to_string(), "exit 0".to_string()],
                ),
                hook_spec_with_command(
                    "hook-warn",
                    vec!["sh".to_string(), "-c".to_string(), "exit 7".to_string()],
                ),
                hook_spec_with_command_and_on_error(
                    "hook-block",
                    vec!["sh".to_string(), "-c".to_string(), "exit 23".to_string()],
                    HookOnError::Block,
                ),
            ],
        );

        let event_loop = dispatch_test_event_loop(temp_dir.path());
        let loop_ctx = LoopContext::primary(temp_dir.path().to_path_buf());
        let mut hooks = test_hooks(&loop_ctx, events);

        let outcomes = hooks.run(
            &event_loop,
            HookPhaseEvent::PreLoopStart,
            1,
            active_hat_context("ralph"),
        );

        assert_eq!(outcomes.len(), 3);

        assert_eq!(outcomes[0].hook_name, "hook-pass");
        assert_eq!(outcomes[0].phase_event, HookPhaseEvent::PreLoopStart);
        assert_eq!(outcomes[0].disposition, HookDisposition::Pass);
        assert!(outcomes[0].failure.is_none());

        assert_eq!(outcomes[1].hook_name, "hook-warn");
        assert_eq!(outcomes[1].disposition, HookDisposition::Warn);
        assert_eq!(
            outcomes[1].failure,
            Some(HookDispatchFailure::HookRunFailed {
                exit_code: Some(7),
                timed_out: false,
            })
        );

        assert_eq!(outcomes[2].hook_name, "hook-block");
        assert_eq!(outcomes[2].disposition, HookDisposition::Block);
        assert_eq!(
            outcomes[2].failure,
            Some(HookDispatchFailure::HookRunFailed {
                exit_code: Some(23),
                timed_out: false,
            })
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_dispatch_phase_event_hooks_maps_executor_failures_to_on_error_disposition() {
        let temp_dir = tempfile::tempdir().expect("temp dir");

        let mut events = std::collections::HashMap::new();
        events.insert(
            HookPhaseEvent::PreLoopStart,
            vec![
                hook_spec_with_command(
                    "warn-exec-error",
                    vec!["definitely-not-a-real-exec-warn".to_string()],
                ),
                hook_spec_with_command_and_on_error(
                    "block-exec-error",
                    vec!["definitely-not-a-real-exec-block".to_string()],
                    HookOnError::Block,
                ),
            ],
        );

        let event_loop = dispatch_test_event_loop(temp_dir.path());
        let loop_ctx = LoopContext::primary(temp_dir.path().to_path_buf());
        let mut hooks = test_hooks(&loop_ctx, events);

        let outcomes = hooks.run(
            &event_loop,
            HookPhaseEvent::PreLoopStart,
            1,
            active_hat_context("ralph"),
        );

        assert_eq!(outcomes.len(), 2);
        assert_eq!(outcomes[0].hook_name, "warn-exec-error");
        assert_eq!(outcomes[0].disposition, HookDisposition::Warn);
        match &outcomes[0].failure {
            Some(HookDispatchFailure::HookExecutionError { message }) => {
                assert!(
                    message.contains("definitely-not-a-real-exec-warn"),
                    "executor failure context should include missing command"
                );
            }
            other => panic!("expected execution error failure context, got {other:?}"),
        }

        assert_eq!(outcomes[1].hook_name, "block-exec-error");
        assert_eq!(outcomes[1].disposition, HookDisposition::Block);
        match &outcomes[1].failure {
            Some(HookDispatchFailure::HookExecutionError { message }) => {
                assert!(
                    message.contains("definitely-not-a-real-exec-block"),
                    "executor failure context should include missing command"
                );
            }
            other => panic!("expected execution error failure context, got {other:?}"),
        }
    }

    // AC-15: JSON-only mutation format errors must flow through lifecycle on_error dispositions.
    #[cfg(unix)]
    #[test]
    fn test_ac15_dispatch_phase_event_hooks_non_json_mutation_warn_continues_through_block_gate() {
        let temp_dir = tempfile::tempdir().expect("temp dir");

        let mut warn_hook = hook_spec_with_command_and_on_error(
            "warn-invalid-mutation",
            vec![
                "sh".to_string(),
                "-c".to_string(),
                "printf '%s' 'oops'".to_string(),
            ],
            HookOnError::Warn,
        );
        warn_hook.mutate = hook_mutation_config(true);

        let mut events = std::collections::HashMap::new();
        events.insert(HookPhaseEvent::PreLoopStart, vec![warn_hook]);

        let event_loop = dispatch_test_event_loop(temp_dir.path());
        let loop_ctx = LoopContext::primary(temp_dir.path().to_path_buf());
        let mut hooks = test_hooks(&loop_ctx, events);

        let outcomes = hooks.run(
            &event_loop,
            HookPhaseEvent::PreLoopStart,
            1,
            active_hat_context("ralph"),
        );

        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].disposition, HookDisposition::Warn);
        assert!(matches!(
            outcomes[0].mutation_parse_outcome,
            HookMutationParseOutcome::Invalid(_)
        ));
        assert!(matches!(
            &outcomes[0].failure,
            Some(HookDispatchFailure::InvalidMutationOutput { message })
            if message.contains("not valid JSON")
        ));
        assert!(fail_if_blocking(&outcomes).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn test_ac15_dispatch_phase_event_hooks_non_json_mutation_block_surfaces_invalid_output_reason()
    {
        let temp_dir = tempfile::tempdir().expect("temp dir");

        let mut block_hook = hook_spec_with_command_and_on_error(
            "block-invalid-mutation",
            vec![
                "sh".to_string(),
                "-c".to_string(),
                "printf '%s' 'oops'".to_string(),
            ],
            HookOnError::Block,
        );
        block_hook.mutate = hook_mutation_config(true);

        let mut events = std::collections::HashMap::new();
        events.insert(HookPhaseEvent::PreLoopStart, vec![block_hook]);

        let event_loop = dispatch_test_event_loop(temp_dir.path());
        let loop_ctx = LoopContext::primary(temp_dir.path().to_path_buf());
        let mut hooks = test_hooks(&loop_ctx, events);

        let outcomes = hooks.run(
            &event_loop,
            HookPhaseEvent::PreLoopStart,
            1,
            active_hat_context("ralph"),
        );

        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].disposition, HookDisposition::Block);
        assert!(matches!(
            &outcomes[0].failure,
            Some(HookDispatchFailure::InvalidMutationOutput { message })
            if message.contains("not valid JSON")
        ));

        let block_error = fail_if_blocking(&outcomes)
            .expect_err("block disposition should fail loop.start boundary");
        let block_message = block_error.to_string();
        assert!(block_message.contains("block-invalid-mutation"));
        assert!(block_message.contains("pre.loop.start"));
        assert!(block_message.contains("invalid mutation output"));
        assert!(block_message.contains("not valid JSON"));
    }

    #[cfg(unix)]
    #[test]
    fn test_dispatch_phase_event_hooks_runtime_failure_takes_precedence_over_mutation_parse_error()
    {
        let temp_dir = tempfile::tempdir().expect("temp dir");

        let mut block_hook = hook_spec_with_command_and_on_error(
            "block-runtime-failure",
            vec![
                "sh".to_string(),
                "-c".to_string(),
                "printf '%s' 'oops'; exit 23".to_string(),
            ],
            HookOnError::Block,
        );
        block_hook.mutate = hook_mutation_config(true);

        let mut events = std::collections::HashMap::new();
        events.insert(HookPhaseEvent::PreLoopStart, vec![block_hook]);

        let event_loop = dispatch_test_event_loop(temp_dir.path());
        let loop_ctx = LoopContext::primary(temp_dir.path().to_path_buf());
        let mut hooks = test_hooks(&loop_ctx, events);

        let outcomes = hooks.run(
            &event_loop,
            HookPhaseEvent::PreLoopStart,
            1,
            active_hat_context("ralph"),
        );

        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].disposition, HookDisposition::Block);
        assert_eq!(
            outcomes[0].failure,
            Some(HookDispatchFailure::HookRunFailed {
                exit_code: Some(23),
                timed_out: false,
            })
        );
        assert!(matches!(
            outcomes[0].mutation_parse_outcome,
            HookMutationParseOutcome::Invalid(_)
        ));

        let block_error = fail_if_blocking(&outcomes)
            .expect_err("block disposition should fail loop.start boundary");
        let block_message = block_error.to_string();
        assert!(block_message.contains("hook exited with code 23"));
        assert!(!block_message.contains("invalid mutation output"));
    }

    #[cfg(unix)]
    #[test]
    fn test_ac15_dispatch_phase_event_hooks_non_json_mutation_suspend_uses_wait_for_resume_gate() {
        let temp_dir = tempfile::tempdir().expect("temp dir");

        let mut suspend_hook = hook_spec_with_command_and_on_error(
            "suspend-invalid-mutation",
            vec![
                "sh".to_string(),
                "-c".to_string(),
                "printf '%s' 'oops'".to_string(),
            ],
            HookOnError::Suspend,
        );
        suspend_hook.mutate = hook_mutation_config(true);

        let mut events = std::collections::HashMap::new();
        events.insert(HookPhaseEvent::PreIterationStart, vec![suspend_hook]);

        let event_loop = dispatch_test_event_loop(temp_dir.path());
        let loop_ctx = LoopContext::primary(temp_dir.path().to_path_buf());
        let mut hooks = test_hooks(&loop_ctx, events);
        let suspend_state_store = SuspendStateStore::new(temp_dir.path());

        let outcomes = hooks.run(
            &event_loop,
            HookPhaseEvent::PreIterationStart,
            1,
            active_hat_context("planner"),
        );

        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].disposition, HookDisposition::Suspend);
        assert!(matches!(
            &outcomes[0].failure,
            Some(HookDispatchFailure::InvalidMutationOutput { message })
            if message.contains("not valid JSON")
        ));
        assert!(fail_if_blocking(&outcomes).is_ok());

        let resume_store = suspend_state_store.clone();
        let resume_handle = std::thread::spawn(move || {
            let wait_started_at = std::time::Instant::now();
            while !resume_store.suspend_state_path().exists() {
                assert!(
                    wait_started_at.elapsed() < Duration::from_secs(2),
                    "suspend-state should be written before resume"
                );
                std::thread::sleep(Duration::from_millis(10));
            }

            let suspend_state = resume_store
                .read_suspend_state()
                .expect("read suspend-state")
                .expect("suspend-state should exist while waiting");
            assert!(suspend_state.reason.contains("invalid mutation output"));
            assert!(suspend_state.reason.contains("not valid JSON"));

            resume_store
                .write_resume_requested()
                .expect("write resume signal");
        });

        let wait_result = block_on_test_future(wait_for_resume_if_suspended(
            &outcomes,
            "loop-test",
            &suspend_state_store,
        ))
        .expect("wait helper should succeed");

        resume_handle
            .join()
            .expect("resume helper thread should not panic");

        assert_eq!(wait_result, None);
        assert!(
            suspend_state_store
                .read_suspend_state()
                .expect("read suspend-state after resume")
                .is_none(),
            "suspend-state should be cleared after resume"
        );
        assert!(
            !suspend_state_store.resume_requested_path().exists(),
            "resume-requested should be consumed after resume"
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_loop_start_dispatch_warn_continues_and_block_aborts() {
        let temp_dir = tempfile::tempdir().expect("temp dir");

        let mut events = std::collections::HashMap::new();
        events.insert(
            HookPhaseEvent::PreLoopStart,
            vec![hook_spec_with_command_and_on_error(
                "warn-pre-loop-start",
                vec!["sh".to_string(), "-c".to_string(), "exit 17".to_string()],
                HookOnError::Warn,
            )],
        );
        events.insert(
            HookPhaseEvent::PostLoopStart,
            vec![hook_spec_with_command_and_on_error(
                "block-post-loop-start",
                vec!["sh".to_string(), "-c".to_string(), "exit 29".to_string()],
                HookOnError::Block,
            )],
        );

        let event_loop = dispatch_test_event_loop(temp_dir.path());
        let loop_ctx = LoopContext::primary(temp_dir.path().to_path_buf());
        let mut hooks = test_hooks(&loop_ctx, events);

        let pre_loop_start_outcomes = hooks.run(
            &event_loop,
            HookPhaseEvent::PreLoopStart,
            0,
            HookPayloadContextInput::default(),
        );

        assert_eq!(pre_loop_start_outcomes.len(), 1);
        assert_eq!(
            pre_loop_start_outcomes[0].disposition,
            HookDisposition::Warn
        );
        assert_eq!(
            pre_loop_start_outcomes[0].failure,
            Some(HookDispatchFailure::HookRunFailed {
                exit_code: Some(17),
                timed_out: false,
            })
        );
        assert!(
            fail_if_blocking(&pre_loop_start_outcomes).is_ok(),
            "warn disposition should continue across loop.start boundary"
        );

        let post_loop_start_outcomes = hooks.run(
            &event_loop,
            HookPhaseEvent::PostLoopStart,
            0,
            active_hat_context("planner"),
        );

        assert_eq!(post_loop_start_outcomes.len(), 1);
        assert_eq!(
            post_loop_start_outcomes[0].disposition,
            HookDisposition::Block
        );
        let post_loop_start_error = fail_if_blocking(&post_loop_start_outcomes)
            .expect_err("block disposition should abort loop.start boundary");
        let post_loop_start_message = post_loop_start_error.to_string();
        assert!(post_loop_start_message.contains("block-post-loop-start"));
        assert!(post_loop_start_message.contains("post.loop.start"));
        assert!(post_loop_start_message.contains("hook exited with code 29"));
    }

    #[cfg(unix)]
    #[test]
    fn test_iteration_start_dispatch_warn_continues_and_block_aborts() {
        let temp_dir = tempfile::tempdir().expect("temp dir");

        let mut events = std::collections::HashMap::new();
        events.insert(
            HookPhaseEvent::PreIterationStart,
            vec![hook_spec_with_command_and_on_error(
                "warn-pre-iteration-start",
                vec!["sh".to_string(), "-c".to_string(), "exit 19".to_string()],
                HookOnError::Warn,
            )],
        );
        events.insert(
            HookPhaseEvent::PostIterationStart,
            vec![hook_spec_with_command_and_on_error(
                "block-post-iteration-start",
                vec!["sh".to_string(), "-c".to_string(), "exit 31".to_string()],
                HookOnError::Block,
            )],
        );

        let event_loop = dispatch_test_event_loop(temp_dir.path());
        let loop_ctx = LoopContext::primary(temp_dir.path().to_path_buf());
        let mut hooks = test_hooks(&loop_ctx, events);

        let pre_iteration_start_outcomes = hooks.run(
            &event_loop,
            HookPhaseEvent::PreIterationStart,
            1,
            active_hat_context("planner"),
        );

        assert_eq!(pre_iteration_start_outcomes.len(), 1);
        assert_eq!(
            pre_iteration_start_outcomes[0].disposition,
            HookDisposition::Warn
        );
        assert_eq!(
            pre_iteration_start_outcomes[0].failure,
            Some(HookDispatchFailure::HookRunFailed {
                exit_code: Some(19),
                timed_out: false,
            })
        );
        assert!(
            fail_if_blocking(&pre_iteration_start_outcomes).is_ok(),
            "warn disposition should continue across iteration.start boundary"
        );

        let post_iteration_start_outcomes = hooks.run(
            &event_loop,
            HookPhaseEvent::PostIterationStart,
            1,
            task_context("planner"),
        );

        assert_eq!(post_iteration_start_outcomes.len(), 1);
        assert_eq!(
            post_iteration_start_outcomes[0].disposition,
            HookDisposition::Block
        );
        let post_iteration_start_error = fail_if_blocking(&post_iteration_start_outcomes)
            .expect_err("block disposition should abort iteration.start boundary");
        let post_iteration_start_message = post_iteration_start_error.to_string();
        assert!(post_iteration_start_message.contains("block-post-iteration-start"));
        assert!(post_iteration_start_message.contains("post.iteration.start"));
        assert!(post_iteration_start_message.contains("hook exited with code 31"));
    }

    #[cfg(unix)]
    #[test]
    fn test_plan_created_lifecycle_hooks_dispatch_only_for_semantic_plan_batches() {
        use std::io::Write;

        let temp_dir = tempfile::tempdir().expect("temp dir");
        let (mut event_loop, loop_ctx) = dispatch_test_event_loop_with_context(temp_dir.path());
        let events_path = loop_ctx.events_path();
        std::fs::create_dir_all(events_path.parent().expect("events path parent"))
            .expect("create events directory");

        let mut events_file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&events_path)
            .expect("open events file");
        writeln!(
            events_file,
            r#"{{"topic":"task.start","payload":"noop","ts":"2024-01-01T00:00:00Z"}}"#
        )
        .expect("write non-plan event");
        events_file.flush().expect("flush non-plan event");

        let log_path = temp_dir.path().join("plan-created-hook-payloads.jsonl");
        let mut events = std::collections::HashMap::new();
        events.insert(
            HookPhaseEvent::PrePlanCreated,
            vec![payload_recording_hook("pre-plan-created", &log_path)],
        );
        events.insert(
            HookPhaseEvent::PostPlanCreated,
            vec![payload_recording_hook("post-plan-created", &log_path)],
        );
        let mut hooks = test_hooks(&loop_ctx, events);

        assert!(
            !event_loop
                .has_pending_plan_events_in_jsonl()
                .expect("peek non-plan events"),
            "non-plan batches must not trigger pre.plan.created"
        );

        let processed_non_plan = event_loop
            .process_events_from_jsonl()
            .expect("process non-plan batch");
        assert!(processed_non_plan.had_events);
        assert!(
            !processed_non_plan.had_plan_events,
            "non-plan batches must not trigger post.plan.created"
        );
        assert!(
            !log_path.exists(),
            "plan.created hooks should not run for non-plan batches"
        );

        writeln!(
            events_file,
            r#"{{"topic":"plan.created","payload":"ready","ts":"2024-01-01T00:00:01Z"}}"#
        )
        .expect("write plan event");
        events_file.flush().expect("flush plan event");

        assert!(
            event_loop
                .has_pending_plan_events_in_jsonl()
                .expect("peek plan events"),
            "plan.* batches should trigger pre.plan.created"
        );

        let pre_outcomes = hooks.run(
            &event_loop,
            HookPhaseEvent::PrePlanCreated,
            event_loop.state().iteration,
            selected_hat_context("planner"),
        );
        assert!(fail_if_blocking(&pre_outcomes).is_ok());

        let processed_plan = event_loop
            .process_events_from_jsonl()
            .expect("process plan batch");
        assert!(processed_plan.had_events);
        assert!(
            processed_plan.had_plan_events,
            "plan.* batches should trigger post.plan.created"
        );

        let post_outcomes = hooks.run(
            &event_loop,
            HookPhaseEvent::PostPlanCreated,
            event_loop.state().iteration,
            selected_hat_context("planner"),
        );
        assert!(fail_if_blocking(&post_outcomes).is_ok());

        let payloads = read_hook_payload_log(&log_path);
        let observed_phases: Vec<&str> = payloads
            .iter()
            .map(|payload| {
                payload["phase_event"]
                    .as_str()
                    .expect("phase_event should be present")
            })
            .collect();

        assert_eq!(
            observed_phases,
            vec!["pre.plan.created", "post.plan.created"],
            "plan.created hooks should dispatch exactly once around semantic plan batches"
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_human_interact_lifecycle_hooks_dispatch_with_post_outcome_context() {
        use std::io::Write;

        let temp_dir = tempfile::tempdir().expect("temp dir");
        let (mut event_loop, loop_ctx) = dispatch_test_event_loop_with_context(temp_dir.path());
        let events_path = loop_ctx.events_path();
        std::fs::create_dir_all(events_path.parent().expect("events path parent"))
            .expect("create events directory");

        let mut events_file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&events_path)
            .expect("open events file");
        writeln!(
            events_file,
            r#"{{"topic":"human.interact","payload":"Need approval?","ts":"2024-01-01T00:00:00Z"}}"#
        )
        .expect("write human.interact event");
        events_file.flush().expect("flush human.interact event");

        let log_path = temp_dir.path().join("human-interact-hook-payloads.jsonl");
        let mut events = std::collections::HashMap::new();
        events.insert(
            HookPhaseEvent::PreHumanInteract,
            vec![payload_recording_hook("pre-human-interact", &log_path)],
        );
        events.insert(
            HookPhaseEvent::PostHumanInteract,
            vec![payload_recording_hook("post-human-interact", &log_path)],
        );
        let mut hooks = test_hooks(&loop_ctx, events);

        let pending_context = event_loop
            .pending_human_interact_context_in_jsonl()
            .expect("peek pending human.interact context")
            .expect("pending human.interact context should exist");
        assert_eq!(
            pending_context["question"],
            serde_json::json!("Need approval?")
        );
        assert!(
            pending_context.get("outcome").is_none(),
            "pre human.interact context should not include an outcome"
        );

        let pre_outcomes = hooks.run(
            &event_loop,
            HookPhaseEvent::PreHumanInteract,
            event_loop.state().iteration,
            HookPayloadContextInput {
                human_interact: Some(pending_context),
                ..selected_hat_context("planner")
            },
        );
        assert!(fail_if_blocking(&pre_outcomes).is_ok());

        let processed = event_loop
            .process_events_from_jsonl()
            .expect("process human.interact batch");
        let post_context = processed
            .human_interact_context
            .expect("processed context should include human.interact outcome");
        assert_eq!(
            post_context["question"],
            serde_json::json!("Need approval?")
        );
        assert_eq!(
            post_context["outcome"],
            serde_json::json!("no_robot_service")
        );

        let post_outcomes = hooks.run(
            &event_loop,
            HookPhaseEvent::PostHumanInteract,
            event_loop.state().iteration,
            HookPayloadContextInput {
                human_interact: Some(post_context),
                ..selected_hat_context("planner")
            },
        );
        assert!(fail_if_blocking(&post_outcomes).is_ok());

        let payloads = read_hook_payload_log(&log_path);
        assert_eq!(payloads.len(), 2);
        assert_eq!(
            payloads[0]["phase_event"],
            serde_json::json!("pre.human.interact")
        );
        assert_eq!(
            payloads[0]["context"]["human_interact"]["question"],
            serde_json::json!("Need approval?")
        );
        assert!(
            payloads[0]["context"]["human_interact"]
                .get("outcome")
                .is_none(),
            "pre.human.interact payload should not include outcome"
        );

        assert_eq!(
            payloads[1]["phase_event"],
            serde_json::json!("post.human.interact")
        );
        assert_eq!(
            payloads[1]["context"]["human_interact"]["question"],
            serde_json::json!("Need approval?")
        );
        assert_eq!(
            payloads[1]["context"]["human_interact"]["outcome"],
            serde_json::json!("no_robot_service")
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_loop_termination_lifecycle_hooks_dispatch_complete_and_error_boundaries() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let log_path = temp_dir.path().join("loop-termination-hook-payloads.jsonl");

        let mut events = std::collections::HashMap::new();
        events.insert(
            HookPhaseEvent::PreLoopComplete,
            vec![payload_recording_hook("pre-loop-complete", &log_path)],
        );
        events.insert(
            HookPhaseEvent::PostLoopComplete,
            vec![payload_recording_hook("post-loop-complete", &log_path)],
        );
        events.insert(
            HookPhaseEvent::PreLoopError,
            vec![payload_recording_hook("pre-loop-error", &log_path)],
        );
        events.insert(
            HookPhaseEvent::PostLoopError,
            vec![payload_recording_hook("post-loop-error", &log_path)],
        );

        let event_loop = dispatch_test_event_loop(temp_dir.path());
        let loop_ctx = LoopContext::primary(temp_dir.path().to_path_buf());
        let mut hooks = test_hooks(&loop_ctx, events);
        for reason in [
            TerminationReason::CompletionPromise,
            TerminationReason::MaxRuntime,
        ] {
            let (pre, post) = loop_termination_phase_events(&reason);
            let before =
                block_on_test_future(hooks.dispatch_termination(&event_loop, pre, reason.clone()))
                    .expect("pre-termination dispatch should succeed");
            assert_eq!(before, reason);
            let after = block_on_test_future(hooks.dispatch_termination(&event_loop, post, before))
                .expect("post-termination dispatch should succeed");
            assert_eq!(after, reason);
        }

        let payloads = read_hook_payload_log(&log_path);
        let phases: Vec<&str> = payloads
            .iter()
            .map(|payload| {
                payload["phase_event"]
                    .as_str()
                    .expect("phase_event should be present")
            })
            .collect();
        let reasons: Vec<&str> = payloads
            .iter()
            .map(|payload| {
                payload["context"]["termination_reason"]
                    .as_str()
                    .expect("termination_reason should be present")
            })
            .collect();

        assert_eq!(
            phases,
            vec![
                "pre.loop.complete",
                "post.loop.complete",
                "pre.loop.error",
                "post.loop.error"
            ]
        );
        assert_eq!(
            reasons,
            vec!["completed", "completed", "max_runtime", "max_runtime"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_iteration_start_suspend_waits_for_resume_and_clears_artifacts_before_continuing() {
        let temp_dir = tempfile::tempdir().expect("temp dir");

        let mut events = std::collections::HashMap::new();
        events.insert(
            HookPhaseEvent::PreIterationStart,
            vec![hook_spec_with_command_and_on_error(
                "suspend-pre-iteration-start",
                vec!["sh".to_string(), "-c".to_string(), "exit 41".to_string()],
                HookOnError::Suspend,
            )],
        );

        let event_loop = dispatch_test_event_loop(temp_dir.path());
        let loop_ctx = LoopContext::primary(temp_dir.path().to_path_buf());
        let mut hooks = test_hooks(&loop_ctx, events);

        let pre_iteration_start_outcomes = hooks.run(
            &event_loop,
            HookPhaseEvent::PreIterationStart,
            1,
            active_hat_context("planner"),
        );

        assert_eq!(pre_iteration_start_outcomes.len(), 1);
        assert_eq!(
            pre_iteration_start_outcomes[0].disposition,
            HookDisposition::Suspend
        );
        assert_eq!(
            pre_iteration_start_outcomes[0].failure,
            Some(HookDispatchFailure::HookRunFailed {
                exit_code: Some(41),
                timed_out: false,
            })
        );
        assert!(
            fail_if_blocking(&pre_iteration_start_outcomes).is_ok(),
            "suspend disposition should not block iteration.start boundary"
        );

        let suspend_state_store = SuspendStateStore::new(temp_dir.path());

        let wait_result = block_on_test_future(async {
            let wait_outcomes = pre_iteration_start_outcomes.clone();
            let wait_store = suspend_state_store.clone();
            let wait_handle = tokio::spawn(async move {
                wait_for_resume_if_suspended(&wait_outcomes, "loop-test", &wait_store).await
            });

            tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    if suspend_state_store.suspend_state_path().exists() {
                        break;
                    }

                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            })
            .await
            .expect("suspend-state should be written before resume");

            let suspend_state = suspend_state_store
                .read_suspend_state()
                .expect("read suspend-state")
                .expect("suspend-state should exist while waiting for resume");

            assert_eq!(suspend_state.loop_id, "loop-test");
            assert_eq!(suspend_state.phase_event, HookPhaseEvent::PreIterationStart);
            assert_eq!(suspend_state.hook_name, "suspend-pre-iteration-start");
            assert_eq!(suspend_state.suspend_mode, HookSuspendMode::WaitForResume);
            assert!(!suspend_state_store.resume_requested_path().exists());

            suspend_state_store
                .write_resume_requested()
                .expect("write resume signal");

            tokio::time::timeout(Duration::from_secs(2), wait_handle)
                .await
                .expect("wait_for_resume helper should complete after resume signal")
                .expect("wait_for_resume task should not panic")
        })
        .expect("wait helper should succeed");

        assert_eq!(wait_result, None);
        assert!(
            suspend_state_store
                .read_suspend_state()
                .expect("read suspend-state after resume")
                .is_none(),
            "suspend-state should be cleared after resume"
        );
        assert!(
            !suspend_state_store.resume_requested_path().exists(),
            "resume-requested should be consumed after resume"
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_dispatch_phase_event_hooks_retry_backoff_recovers_before_exhaustion() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let attempts_path = temp_dir.path().join("retry-backoff-attempts.txt");

        let mut events = std::collections::HashMap::new();
        events.insert(
            HookPhaseEvent::PreIterationStart,
            vec![hook_spec_with_command_and_on_error_and_suspend_mode(
                "retry-backoff-pre-iteration-start",
                vec![
                    "sh".to_string(),
                    "-c".to_string(),
                    r#"attempts_file="$1"
attempt=0
if [ -f "$attempts_file" ]; then
  attempt="$(cat "$attempts_file")"
fi
attempt=$((attempt + 1))
printf '%s' "$attempt" > "$attempts_file"
if [ "$attempt" -lt 3 ]; then
  exit 41
fi
exit 0"#
                        .to_string(),
                    "retry-backoff-hook".to_string(),
                    attempts_path.to_string_lossy().into_owned(),
                ],
                HookOnError::Suspend,
                Some(HookSuspendMode::RetryBackoff),
            )],
        );

        let event_loop = dispatch_test_event_loop_with_diagnostics(temp_dir.path());
        let loop_ctx = LoopContext::primary(temp_dir.path().to_path_buf());
        let mut hooks = test_hooks(&loop_ctx, events);

        let outcomes = hooks.run(
            &event_loop,
            HookPhaseEvent::PreIterationStart,
            1,
            active_hat_context("planner"),
        );

        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].disposition, HookDisposition::Pass);
        assert_eq!(outcomes[0].suspend_mode, HookSuspendMode::RetryBackoff);
        assert_eq!(outcomes[0].failure, None);

        let attempts = std::fs::read_to_string(&attempts_path).expect("read attempts");
        assert_eq!(attempts.trim(), "3", "hook should recover on third attempt");

        let telemetry_entries = read_hook_run_telemetry_entries(temp_dir.path());
        assert_eq!(telemetry_entries.len(), 3);
        assert_eq!(
            telemetry_entries
                .iter()
                .map(|entry| entry.retry_attempt)
                .collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert!(
            telemetry_entries
                .iter()
                .all(|entry| entry.retry_max_attempts == 4)
        );
        assert!(
            telemetry_entries
                .iter()
                .all(|entry| entry.suspend_mode == HookSuspendMode::RetryBackoff)
        );
        assert_eq!(
            telemetry_entries
                .iter()
                .map(|entry| entry.disposition)
                .collect::<Vec<_>>(),
            vec![
                HookDisposition::Suspend,
                HookDisposition::Suspend,
                HookDisposition::Pass,
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_dispatch_phase_event_hooks_retry_backoff_exhausts_to_suspend() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let attempts_path = temp_dir.path().join("retry-backoff-attempts.txt");

        let mut events = std::collections::HashMap::new();
        events.insert(
            HookPhaseEvent::PostIterationStart,
            vec![hook_spec_with_command_and_on_error_and_suspend_mode(
                "retry-backoff-post-iteration-start",
                vec![
                    "sh".to_string(),
                    "-c".to_string(),
                    r#"attempts_file="$1"
attempt=0
if [ -f "$attempts_file" ]; then
  attempt="$(cat "$attempts_file")"
fi
attempt=$((attempt + 1))
printf '%s' "$attempt" > "$attempts_file"
exit 51"#
                        .to_string(),
                    "retry-backoff-hook".to_string(),
                    attempts_path.to_string_lossy().into_owned(),
                ],
                HookOnError::Suspend,
                Some(HookSuspendMode::RetryBackoff),
            )],
        );

        let event_loop = dispatch_test_event_loop(temp_dir.path());
        let loop_ctx = LoopContext::primary(temp_dir.path().to_path_buf());
        let mut hooks = test_hooks(&loop_ctx, events);

        let outcomes = hooks.run(
            &event_loop,
            HookPhaseEvent::PostIterationStart,
            1,
            task_context("planner"),
        );

        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].disposition, HookDisposition::Suspend);
        assert_eq!(outcomes[0].suspend_mode, HookSuspendMode::RetryBackoff);
        assert_eq!(
            outcomes[0].failure,
            Some(HookDispatchFailure::HookRunFailed {
                exit_code: Some(51),
                timed_out: false,
            })
        );

        let attempts: usize = std::fs::read_to_string(&attempts_path)
            .expect("read attempts")
            .trim()
            .parse()
            .expect("parse attempts");
        assert_eq!(
            attempts,
            RETRY_BACKOFF_DELAYS_MS.len() + 1,
            "retry_backoff should cap retries at the configured schedule"
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_dispatch_phase_event_hooks_retry_backoff_yields_to_stop_signal() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let attempts_path = temp_dir.path().join("retry-backoff-attempts.txt");
        std::fs::create_dir_all(temp_dir.path().join(".ralph")).expect("create .ralph");
        std::fs::write(temp_dir.path().join(".ralph/stop-requested"), "")
            .expect("write stop signal");

        let mut events = std::collections::HashMap::new();
        events.insert(
            HookPhaseEvent::PreLoopStart,
            vec![hook_spec_with_command_and_on_error_and_suspend_mode(
                "retry-backoff-pre-loop-start",
                vec![
                    "sh".to_string(),
                    "-c".to_string(),
                    r#"attempts_file="$1"
attempt=0
if [ -f "$attempts_file" ]; then
  attempt="$(cat "$attempts_file")"
fi
attempt=$((attempt + 1))
printf '%s' "$attempt" > "$attempts_file"
exit 61"#
                        .to_string(),
                    "retry-backoff-hook".to_string(),
                    attempts_path.to_string_lossy().into_owned(),
                ],
                HookOnError::Suspend,
                Some(HookSuspendMode::RetryBackoff),
            )],
        );

        let event_loop = dispatch_test_event_loop(temp_dir.path());
        let loop_ctx = LoopContext::primary(temp_dir.path().to_path_buf());
        let mut hooks = test_hooks(&loop_ctx, events);

        let outcomes = hooks.run(
            &event_loop,
            HookPhaseEvent::PreLoopStart,
            1,
            active_hat_context("ralph"),
        );

        let attempts = std::fs::read_to_string(&attempts_path).expect("read attempts");
        assert_eq!(
            attempts.trim(),
            "1",
            "stop signal should short-circuit retry_backoff retries"
        );

        let suspend_state_store = SuspendStateStore::new(temp_dir.path());
        let wait_result = block_on_test_future(wait_for_resume_if_suspended(
            &outcomes,
            "loop-test",
            &suspend_state_store,
        ))
        .expect("wait helper should succeed");

        assert_eq!(wait_result, Some(TerminationReason::Stopped));
        assert!(!temp_dir.path().join(".ralph/stop-requested").exists());
    }

    #[cfg(unix)]
    #[test]
    fn test_dispatch_phase_event_hooks_wait_then_retry_recovers_after_resume() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let attempts_path = temp_dir.path().join("wait-then-retry-attempts.txt");

        let mut events = std::collections::HashMap::new();
        events.insert(
            HookPhaseEvent::PreIterationStart,
            vec![hook_spec_with_command_and_on_error_and_suspend_mode(
                "wait-then-retry-pre-iteration-start",
                vec![
                    "sh".to_string(),
                    "-c".to_string(),
                    r#"attempts_file="$1"
attempt=0
if [ -f "$attempts_file" ]; then
  attempt="$(cat "$attempts_file")"
fi
attempt=$((attempt + 1))
printf '%s' "$attempt" > "$attempts_file"
if [ "$attempt" -lt 2 ]; then
  exit 71
fi
exit 0"#
                        .to_string(),
                    "wait-then-retry-hook".to_string(),
                    attempts_path.to_string_lossy().into_owned(),
                ],
                HookOnError::Suspend,
                Some(HookSuspendMode::WaitThenRetry),
            )],
        );

        let event_loop = dispatch_test_event_loop_with_diagnostics(temp_dir.path());
        let loop_ctx = LoopContext::primary(temp_dir.path().to_path_buf());
        let mut hooks = test_hooks(&loop_ctx, events);
        let suspend_state_store = SuspendStateStore::new(temp_dir.path());

        let resume_store = suspend_state_store.clone();
        let resume_handle = std::thread::spawn(move || {
            let wait_started_at = std::time::Instant::now();
            while !resume_store.suspend_state_path().exists() {
                assert!(
                    wait_started_at.elapsed() < Duration::from_secs(2),
                    "wait_then_retry should persist suspend-state before waiting"
                );
                std::thread::sleep(Duration::from_millis(10));
            }

            resume_store
                .write_resume_requested()
                .expect("write resume signal");
        });

        let outcomes = hooks.run(
            &event_loop,
            HookPhaseEvent::PreIterationStart,
            1,
            active_hat_context("planner"),
        );

        resume_handle
            .join()
            .expect("resume helper thread should not panic");

        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].disposition, HookDisposition::Pass);
        assert_eq!(outcomes[0].suspend_mode, HookSuspendMode::WaitThenRetry);
        assert_eq!(outcomes[0].failure, None);

        let attempts = std::fs::read_to_string(&attempts_path).expect("read attempts");
        assert_eq!(
            attempts.trim(),
            "2",
            "wait_then_retry should run exactly one retry after resume"
        );
        assert!(
            suspend_state_store
                .read_suspend_state()
                .expect("read suspend-state after wait_then_retry")
                .is_none(),
            "suspend-state should be cleared after wait_then_retry resume"
        );
        assert!(
            !suspend_state_store.resume_requested_path().exists(),
            "resume signal should be consumed under wait_then_retry"
        );

        let telemetry_entries = read_hook_run_telemetry_entries(temp_dir.path());
        assert_eq!(telemetry_entries.len(), 2);
        assert_eq!(
            telemetry_entries
                .iter()
                .map(|entry| entry.retry_attempt)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert!(
            telemetry_entries
                .iter()
                .all(|entry| entry.retry_max_attempts == 2)
        );
        assert!(
            telemetry_entries
                .iter()
                .all(|entry| entry.suspend_mode == HookSuspendMode::WaitThenRetry)
        );
        assert_eq!(
            telemetry_entries
                .iter()
                .map(|entry| entry.disposition)
                .collect::<Vec<_>>(),
            vec![HookDisposition::Suspend, HookDisposition::Pass]
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_dispatch_phase_event_hooks_wait_then_retry_retry_failure_remains_suspended() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let attempts_path = temp_dir.path().join("wait-then-retry-attempts.txt");

        let mut events = std::collections::HashMap::new();
        events.insert(
            HookPhaseEvent::PostIterationStart,
            vec![hook_spec_with_command_and_on_error_and_suspend_mode(
                "wait-then-retry-post-iteration-start",
                vec![
                    "sh".to_string(),
                    "-c".to_string(),
                    r#"attempts_file="$1"
attempt=0
if [ -f "$attempts_file" ]; then
  attempt="$(cat "$attempts_file")"
fi
attempt=$((attempt + 1))
printf '%s' "$attempt" > "$attempts_file"
exit 72"#
                        .to_string(),
                    "wait-then-retry-hook".to_string(),
                    attempts_path.to_string_lossy().into_owned(),
                ],
                HookOnError::Suspend,
                Some(HookSuspendMode::WaitThenRetry),
            )],
        );

        let event_loop = dispatch_test_event_loop(temp_dir.path());
        let loop_ctx = LoopContext::primary(temp_dir.path().to_path_buf());
        let mut hooks = test_hooks(&loop_ctx, events);
        let suspend_state_store = SuspendStateStore::new(temp_dir.path());

        let resume_store = suspend_state_store.clone();
        let resume_handle = std::thread::spawn(move || {
            let wait_started_at = std::time::Instant::now();
            while !resume_store.suspend_state_path().exists() {
                assert!(
                    wait_started_at.elapsed() < Duration::from_secs(2),
                    "wait_then_retry should persist suspend-state before waiting"
                );
                std::thread::sleep(Duration::from_millis(10));
            }

            resume_store
                .write_resume_requested()
                .expect("write resume signal");
        });

        let outcomes = hooks.run(
            &event_loop,
            HookPhaseEvent::PostIterationStart,
            1,
            task_context("planner"),
        );

        resume_handle
            .join()
            .expect("resume helper thread should not panic");

        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].disposition, HookDisposition::Suspend);
        assert_eq!(outcomes[0].suspend_mode, HookSuspendMode::WaitThenRetry);
        assert_eq!(
            outcomes[0].failure,
            Some(HookDispatchFailure::HookRunFailed {
                exit_code: Some(72),
                timed_out: false,
            })
        );

        let attempts = std::fs::read_to_string(&attempts_path).expect("read attempts");
        assert_eq!(
            attempts.trim(),
            "2",
            "wait_then_retry should run a single retry attempt after resume"
        );
        assert!(
            suspend_state_store
                .read_suspend_state()
                .expect("read suspend-state after wait_then_retry")
                .is_none(),
            "first wait_then_retry suspend-state should be cleared after resume"
        );
        assert!(
            !suspend_state_store.resume_requested_path().exists(),
            "resume signal should be consumed after wait_then_retry"
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_dispatch_phase_event_hooks_wait_then_retry_prioritizes_stop_over_resume() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let attempts_path = temp_dir.path().join("wait-then-retry-attempts.txt");
        std::fs::create_dir_all(temp_dir.path().join(".ralph")).expect("create .ralph");
        std::fs::write(temp_dir.path().join(".ralph/stop-requested"), "")
            .expect("write stop signal");
        std::fs::write(temp_dir.path().join(".ralph/resume-requested"), "")
            .expect("write resume signal");

        let mut events = std::collections::HashMap::new();
        events.insert(
            HookPhaseEvent::PreLoopStart,
            vec![hook_spec_with_command_and_on_error_and_suspend_mode(
                "wait-then-retry-pre-loop-start",
                vec![
                    "sh".to_string(),
                    "-c".to_string(),
                    r#"attempts_file="$1"
attempt=0
if [ -f "$attempts_file" ]; then
  attempt="$(cat "$attempts_file")"
fi
attempt=$((attempt + 1))
printf '%s' "$attempt" > "$attempts_file"
exit 73"#
                        .to_string(),
                    "wait-then-retry-hook".to_string(),
                    attempts_path.to_string_lossy().into_owned(),
                ],
                HookOnError::Suspend,
                Some(HookSuspendMode::WaitThenRetry),
            )],
        );

        let event_loop = dispatch_test_event_loop(temp_dir.path());
        let loop_ctx = LoopContext::primary(temp_dir.path().to_path_buf());
        let mut hooks = test_hooks(&loop_ctx, events);
        let suspend_state_store = SuspendStateStore::new(temp_dir.path());

        let outcomes = hooks.run(
            &event_loop,
            HookPhaseEvent::PreLoopStart,
            1,
            active_hat_context("ralph"),
        );

        let attempts = std::fs::read_to_string(&attempts_path).expect("read attempts");
        assert_eq!(
            attempts.trim(),
            "1",
            "stop signal should prevent wait_then_retry from running the retry"
        );

        let wait_result = block_on_test_future(wait_for_resume_if_suspended(
            &outcomes,
            "loop-test",
            &suspend_state_store,
        ))
        .expect("wait helper should succeed");

        assert_eq!(wait_result, Some(TerminationReason::Stopped));
        assert!(!temp_dir.path().join(".ralph/stop-requested").exists());
        assert!(!suspend_state_store.resume_requested_path().exists());
    }

    #[test]
    fn test_run_retry_backoff_policy_replays_configured_schedule_deterministically() {
        let mut observed_delays_ms = Vec::new();
        let mut observed_retry_attempts = Vec::new();

        let outcome = run_retry_backoff_policy(
            "pre.iteration.start",
            "retry-hook",
            &[3, 5, 8],
            |delay, retry_attempt| {
                observed_delays_ms.push(delay.as_millis() as u64);
                assert_eq!(retry_attempt, observed_delays_ms.len());
                RetryBackoffDelayOutcome::Elapsed
            },
            |retry_attempt| {
                observed_retry_attempts.push(retry_attempt);
                if retry_attempt == 4 {
                    HookDispatchOutcome {
                        phase_event: HookPhaseEvent::PreIterationStart,
                        hook_name: "retry-hook".to_string(),
                        disposition: HookDisposition::Pass,
                        suspend_mode: HookSuspendMode::RetryBackoff,
                        failure: None,

                        mutation_parse_outcome: HookMutationParseOutcome::Disabled,
                    }
                } else {
                    suspend_outcome_with_mode(
                        HookPhaseEvent::PreIterationStart,
                        "retry-hook",
                        HookSuspendMode::RetryBackoff,
                    )
                }
            },
            suspend_outcome_with_mode(
                HookPhaseEvent::PreIterationStart,
                "retry-hook",
                HookSuspendMode::RetryBackoff,
            ),
        );

        assert_eq!(observed_delays_ms, vec![3, 5, 8]);
        assert_eq!(observed_retry_attempts, vec![2, 3, 4]);
        assert_eq!(outcome.disposition, HookDisposition::Pass);
        assert_eq!(outcome.failure, None);
    }

    #[test]
    fn test_run_retry_backoff_policy_exhausts_after_last_configured_delay() {
        let mut observed_retry_attempts = Vec::new();

        let outcome = run_retry_backoff_policy(
            "post.iteration.start",
            "retry-hook",
            &[11, 13],
            |_delay, _retry_attempt| RetryBackoffDelayOutcome::Elapsed,
            |retry_attempt| {
                observed_retry_attempts.push(retry_attempt);
                suspend_outcome_with_mode(
                    HookPhaseEvent::PostIterationStart,
                    "retry-hook",
                    HookSuspendMode::RetryBackoff,
                )
            },
            suspend_outcome_with_mode(
                HookPhaseEvent::PostIterationStart,
                "retry-hook",
                HookSuspendMode::RetryBackoff,
            ),
        );

        assert_eq!(observed_retry_attempts, vec![2, 3]);
        assert_eq!(outcome.disposition, HookDisposition::Suspend);
        assert_eq!(
            outcome.failure,
            Some(HookDispatchFailure::HookRunFailed {
                exit_code: Some(41),
                timed_out: false,
            })
        );
    }

    #[test]
    fn test_run_retry_backoff_policy_stop_signal_short_circuits_before_retry_attempt() {
        let initial_outcome = suspend_outcome_with_mode(
            HookPhaseEvent::PreLoopStart,
            "retry-hook",
            HookSuspendMode::RetryBackoff,
        );
        let mut retry_attempt_called = false;

        let outcome = run_retry_backoff_policy(
            "pre.loop.start",
            "retry-hook",
            &[21, 34],
            |_delay, _retry_attempt| RetryBackoffDelayOutcome::StopRequested,
            |_retry_attempt| {
                retry_attempt_called = true;
                initial_outcome.clone()
            },
            initial_outcome.clone(),
        );

        assert!(!retry_attempt_called);
        assert_eq!(outcome, initial_outcome);
    }

    #[test]
    fn test_run_wait_then_retry_policy_resume_retries_once_and_returns_retry_result() {
        let mut clear_suspend_calls = 0usize;
        let mut retry_calls = 0usize;

        let outcome = run_wait_then_retry_policy(
            "pre.iteration.start",
            "wait-hook",
            || Ok(SuspendWaitOutcome::Resume),
            || {
                clear_suspend_calls += 1;
                Ok(())
            },
            || {
                retry_calls += 1;
                HookDispatchOutcome {
                    phase_event: HookPhaseEvent::PreIterationStart,
                    hook_name: "wait-hook".to_string(),
                    disposition: HookDisposition::Pass,
                    suspend_mode: HookSuspendMode::WaitThenRetry,
                    failure: None,

                    mutation_parse_outcome: HookMutationParseOutcome::Disabled,
                }
            },
            suspend_outcome_with_mode(
                HookPhaseEvent::PreIterationStart,
                "wait-hook",
                HookSuspendMode::WaitThenRetry,
            ),
        );

        assert_eq!(clear_suspend_calls, 1);
        assert_eq!(retry_calls, 1);
        assert_eq!(outcome.disposition, HookDisposition::Pass);
        assert_eq!(outcome.failure, None);
    }

    #[test]
    fn test_run_wait_then_retry_policy_retry_failure_returns_suspend() {
        let mut clear_suspend_calls = 0usize;
        let mut retry_calls = 0usize;

        let outcome = run_wait_then_retry_policy(
            "post.iteration.start",
            "wait-hook",
            || Ok(SuspendWaitOutcome::Resume),
            || {
                clear_suspend_calls += 1;
                Ok(())
            },
            || {
                retry_calls += 1;
                suspend_outcome_with_mode(
                    HookPhaseEvent::PostIterationStart,
                    "wait-hook",
                    HookSuspendMode::WaitThenRetry,
                )
            },
            suspend_outcome_with_mode(
                HookPhaseEvent::PostIterationStart,
                "wait-hook",
                HookSuspendMode::WaitThenRetry,
            ),
        );

        assert_eq!(clear_suspend_calls, 1);
        assert_eq!(retry_calls, 1);
        assert_eq!(outcome.disposition, HookDisposition::Suspend);
        assert_eq!(
            outcome.failure,
            Some(HookDispatchFailure::HookRunFailed {
                exit_code: Some(41),
                timed_out: false,
            })
        );
    }

    #[test]
    fn test_run_wait_then_retry_policy_stop_skips_retry_path() {
        let initial_outcome = suspend_outcome_with_mode(
            HookPhaseEvent::PreLoopStart,
            "wait-hook",
            HookSuspendMode::WaitThenRetry,
        );
        let mut clear_suspend_called = false;
        let mut retry_called = false;

        let outcome = run_wait_then_retry_policy(
            "pre.loop.start",
            "wait-hook",
            || Ok(SuspendWaitOutcome::Stop),
            || {
                clear_suspend_called = true;
                Ok(())
            },
            || {
                retry_called = true;
                HookDispatchOutcome {
                    phase_event: HookPhaseEvent::PreLoopStart,
                    hook_name: "wait-hook".to_string(),
                    disposition: HookDisposition::Pass,
                    suspend_mode: HookSuspendMode::WaitThenRetry,
                    failure: None,

                    mutation_parse_outcome: HookMutationParseOutcome::Disabled,
                }
            },
            initial_outcome.clone(),
        );

        assert!(!clear_suspend_called);
        assert!(!retry_called);
        assert_eq!(outcome, initial_outcome);
    }

    #[test]
    fn test_fail_if_blocking_loop_start_outcomes_allows_non_blocking_dispositions() {
        let outcomes = vec![
            HookDispatchOutcome {
                phase_event: HookPhaseEvent::PreLoopStart,
                hook_name: "warn-hook".to_string(),
                disposition: HookDisposition::Warn,
                suspend_mode: HookSuspendMode::WaitForResume,
                failure: Some(HookDispatchFailure::HookRunFailed {
                    exit_code: Some(7),
                    timed_out: false,
                }),

                mutation_parse_outcome: HookMutationParseOutcome::Disabled,
            },
            HookDispatchOutcome {
                phase_event: HookPhaseEvent::PostLoopStart,
                hook_name: "pass-hook".to_string(),
                disposition: HookDisposition::Pass,
                suspend_mode: HookSuspendMode::WaitForResume,
                failure: None,

                mutation_parse_outcome: HookMutationParseOutcome::Disabled,
            },
        ];

        assert!(fail_if_blocking(&outcomes).is_ok());
    }

    #[test]
    fn test_fail_if_blocking_loop_start_outcomes_surfaces_failure_context() {
        let blocked_exit_outcomes = vec![HookDispatchOutcome {
            phase_event: HookPhaseEvent::PostLoopStart,
            hook_name: "block-hook".to_string(),
            disposition: HookDisposition::Block,
            suspend_mode: HookSuspendMode::WaitForResume,
            failure: Some(HookDispatchFailure::HookRunFailed {
                exit_code: Some(42),
                timed_out: false,
            }),

            mutation_parse_outcome: HookMutationParseOutcome::Disabled,
        }];

        let blocked_exit_error = fail_if_blocking(&blocked_exit_outcomes)
            .expect_err("block disposition should fail loop.start boundary");
        let blocked_exit_message = blocked_exit_error.to_string();
        assert!(blocked_exit_message.contains("block-hook"));
        assert!(blocked_exit_message.contains("post.loop.start"));
        assert!(blocked_exit_message.contains("hook exited with code 42"));

        let blocked_exec_outcomes = vec![HookDispatchOutcome {
            phase_event: HookPhaseEvent::PreLoopStart,
            hook_name: "block-exec-hook".to_string(),
            disposition: HookDisposition::Block,
            suspend_mode: HookSuspendMode::WaitForResume,
            failure: Some(HookDispatchFailure::HookExecutionError {
                message: "spawn failed".to_string(),
            }),

            mutation_parse_outcome: HookMutationParseOutcome::Disabled,
        }];

        let blocked_exec_error = fail_if_blocking(&blocked_exec_outcomes)
            .expect_err("block disposition should fail loop.start boundary");
        let blocked_exec_message = blocked_exec_error.to_string();
        assert!(blocked_exec_message.contains("block-exec-hook"));
        assert!(blocked_exec_message.contains("pre.loop.start"));
        assert!(blocked_exec_message.contains("hook execution failed: spawn failed"));
    }

    #[test]
    fn test_fail_if_blocking_iteration_start_outcomes_allows_non_blocking_dispositions() {
        let outcomes = vec![
            HookDispatchOutcome {
                phase_event: HookPhaseEvent::PreIterationStart,
                hook_name: "warn-hook".to_string(),
                disposition: HookDisposition::Warn,
                suspend_mode: HookSuspendMode::WaitForResume,
                failure: Some(HookDispatchFailure::HookRunFailed {
                    exit_code: Some(9),
                    timed_out: false,
                }),

                mutation_parse_outcome: HookMutationParseOutcome::Disabled,
            },
            HookDispatchOutcome {
                phase_event: HookPhaseEvent::PostIterationStart,
                hook_name: "pass-hook".to_string(),
                disposition: HookDisposition::Pass,
                suspend_mode: HookSuspendMode::WaitForResume,
                failure: None,

                mutation_parse_outcome: HookMutationParseOutcome::Disabled,
            },
        ];

        assert!(fail_if_blocking(&outcomes).is_ok());
    }

    #[test]
    fn test_fail_if_blocking_iteration_start_outcomes_surfaces_failure_context() {
        let blocked_timeout_outcomes = vec![HookDispatchOutcome {
            phase_event: HookPhaseEvent::PreIterationStart,
            hook_name: "block-timeout-hook".to_string(),
            disposition: HookDisposition::Block,
            suspend_mode: HookSuspendMode::WaitForResume,
            failure: Some(HookDispatchFailure::HookRunFailed {
                exit_code: None,
                timed_out: true,
            }),

            mutation_parse_outcome: HookMutationParseOutcome::Disabled,
        }];

        let blocked_timeout_error = fail_if_blocking(&blocked_timeout_outcomes)
            .expect_err("block disposition should fail iteration.start boundary");
        let blocked_timeout_message = blocked_timeout_error.to_string();
        assert!(blocked_timeout_message.contains("block-timeout-hook"));
        assert!(blocked_timeout_message.contains("pre.iteration.start"));
        assert!(blocked_timeout_message.contains("hook timed out"));

        let blocked_exec_outcomes = vec![HookDispatchOutcome {
            phase_event: HookPhaseEvent::PostIterationStart,
            hook_name: "block-exec-hook".to_string(),
            disposition: HookDisposition::Block,
            suspend_mode: HookSuspendMode::WaitForResume,
            failure: Some(HookDispatchFailure::HookExecutionError {
                message: "spawn failed".to_string(),
            }),

            mutation_parse_outcome: HookMutationParseOutcome::Disabled,
        }];

        let blocked_exec_error = fail_if_blocking(&blocked_exec_outcomes)
            .expect_err("block disposition should fail iteration.start boundary");
        let blocked_exec_message = blocked_exec_error.to_string();
        assert!(blocked_exec_message.contains("block-exec-hook"));
        assert!(blocked_exec_message.contains("post.iteration.start"));
        assert!(blocked_exec_message.contains("hook execution failed: spawn failed"));
    }

    #[test]
    fn test_fail_if_blocking_human_interact_outcomes_allows_non_blocking_dispositions() {
        let outcomes = vec![
            HookDispatchOutcome {
                phase_event: HookPhaseEvent::PreHumanInteract,
                hook_name: "warn-hook".to_string(),
                disposition: HookDisposition::Warn,
                suspend_mode: HookSuspendMode::WaitForResume,
                failure: Some(HookDispatchFailure::HookRunFailed {
                    exit_code: Some(9),
                    timed_out: false,
                }),

                mutation_parse_outcome: HookMutationParseOutcome::Disabled,
            },
            HookDispatchOutcome {
                phase_event: HookPhaseEvent::PostHumanInteract,
                hook_name: "pass-hook".to_string(),
                disposition: HookDisposition::Pass,
                suspend_mode: HookSuspendMode::WaitForResume,
                failure: None,

                mutation_parse_outcome: HookMutationParseOutcome::Disabled,
            },
        ];

        assert!(fail_if_blocking(&outcomes).is_ok());
    }

    #[test]
    fn test_fail_if_blocking_human_interact_outcomes_surfaces_failure_context() {
        let blocked_timeout_outcomes = vec![HookDispatchOutcome {
            phase_event: HookPhaseEvent::PostHumanInteract,
            hook_name: "block-timeout-hook".to_string(),
            disposition: HookDisposition::Block,
            suspend_mode: HookSuspendMode::WaitForResume,
            failure: Some(HookDispatchFailure::HookRunFailed {
                exit_code: None,
                timed_out: true,
            }),

            mutation_parse_outcome: HookMutationParseOutcome::Disabled,
        }];

        let blocked_timeout_error = fail_if_blocking(&blocked_timeout_outcomes)
            .expect_err("block disposition should fail human.interact boundary");
        let blocked_timeout_message = blocked_timeout_error.to_string();
        assert!(blocked_timeout_message.contains("block-timeout-hook"));
        assert!(blocked_timeout_message.contains("post.human.interact"));
        assert!(blocked_timeout_message.contains("hook timed out"));

        let blocked_exec_outcomes = vec![HookDispatchOutcome {
            phase_event: HookPhaseEvent::PreHumanInteract,
            hook_name: "block-exec-hook".to_string(),
            disposition: HookDisposition::Block,
            suspend_mode: HookSuspendMode::WaitForResume,
            failure: Some(HookDispatchFailure::HookExecutionError {
                message: "spawn failed".to_string(),
            }),

            mutation_parse_outcome: HookMutationParseOutcome::Disabled,
        }];

        let blocked_exec_error = fail_if_blocking(&blocked_exec_outcomes)
            .expect_err("block disposition should fail human.interact boundary");
        let blocked_exec_message = blocked_exec_error.to_string();
        assert!(blocked_exec_message.contains("block-exec-hook"));
        assert!(blocked_exec_message.contains("pre.human.interact"));
        assert!(blocked_exec_message.contains("hook execution failed: spawn failed"));
    }

    #[test]
    fn test_loop_termination_phase_events_maps_success_and_error_reasons() {
        assert_eq!(
            loop_termination_phase_events(&TerminationReason::CompletionPromise),
            (
                HookPhaseEvent::PreLoopComplete,
                HookPhaseEvent::PostLoopComplete
            )
        );
        assert_eq!(
            loop_termination_phase_events(&TerminationReason::MaxRuntime),
            (HookPhaseEvent::PreLoopError, HookPhaseEvent::PostLoopError)
        );
    }

    #[test]
    fn test_termination_active_hat_reports_single_executed_hat() {
        let pending = HatId::new("ralph");
        assert_eq!(
            termination_active_hat(&[HatId::new("builder")], &pending).as_str(),
            "builder"
        );
    }

    #[test]
    fn test_termination_active_hat_falls_back_without_executed_hat() {
        // Termination before any hat executed: keep the pending-derived id.
        // A distinct pending value proves the fallback is preserved, not
        // hardcoded to the coordinator id.
        let pending = HatId::new("planner");
        let empty: Vec<HatId> = Vec::new();
        assert_eq!(termination_active_hat(&empty, &pending).as_str(), "planner");
    }

    #[test]
    fn test_termination_active_hat_falls_back_for_parallel_execution() {
        // Several hats ran: no single provenance exists, so keep the
        // pending-derived id rather than picking arbitrarily.
        let pending = HatId::new("reviewer");
        let hats = vec![HatId::new("builder"), HatId::new("reviewer")];
        assert_eq!(termination_active_hat(&hats, &pending).as_str(), "reviewer");
    }

    #[test]
    fn test_build_loop_termination_payload_input_sets_termination_reason_context() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let loop_ctx = LoopContext::primary(temp_dir.path().to_path_buf());

        let hooks = LoopHooks::new(
            "loop-test",
            &loop_ctx,
            42,
            &ralph_core::HooksConfig::default(),
        );
        let payload_input = hooks.payload(
            7,
            termination_context(
                &TerminationReason::RestartRequested,
                task_context("planner"),
            ),
        );

        assert_eq!(
            payload_input.context.termination_reason.as_deref(),
            Some("restart_requested")
        );
        assert_eq!(payload_input.context.active_hat.as_deref(), Some("planner"));
        assert_eq!(
            payload_input.context.selected_hat.as_deref(),
            Some("builder")
        );
        assert_eq!(
            payload_input.context.selected_task.as_deref(),
            Some("task-123")
        );
    }

    fn hook_mutation_config(enabled: bool) -> HookMutationConfig {
        HookMutationConfig {
            enabled,
            format: Some("json".to_string()),
            extra: std::collections::HashMap::new(),
        }
    }

    fn json_object(value: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
        value.as_object().cloned().expect("json object")
    }

    #[test]
    fn test_parse_hook_mutation_stdout_skips_when_disabled() {
        let outcome =
            parse_hook_mutation_stdout(&HookMutationConfig::default(), "env-guard", "not-json");

        assert_eq!(outcome, HookMutationParseOutcome::Disabled);
    }

    #[test]
    fn test_parse_hook_mutation_stdout_accepts_metadata_only_payload_and_namespaces_by_hook() {
        let outcome = parse_hook_mutation_stdout(
            &hook_mutation_config(true),
            "env-guard",
            r#"{"metadata":{"risk_score":0.72,"gates":["policy_check"]}}"#,
        );

        let HookMutationParseOutcome::Parsed {
            namespaced_metadata,
        } = outcome
        else {
            panic!("expected parsed mutation payload");
        };

        assert_eq!(
            serde_json::Value::Object(namespaced_metadata),
            serde_json::json!({
                "hook_metadata": {
                    "env-guard": {
                        "risk_score": 0.72,
                        "gates": ["policy_check"]
                    }
                }
            })
        );
    }

    #[test]
    fn test_parse_hook_mutation_stdout_rejects_non_json_payload_when_enabled() {
        let outcome = parse_hook_mutation_stdout(&hook_mutation_config(true), "env-guard", "oops");

        let HookMutationParseOutcome::Invalid(HookMutationParseError::InvalidJson { message }) =
            outcome
        else {
            panic!("expected invalid-json mutation parse outcome");
        };

        assert!(message.contains("valid JSON"));
    }

    #[test]
    fn test_parse_hook_mutation_stdout_rejects_non_metadata_payload_shape() {
        let outcome = parse_hook_mutation_stdout(
            &hook_mutation_config(true),
            "env-guard",
            r#"{"metadata":{"risk_score":0.72},"prompt":"inject"}"#,
        );

        let HookMutationParseOutcome::Invalid(HookMutationParseError::InvalidSchema { message }) =
            outcome
        else {
            panic!("expected invalid-schema mutation parse outcome");
        };

        assert!(message.contains("supports only"));
    }

    #[test]
    fn test_merge_hook_metadata_namespace_merges_multiple_hook_entries() {
        let mut accumulated_metadata = serde_json::Map::new();
        accumulated_metadata.insert("upstream".to_string(), serde_json::json!("preserved"));

        merge_hook_metadata_namespace(
            &mut accumulated_metadata,
            "env-guard",
            json_object(serde_json::json!({"risk_score": 0.72})),
        )
        .expect("merge env-guard metadata");

        merge_hook_metadata_namespace(
            &mut accumulated_metadata,
            "policy-gate",
            json_object(serde_json::json!({"status": "pass"})),
        )
        .expect("merge policy-gate metadata");

        assert_eq!(
            accumulated_metadata["upstream"],
            serde_json::json!("preserved")
        );
        assert_eq!(
            accumulated_metadata["hook_metadata"]["env-guard"]["risk_score"],
            serde_json::json!(0.72)
        );
        assert_eq!(
            accumulated_metadata["hook_metadata"]["policy-gate"]["status"],
            serde_json::json!("pass")
        );
    }

    #[test]
    fn test_merge_hook_metadata_namespace_rejects_non_object_namespace_value() {
        let mut accumulated_metadata = serde_json::Map::new();
        accumulated_metadata.insert(
            "hook_metadata".to_string(),
            serde_json::Value::String("invalid".to_string()),
        );

        let merge_result = merge_hook_metadata_namespace(
            &mut accumulated_metadata,
            "env-guard",
            json_object(serde_json::json!({"risk_score": 0.72})),
        );

        assert!(matches!(
            merge_result,
            Err(HookMutationParseError::InvalidSchema { message })
            if message.contains("must be a JSON object")
        ));
    }

    #[test]
    fn test_fail_if_blocking_loop_termination_outcomes_allows_non_blocking_dispositions() {
        let outcomes = vec![
            HookDispatchOutcome {
                phase_event: HookPhaseEvent::PreLoopComplete,
                hook_name: "warn-hook".to_string(),
                disposition: HookDisposition::Warn,
                suspend_mode: HookSuspendMode::WaitForResume,
                failure: Some(HookDispatchFailure::HookRunFailed {
                    exit_code: Some(9),
                    timed_out: false,
                }),

                mutation_parse_outcome: HookMutationParseOutcome::Disabled,
            },
            HookDispatchOutcome {
                phase_event: HookPhaseEvent::PostLoopError,
                hook_name: "pass-hook".to_string(),
                disposition: HookDisposition::Pass,
                suspend_mode: HookSuspendMode::WaitForResume,
                failure: None,

                mutation_parse_outcome: HookMutationParseOutcome::Disabled,
            },
        ];

        assert!(fail_if_blocking(&outcomes).is_ok());
    }

    #[test]
    fn test_fail_if_blocking_loop_termination_outcomes_surfaces_failure_context() {
        let blocked_timeout_outcomes = vec![HookDispatchOutcome {
            phase_event: HookPhaseEvent::PostLoopError,
            hook_name: "block-timeout-hook".to_string(),
            disposition: HookDisposition::Block,
            suspend_mode: HookSuspendMode::WaitForResume,
            failure: Some(HookDispatchFailure::HookRunFailed {
                exit_code: None,
                timed_out: true,
            }),

            mutation_parse_outcome: HookMutationParseOutcome::Disabled,
        }];

        let blocked_timeout_error = fail_if_blocking(&blocked_timeout_outcomes)
            .expect_err("block disposition should fail loop termination boundary");
        let blocked_timeout_message = blocked_timeout_error.to_string();
        assert!(blocked_timeout_message.contains("block-timeout-hook"));
        assert!(blocked_timeout_message.contains("post.loop.error"));
        assert!(blocked_timeout_message.contains("hook timed out"));

        let blocked_exec_outcomes = vec![HookDispatchOutcome {
            phase_event: HookPhaseEvent::PreLoopComplete,
            hook_name: "block-exec-hook".to_string(),
            disposition: HookDisposition::Block,
            suspend_mode: HookSuspendMode::WaitForResume,
            failure: Some(HookDispatchFailure::HookExecutionError {
                message: "spawn failed".to_string(),
            }),

            mutation_parse_outcome: HookMutationParseOutcome::Disabled,
        }];

        let blocked_exec_error = fail_if_blocking(&blocked_exec_outcomes)
            .expect_err("block disposition should fail loop termination boundary");
        let blocked_exec_message = blocked_exec_error.to_string();
        assert!(blocked_exec_message.contains("block-exec-hook"));
        assert!(blocked_exec_message.contains("pre.loop.complete"));
        assert!(blocked_exec_message.contains("hook execution failed: spawn failed"));
    }

    #[test]
    fn test_wait_for_resume_if_suspended_is_noop_without_suspend_dispositions() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let suspend_state_store = SuspendStateStore::new(temp_dir.path());

        let outcomes = vec![HookDispatchOutcome {
            phase_event: HookPhaseEvent::PreLoopStart,
            hook_name: "warn-hook".to_string(),
            disposition: HookDisposition::Warn,
            suspend_mode: HookSuspendMode::WaitForResume,
            failure: Some(HookDispatchFailure::HookRunFailed {
                exit_code: Some(7),
                timed_out: false,
            }),

            mutation_parse_outcome: HookMutationParseOutcome::Disabled,
        }];

        let wait_result = block_on_test_future(wait_for_resume_if_suspended(
            &outcomes,
            "loop-test",
            &suspend_state_store,
        ))
        .expect("wait helper should succeed");

        assert_eq!(wait_result, None);
        assert!(!suspend_state_store.suspend_state_path().exists());
        assert!(!suspend_state_store.resume_requested_path().exists());
    }

    #[test]
    fn test_wait_for_resume_if_suspended_resumes_and_clears_suspend_artifacts() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let suspend_state_store = SuspendStateStore::new(temp_dir.path());
        suspend_state_store
            .write_resume_requested()
            .expect("write resume signal");

        let outcomes = vec![suspend_outcome(
            HookPhaseEvent::PreLoopStart,
            "suspend-hook",
        )];

        let wait_result = block_on_test_future(wait_for_resume_if_suspended(
            &outcomes,
            "loop-test",
            &suspend_state_store,
        ))
        .expect("wait helper should succeed");

        assert_eq!(wait_result, None);
        assert!(!suspend_state_store.suspend_state_path().exists());
        assert!(!suspend_state_store.resume_requested_path().exists());
    }

    #[test]
    fn test_wait_for_resume_if_suspended_prioritizes_stop_over_resume() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let suspend_state_store = SuspendStateStore::new(temp_dir.path());

        std::fs::create_dir_all(temp_dir.path().join(".ralph")).expect("create .ralph");
        std::fs::write(temp_dir.path().join(".ralph/stop-requested"), "")
            .expect("write stop signal");
        suspend_state_store
            .write_resume_requested()
            .expect("write resume signal");

        let outcomes = vec![suspend_outcome(
            HookPhaseEvent::PreIterationStart,
            "suspend-hook",
        )];

        let wait_result = block_on_test_future(wait_for_resume_if_suspended(
            &outcomes,
            "loop-test",
            &suspend_state_store,
        ))
        .expect("wait helper should succeed");

        assert_eq!(wait_result, Some(TerminationReason::Stopped));
        assert!(!temp_dir.path().join(".ralph/stop-requested").exists());
        assert!(!suspend_state_store.suspend_state_path().exists());
        assert!(!suspend_state_store.resume_requested_path().exists());
    }

    #[test]
    fn test_wait_for_resume_if_suspended_prioritizes_restart_over_resume() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let suspend_state_store = SuspendStateStore::new(temp_dir.path());

        std::fs::create_dir_all(temp_dir.path().join(".ralph")).expect("create .ralph");
        std::fs::write(temp_dir.path().join(".ralph/restart-requested"), "")
            .expect("write restart signal");
        suspend_state_store
            .write_resume_requested()
            .expect("write resume signal");

        let outcomes = vec![suspend_outcome(
            HookPhaseEvent::PostIterationStart,
            "suspend-hook",
        )];

        let wait_result = block_on_test_future(wait_for_resume_if_suspended(
            &outcomes,
            "loop-test",
            &suspend_state_store,
        ))
        .expect("wait helper should succeed");

        assert_eq!(wait_result, Some(TerminationReason::RestartRequested));
        assert!(temp_dir.path().join(".ralph/restart-requested").exists());
        assert!(!suspend_state_store.suspend_state_path().exists());
        assert!(!suspend_state_store.resume_requested_path().exists());
    }

    #[test]
    fn test_convert_termination_type_in_both_modes() {
        use TerminationReason::{Interrupted, Stopped};
        use ralph_adapters::TerminationType::{
            ForceKill, IdleTimeout, Natural, UserInterrupt, WallTimeout,
        };

        for (termination, interactive, autonomous) in [
            (Natural, None, None),
            (WallTimeout, None, None),
            (IdleTimeout, None, Some(Stopped)),
            (UserInterrupt, Some(Interrupted), Some(Interrupted)),
            (ForceKill, Some(Interrupted), Some(Interrupted)),
        ] {
            for (mode, expected) in [(true, interactive), (false, autonomous)] {
                assert_eq!(
                    convert_termination_type(termination.clone(), mode),
                    expected,
                    "{termination:?}, interactive={mode}"
                );
            }
        }
    }

    #[test]
    fn test_sequential_and_wave_timeout_share_r13_chain() {
        let yaml = r"
adapters:
  default:
    timeout: 420
  claude:
    timeout: 900
";
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();

        for (hat_timeout, backend, interactive, expected_secs) in [
            (Some(45), "claude", false, Some(45)),
            (None, "claude", false, Some(900)),
            (None, "pi", false, Some(420)),
            (Some(30), "claude", true, Some(30)),
            (None, "claude", true, None),
        ] {
            let shared_secs = config.per_worker_timeout_secs(hat_timeout, backend);
            assert_eq!(
                sequential_wall_limit(shared_secs, interactive, hat_timeout),
                expected_secs.map(Duration::from_secs),
                "hat_timeout={hat_timeout:?} backend={backend} interactive={interactive}"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_execute_pty_temp_executor_enforces_wall_limit_on_active_output() {
        let backend = CliBackend {
            command: "sh".to_string(),
            args: vec!["-c".to_string()],
            prompt_mode: ralph_adapters::PromptMode::Arg,
            prompt_flag: None,
            output_format: BackendOutputFormat::Text,
            env_vars: vec![],
        };
        let config = RalphConfig::default();
        let (_tx, rx) = tokio::sync::watch::channel(false);
        let prompt = "i=0; while [ $i -lt 50 ]; do echo tick $i; sleep 0.1; i=$((i+1)); done";

        let outcome = execute_pty(
            None,
            &backend,
            &config,
            prompt,
            false,
            Some(Duration::from_millis(250)),
            rx,
            Verbosity::Quiet,
            None,
            None,
            1,
            "worker",
            "custom",
        )
        .await
        .unwrap();

        assert!(outcome.timed_out);
        assert!(!outcome.success);
        assert!(outcome.output.is_empty());
        assert_eq!(outcome.termination, None);
    }

    #[test]
    fn test_detect_solo_output_completion_requires_hatless_mode() {
        let registry = HatRegistry::new();
        assert!(detect_solo_output_completion(
            &registry,
            "done\nLOOP_COMPLETE\n",
            "LOOP_COMPLETE"
        ));

        let yaml = r#"
hats:
  builder:
    name: "Builder"
    triggers: ["build.start"]
    publishes: ["build.done"]
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        let registry = HatRegistry::from_config(&config);
        assert!(
            !detect_solo_output_completion(&registry, "done\nLOOP_COMPLETE\n", "LOOP_COMPLETE"),
            "text completion should not terminate multi-hat workflows"
        );
    }

    #[test]
    fn test_detect_solo_output_completion_requires_final_non_empty_line() {
        let registry = HatRegistry::new();
        assert!(!detect_solo_output_completion(
            &registry,
            "LOOP_COMPLETE\nMore text after\n",
            "LOOP_COMPLETE"
        ));
        assert!(!detect_solo_output_completion(
            &registry,
            "I think LOOP_COMPLETE but not really",
            "LOOP_COMPLETE"
        ));
    }

    #[test]
    fn test_normalize_cli_output_for_parsing_extracts_claude_text_blocks() {
        let raw = concat!(
            "{\"type\":\"system\",\"session_id\":\"abc\",\"model\":\"claude-opus-4-6\",\"tools\":[]}\n",
            "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"First line\"}]}}\n",
            "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"tool_use\",\"id\":\"tool_1\",\"name\":\"Bash\",\"input\":{\"command\":\"pytest\"}}]}}\n",
            "{\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"tool_1\",\"content\":\"ok\"}]}}\n",
            "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"LOOP_COMPLETE\"}]}}\n",
            "{\"type\":\"result\",\"duration_ms\":1,\"total_cost_usd\":0.0,\"num_turns\":1,\"is_error\":false}\n"
        );

        assert_eq!(
            normalize_cli_output_for_parsing(BackendOutputFormat::StreamJson, raw),
            "First line\nLOOP_COMPLETE\n"
        );
    }

    #[test]
    fn test_normalize_cli_output_for_parsing_extracts_copilot_stream_text() {
        let raw = concat!(
            "{\"type\":\"assistant.turn_start\",\"data\":{\"turnId\":\"0\"}}\n",
            "{\"type\":\"assistant.message\",\"data\":{\"content\":\"First line\"}}\n",
            "{\"type\":\"assistant.message\",\"data\":{\"content\":\"LOOP_COMPLETE\"}}\n",
            "{\"type\":\"result\",\"exitCode\":0}\n"
        );

        assert_eq!(
            normalize_cli_output_for_parsing(BackendOutputFormat::CopilotStreamJson, raw),
            "First line\nLOOP_COMPLETE\n"
        );
    }

    #[test]
    fn test_normalize_cli_output_for_parsing_extracts_agy_text() {
        let raw = concat!(
            "{\"event\":\"init\",\"conversation_id\":\"c1\"}\n",
            "{\"event\":\"step_update\",\"step_update\":{\"step_type\":\"agent_response\",\"text_delta\":\"First line\\n\"}}\n",
            "{\"event\":\"step_update\",\"step_update\":{\"step_type\":\"agent_response\",\"text_delta\":\"LOOP_COMPLETE\\n\"}}\n",
            "{\"event\":\"result\",\"result\":{\"status\":\"SUCCESS\",\"response\":\"First line\\nLOOP_COMPLETE\\n\"}}\n"
        );

        assert_eq!(
            normalize_cli_output_for_parsing(BackendOutputFormat::AgyStreamJson, raw),
            "First line\nLOOP_COMPLETE\n"
        );
    }

    #[test]
    fn test_wave_worker_execution_mode_supports_all_backend_formats() {
        assert_eq!(
            wave_worker_execution_mode(BackendOutputFormat::Text),
            WaveWorkerExecutionMode::Pty
        );
        assert_eq!(
            wave_worker_execution_mode(BackendOutputFormat::StreamJson),
            WaveWorkerExecutionMode::Pty
        );
        assert_eq!(
            wave_worker_execution_mode(BackendOutputFormat::PiStreamJson),
            WaveWorkerExecutionMode::Pty
        );
        assert_eq!(
            wave_worker_execution_mode(BackendOutputFormat::OmpStreamJson),
            WaveWorkerExecutionMode::Pty
        );
        assert_eq!(
            wave_worker_execution_mode(BackendOutputFormat::CopilotStreamJson),
            WaveWorkerExecutionMode::Pty
        );
        assert_eq!(
            wave_worker_execution_mode(BackendOutputFormat::AgyStreamJson),
            WaveWorkerExecutionMode::Pty
        );
        assert_eq!(
            wave_worker_execution_mode(BackendOutputFormat::Acp),
            WaveWorkerExecutionMode::Acp
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_wave_worker_execution_mode_matches_supported_named_backend_roster() {
        for (name, expected_output_format, expected_mode, marker_id) in [
            (
                "claude",
                BackendOutputFormat::StreamJson,
                WaveWorkerExecutionMode::Pty,
                "execution-mode:named:claude",
            ),
            (
                "pi",
                BackendOutputFormat::PiStreamJson,
                WaveWorkerExecutionMode::Pty,
                "execution-mode:named:pi",
            ),
            (
                "omp",
                BackendOutputFormat::OmpStreamJson,
                WaveWorkerExecutionMode::Pty,
                "execution-mode:named:omp",
            ),
            (
                "kiro-acp",
                BackendOutputFormat::Acp,
                WaveWorkerExecutionMode::Acp,
                "execution-mode:named:kiro-acp",
            ),
            (
                "kiro",
                BackendOutputFormat::Text,
                WaveWorkerExecutionMode::Pty,
                "execution-mode:named:kiro",
            ),
            (
                "agy",
                BackendOutputFormat::AgyStreamJson,
                WaveWorkerExecutionMode::Pty,
                "execution-mode:named:agy",
            ),
            (
                "antigravity",
                BackendOutputFormat::AgyStreamJson,
                WaveWorkerExecutionMode::Pty,
                "execution-mode:named:antigravity",
            ),
            (
                "gemini",
                BackendOutputFormat::Text,
                WaveWorkerExecutionMode::Pty,
                "execution-mode:named:gemini",
            ),
            (
                "codex",
                BackendOutputFormat::Text,
                WaveWorkerExecutionMode::Pty,
                "execution-mode:named:codex",
            ),
            (
                "amp",
                BackendOutputFormat::Text,
                WaveWorkerExecutionMode::Pty,
                "execution-mode:named:amp",
            ),
            (
                "copilot",
                BackendOutputFormat::CopilotStreamJson,
                WaveWorkerExecutionMode::Pty,
                "execution-mode:named:copilot",
            ),
            (
                "opencode",
                BackendOutputFormat::OpenCodeStreamJson,
                WaveWorkerExecutionMode::Pty,
                "execution-mode:named:opencode",
            ),
            (
                "roo",
                BackendOutputFormat::Text,
                WaveWorkerExecutionMode::Pty,
                "execution-mode:named:roo",
            ),
        ] {
            let backend = CliBackend::from_name(name).expect("supported named backend");
            assert_eq!(
                backend.output_format, expected_output_format,
                "unexpected output format for {name}"
            );
            assert_eq!(
                wave_worker_execution_mode(backend.output_format),
                expected_mode,
                "unexpected wave worker execution mode for {name}"
            );
            emit_wave_validation_marker(marker_id, &["backend"]);
        }
    }

    #[cfg(unix)]
    #[test]
    fn test_wave_worker_execution_mode_matches_supported_hat_backend_families() {
        for (hat_backend, expected_output_format, expected_mode, marker_id) in [
            (
                ralph_core::HatBackend::Named("claude".to_string()),
                BackendOutputFormat::StreamJson,
                WaveWorkerExecutionMode::Pty,
                "execution-mode:hat:named-claude",
            ),
            (
                ralph_core::HatBackend::NamedWithArgs {
                    backend_type: "opencode".to_string(),
                    args: vec!["--from-hat-backend".to_string()],
                },
                BackendOutputFormat::OpenCodeStreamJson,
                WaveWorkerExecutionMode::Pty,
                "execution-mode:hat:named-with-args",
            ),
            (
                ralph_core::HatBackend::KiroAgent {
                    backend_type: "kiro".to_string(),
                    agent: "reviewer-agent".to_string(),
                    args: vec!["--kiro-extra".to_string()],
                },
                BackendOutputFormat::Text,
                WaveWorkerExecutionMode::Pty,
                "execution-mode:hat:kiro-agent",
            ),
            (
                ralph_core::HatBackend::KiroAgent {
                    backend_type: "kiro-acp".to_string(),
                    agent: "reviewer-agent".to_string(),
                    args: vec!["--unused-extra".to_string()],
                },
                BackendOutputFormat::Acp,
                WaveWorkerExecutionMode::Acp,
                "execution-mode:hat:kiro-acp-agent",
            ),
            (
                ralph_core::HatBackend::Custom {
                    command: "/tmp/custom-wave-worker".to_string(),
                    args: vec!["--from-custom-backend".to_string()],
                },
                BackendOutputFormat::Text,
                WaveWorkerExecutionMode::Pty,
                "execution-mode:hat:custom",
            ),
        ] {
            let backend =
                CliBackend::from_hat_backend(&hat_backend).expect("supported hat backend");
            assert_eq!(
                backend.output_format, expected_output_format,
                "unexpected output format for {hat_backend:?}"
            );
            assert_eq!(
                wave_worker_execution_mode(backend.output_format),
                expected_mode,
                "unexpected wave worker execution mode for {hat_backend:?}"
            );
            emit_wave_validation_marker(marker_id, &["backend"]);
        }
    }

    #[test]
    fn test_extract_readable_delta_handles_pi_stream_events() {
        let text_delta = extract_readable_delta(
            "{\"type\":\"message_update\",\"assistantMessageEvent\":{\"type\":\"text_delta\",\"contentIndex\":0,\"delta\":\"Hello from Pi\"}}",
            BackendOutputFormat::PiStreamJson,
        );
        assert_eq!(text_delta.as_deref(), Some("Hello from Pi"));

        let tool_delta = extract_readable_delta(
            "{\"type\":\"tool_execution_start\",\"toolCallId\":\"toolu_1\",\"toolName\":\"bash\",\"args\":{\"command\":\"echo hi\"}}",
            BackendOutputFormat::PiStreamJson,
        )
        .expect("pi tool start delta");
        assert!(tool_delta.contains("⚙ bash"));
        assert!(tool_delta.contains("echo hi"));

        let result_delta = extract_readable_delta(
            "{\"type\":\"tool_execution_end\",\"toolCallId\":\"toolu_1\",\"toolName\":\"bash\",\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"hi\\n\"}]},\"isError\":false}",
            BackendOutputFormat::PiStreamJson,
        );
        assert_eq!(result_delta.as_deref(), Some("→ hi\n\n"));
    }

    #[test]
    fn test_extract_readable_delta_handles_omp_stream_events() {
        // OMP shares the Pi-family arm of extract_readable_delta (OmpStreamJson
        // routes to the same processor). Verifies the widened match covers OMP.
        let text_delta = extract_readable_delta(
            "{\"type\":\"message_update\",\"assistantMessageEvent\":{\"type\":\"text_delta\",\"contentIndex\":0,\"delta\":\"Hello from OMP\"}}",
            BackendOutputFormat::OmpStreamJson,
        );
        assert_eq!(text_delta.as_deref(), Some("Hello from OMP"));

        // isError omitted (OMP-optional → default false) → success result shape.
        let result_delta = extract_readable_delta(
            "{\"type\":\"tool_execution_end\",\"toolCallId\":\"toolu_1\",\"toolName\":\"bash\",\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"omp\\n\"}]}}",
            BackendOutputFormat::OmpStreamJson,
        );
        assert_eq!(result_delta.as_deref(), Some("→ omp\n\n"));

        // agent_end is not modeled (Other) → no readable delta.
        assert_eq!(
            extract_readable_delta(
                "{\"type\":\"agent_end\"}",
                BackendOutputFormat::OmpStreamJson
            ),
            None
        );
    }

    #[test]
    fn test_omp_global_backend_routes_through_loop_runner() {
        // The global `cli.backend: omp` config resolves through the loop's
        // backend-construction path to an OmpStreamJson backend with the exact
        // autonomous argv, and the loop's OMP routing (wave execution mode +
        // readable-delta extraction) selects the shared Pi-family processor.
        let config = ralph_core::CliConfig {
            backend: "omp".to_string(),
            ..Default::default()
        };
        let backend = CliBackend::from_config(&config).expect("omp resolves from config");
        assert_eq!(backend.command, "omp");
        assert_eq!(backend.output_format, BackendOutputFormat::OmpStreamJson);

        let (_cmd, args, stdin, _temp) = backend.build_command("do work", false);
        assert!(stdin.is_none());
        // Autonomous prefix in order, positional prompt last.
        assert_eq!(
            &args[..5],
            &["-p", "--mode", "json", "--no-session", "--auto-approve"]
        );
        assert_eq!(args.last(), Some(&"do work".to_string()));

        // OMP routes through the loop's PTY wave path and the Pi-family delta arm.
        assert_eq!(
            wave_worker_execution_mode(BackendOutputFormat::OmpStreamJson),
            WaveWorkerExecutionMode::Pty
        );
        let delta = extract_readable_delta(
            "{\"type\":\"message_update\",\"assistantMessageEvent\":{\"type\":\"text_delta\",\"delta\":\"ok\"}}",
            BackendOutputFormat::OmpStreamJson,
        );
        assert_eq!(delta.as_deref(), Some("ok"));
    }

    #[cfg(unix)]
    fn make_test_wave(publishes: Vec<String>) -> ralph_core::DetectedWave {
        make_test_wave_with_timeout(publishes, 30)
    }

    /// Per-worker timeout for a test wave: the hat-config floor (`hat.timeout`,
    /// else 300s). Test waves carry no adapter overrides, so this equals the full
    /// R13 chain that production resolves through `RalphConfig::per_worker_timeout_secs`.
    #[cfg(unix)]
    fn wave_per_worker_secs(wave: &ralph_core::DetectedWave) -> u64 {
        wave.hat_config.timeout.map(u64::from).unwrap_or(300)
    }

    #[cfg(unix)]
    fn make_test_wave_with_timeout(
        publishes: Vec<String>,
        timeout_secs: u32,
    ) -> ralph_core::DetectedWave {
        make_test_wave_with_payloads(publishes, timeout_secs, &["ROLE: Validate this backend"])
    }

    /// Each payload gets one worker. Using multiple entries exercises wave
    /// aggregation (N results merged into one `CompletedWave`).
    #[cfg(unix)]
    fn make_test_wave_with_payloads(
        publishes: Vec<String>,
        timeout_secs: u32,
        payloads: &[&str],
    ) -> ralph_core::DetectedWave {
        let total = payloads.len() as u32;
        let events = payloads
            .iter()
            .enumerate()
            .map(|(i, payload)| ralph_core::Event {
                topic: "review.perspective".to_string(),
                payload: Some(payload.to_string()),
                ts: "2026-01-01T00:00:00Z".to_string(),
                wave_id: Some("w-test".to_string()),
                wave_index: Some(i as u32),
                wave_total: Some(total),
            })
            .collect();
        ralph_core::DetectedWave {
            wave_id: "w-test".to_string(),
            target_hat: "reviewer".into(),
            hat_config: ralph_core::HatConfig {
                name: "Reviewer".to_string(),
                description: Some("Wave worker test".to_string()),
                triggers: vec!["review.perspective".to_string()],
                publishes,
                instructions: "Emit review.done when finished.".to_string(),
                extra_instructions: vec![],
                backend: None,
                backend_args: None,
                effort: None,
                model: None,
                default_publishes: None,
                max_activations: None,
                disallowed_tools: vec![],
                timeout: Some(timeout_secs),
                concurrency: 1,
                max_in_flight: None,
                token_budget: None,
                wall_budget_secs: None,
                scale: None,
                isolation: ralph_core::IsolationMode::default(),
                requires_seen: vec![],
                aggregate: None,
                scratchpad: None,
                run: None,
            },
            events,
            total,
        }
    }

    #[cfg(unix)]
    fn prepend_backend_path(backend: &mut CliBackend, bin_dir: &Path) {
        let existing_path = std::env::var("PATH").unwrap_or_default();
        let path_value = if existing_path.is_empty() {
            bin_dir.display().to_string()
        } else {
            format!("{}:{}", bin_dir.display(), existing_path)
        };
        backend.env_vars.push(("PATH".to_string(), path_value));
    }

    #[cfg(unix)]
    fn fake_named_backend(root: &Path, name: &str, body: &str) -> CliBackend {
        let bin_dir = root.join("bin");
        std::fs::create_dir_all(&bin_dir).expect("bin dir");
        let mut backend = CliBackend::from_name(name).expect("named backend");
        let executable = Path::new(&backend.command)
            .file_name()
            .and_then(|file| file.to_str())
            .unwrap_or(&backend.command);
        write_fake_executable(&bin_dir, executable, body);
        prepend_backend_path(&mut backend, &bin_dir);
        backend
    }

    #[cfg(unix)]
    async fn execute_test_wave(
        root: &Path,
        wave: &ralph_core::DetectedWave,
        backend: &CliBackend,
    ) -> ralph_core::CompletedWave {
        execute_wave(
            wave,
            backend,
            &ralph_core::CliConfig::default(),
            wave_per_worker_secs(wave),
            None,
            &root.join("events.jsonl"),
            false,
            false,
            None,
            None,
        )
        .await
        .expect("wave execution")
    }

    #[cfg(unix)]
    async fn run_wave_for_backend(
        output_format: BackendOutputFormat,
        body: &str,
    ) -> ralph_core::CompletedWave {
        run_wave_for_backend_with_timeout(output_format, body, 30).await
    }

    #[cfg(unix)]
    async fn run_wave_for_backend_with_timeout(
        output_format: BackendOutputFormat,
        body: &str,
        timeout_secs: u32,
    ) -> ralph_core::CompletedWave {
        run_wave_for_backend_with_test_env(output_format, body, timeout_secs, vec![]).await
    }

    #[cfg(unix)]
    async fn run_wave_for_backend_with_test_env(
        output_format: BackendOutputFormat,
        body: &str,
        timeout_secs: u32,
        env_vars: Vec<(&str, &str)>,
    ) -> ralph_core::CompletedWave {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let bin_dir = temp_dir.path().join("bin");
        std::fs::create_dir_all(&bin_dir).expect("bin dir");
        let worker_path = write_fake_executable(&bin_dir, "wave-worker", body);

        let backend = CliBackend {
            command: worker_path.display().to_string(),
            args: vec![],
            prompt_mode: ralph_adapters::PromptMode::Arg,
            prompt_flag: None,
            output_format,
            env_vars: env_vars
                .into_iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect(),
        };

        let wave = make_test_wave_with_timeout(vec!["review.done".to_string()], timeout_secs);
        execute_test_wave(temp_dir.path(), &wave, &backend).await
    }

    #[cfg(unix)]
    async fn run_wave_for_named_backend(name: &str, body: &str) -> ralph_core::CompletedWave {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let backend = fake_named_backend(temp_dir.path(), name, body);
        let wave = make_test_wave(vec!["review.done".to_string()]);
        execute_test_wave(temp_dir.path(), &wave, &backend).await
    }

    #[cfg(unix)]
    #[derive(Debug, serde::Deserialize)]
    struct CapturedWaveInvocation {
        args: Vec<String>,
        env: std::collections::BTreeMap<String, String>,
        prompt: String,
    }

    #[cfg(unix)]
    fn read_wave_capture<T: serde::de::DeserializeOwned>(root: &Path, kind: &str) -> T {
        let path = root.join("wave-w-test-0.jsonl.capture");
        let data = std::fs::read_to_string(path)
            .unwrap_or_else(|error| panic!("read captured {kind}: {error:?}"));
        serde_json::from_str(&data)
            .unwrap_or_else(|error| panic!("parse captured {kind}: {error:?}"))
    }

    #[cfg(unix)]
    async fn run_wave_for_named_backend_with_capture(
        name: &str,
        payload: &str,
    ) -> (ralph_core::CompletedWave, CapturedWaveInvocation) {
        run_wave_for_named_backend_with_capture_and_task_payload(
            name,
            payload,
            "ROLE: Validate this backend",
        )
        .await
    }

    #[cfg(unix)]
    async fn run_wave_for_named_backend_with_capture_and_task_payload(
        name: &str,
        payload: &str,
        task_payload: &str,
    ) -> (ralph_core::CompletedWave, CapturedWaveInvocation) {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let backend = fake_named_backend(
            temp_dir.path(),
            name,
            &invocation_capture_backend_body(payload),
        );
        let wave =
            make_test_wave_with_payloads(vec!["review.done".to_string()], 30, &[task_payload]);
        let completed = execute_test_wave(temp_dir.path(), &wave, &backend).await;
        (completed, read_wave_capture(temp_dir.path(), "invocation"))
    }

    #[cfg(unix)]
    fn missing_global_wave_backend() -> CliBackend {
        let mut backend = CliBackend {
            command: "/definitely/missing-wave-worker".to_string(),
            args: vec![],
            prompt_mode: ralph_adapters::PromptMode::Arg,
            prompt_flag: None,
            output_format: BackendOutputFormat::Text,
            env_vars: vec![],
        };

        if let Some(bin_dir) = FAKE_PATH_BACKEND_BIN
            .lock()
            .expect("fake PATH backend bin lock")
            .clone()
        {
            prepend_backend_path(&mut backend, &bin_dir);
        }

        backend
    }

    #[cfg(unix)]
    async fn run_wave_for_hat_backend(
        hat_backend: ralph_core::HatBackend,
        backend_args: Option<Vec<String>>,
        global_backend: CliBackend,
    ) -> ralph_core::CompletedWave {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let mut wave = make_test_wave(vec!["review.done".to_string()]);
        wave.hat_config.backend = Some(hat_backend);
        wave.hat_config.backend_args = backend_args;

        execute_test_wave(temp_dir.path(), &wave, &global_backend).await
    }

    #[cfg(unix)]
    async fn run_wave_for_hat_backend_with_capture(
        hat_backend: ralph_core::HatBackend,
        backend_args: Option<Vec<String>>,
    ) -> (ralph_core::CompletedWave, CapturedWaveInvocation) {
        run_wave_for_hat_backend_with_capture_and_task_payload(
            hat_backend,
            backend_args,
            "ROLE: Validate this backend",
        )
        .await
    }

    #[cfg(unix)]
    async fn run_wave_for_hat_backend_with_capture_and_task_payload(
        hat_backend: ralph_core::HatBackend,
        backend_args: Option<Vec<String>>,
        task_payload: &str,
    ) -> (ralph_core::CompletedWave, CapturedWaveInvocation) {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let mut wave =
            make_test_wave_with_payloads(vec!["review.done".to_string()], 30, &[task_payload]);
        wave.hat_config.backend = Some(hat_backend);
        wave.hat_config.backend_args = backend_args;

        let completed =
            execute_test_wave(temp_dir.path(), &wave, &missing_global_wave_backend()).await;
        (completed, read_wave_capture(temp_dir.path(), "invocation"))
    }

    #[cfg(unix)]
    #[derive(Debug, serde::Deserialize)]
    struct CapturedAcpWaveInvocation {
        command: String,
        args: Vec<String>,
        env: std::collections::BTreeMap<String, String>,
        prompt: String,
    }

    #[cfg(unix)]
    async fn run_wave_for_named_acp_backend_with_capture(
        backend_args: Option<Vec<String>>,
        payload: &str,
    ) -> (ralph_core::CompletedWave, CapturedAcpWaveInvocation) {
        let _mock = install_mock_acp_executions(vec![MockAcpExecution::success(
            true,
            vec![make_worker_event("review.done", payload)],
        )]);
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let mut wave = make_test_wave(vec!["review.done".to_string()]);
        wave.hat_config.backend_args = backend_args;
        let backend = CliBackend::from_name("kiro-acp").expect("named ACP backend");

        let completed = execute_test_wave(temp_dir.path(), &wave, &backend).await;
        (
            completed,
            read_wave_capture(temp_dir.path(), "ACP invocation"),
        )
    }

    #[cfg(unix)]
    async fn run_wave_for_hat_backend_with_acp_capture(
        hat_backend: ralph_core::HatBackend,
        backend_args: Option<Vec<String>>,
        payload: &str,
    ) -> (ralph_core::CompletedWave, CapturedAcpWaveInvocation) {
        run_wave_for_hat_backend_with_acp_capture_and_task_payload(
            hat_backend,
            backend_args,
            payload,
            "ROLE: Validate this backend",
        )
        .await
    }

    #[cfg(unix)]
    async fn run_wave_for_hat_backend_with_acp_capture_and_task_payload(
        hat_backend: ralph_core::HatBackend,
        backend_args: Option<Vec<String>>,
        payload: &str,
        task_payload: &str,
    ) -> (ralph_core::CompletedWave, CapturedAcpWaveInvocation) {
        let _mock = install_mock_acp_executions(vec![MockAcpExecution::success(
            true,
            vec![make_worker_event("review.done", payload)],
        )]);
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let mut wave =
            make_test_wave_with_payloads(vec!["review.done".to_string()], 30, &[task_payload]);
        wave.hat_config.backend = Some(hat_backend);
        wave.hat_config.backend_args = backend_args;

        let completed =
            execute_test_wave(temp_dir.path(), &wave, &missing_global_wave_backend()).await;
        (
            completed,
            read_wave_capture(temp_dir.path(), "ACP invocation"),
        )
    }

    #[cfg(unix)]
    fn make_worker_event(topic: &str, payload: &str) -> ralph_core::Event {
        ralph_core::Event {
            topic: topic.to_string(),
            payload: Some(payload.to_string()),
            ts: "2026-01-01T00:00:00Z".to_string(),
            wave_id: None,
            wave_index: None,
            wave_total: None,
        }
    }

    #[cfg(unix)]
    fn text_backend_body(payload: &str) -> String {
        format!(
            r#"printf 'plain text from worker\n'
cat <<'EOF' > "$RALPH_EVENTS_FILE"
{{"topic":"review.done","payload":"{payload}","ts":"2026-01-01T00:00:00Z"}}
EOF"#,
        )
    }

    #[cfg(unix)]
    fn claude_backend_body(payload: &str) -> String {
        format!(
            r#"printf '%s\n' \
'{{"type":"assistant","message":{{"content":[{{"type":"text","text":"hello from named claude"}}]}}}}' \
'{{"type":"result","duration_ms":1,"total_cost_usd":0.0,"num_turns":1,"is_error":false}}'
cat <<'EOF' > "$RALPH_EVENTS_FILE"
{{"topic":"review.done","payload":"{payload}","ts":"2026-01-01T00:00:00Z"}}
EOF"#,
        )
    }

    #[cfg(unix)]
    fn pi_backend_body(payload: &str) -> String {
        format!(
            r#"printf '%s\n' \
'{{"type":"message_update","assistantMessageEvent":{{"type":"text_delta","contentIndex":0,"delta":"hello from named pi"}}}}' \
'{{"type":"tool_execution_start","toolCallId":"toolu_1","toolName":"bash","args":{{"command":"echo hi"}}}}' \
'{{"type":"tool_execution_end","toolCallId":"toolu_1","toolName":"bash","result":{{"content":[{{"type":"text","text":"hi\n"}}]}},"isError":false}}'
cat <<'EOF' > "$RALPH_EVENTS_FILE"
{{"topic":"review.done","payload":"{payload}","ts":"2026-01-01T00:00:00Z"}}
EOF"#,
        )
    }

    #[cfg(unix)]
    fn omp_backend_body(payload: &str) -> String {
        // OMP shares the Pi-family NDJSON stream. Distinguishing details exercised
        // here: `isError` is OMITTED on the tool end (OMP-optional → default
        // false) and an `agent_end` record is emitted (Ralph ignores it).
        format!(
            r#"printf '%s\n' \
'{{"type":"message_update","assistantMessageEvent":{{"type":"text_delta","contentIndex":0,"delta":"hello from named omp"}}}}' \
'{{"type":"tool_execution_start","toolCallId":"toolu_1","toolName":"bash","args":{{"command":"echo omp"}}}}' \
'{{"type":"tool_execution_end","toolCallId":"toolu_1","toolName":"bash","result":{{"content":[{{"type":"text","text":"omp\n"}}]}}}}' \
'{{"type":"turn_end","message":{{"content":[],"usage":{{"input":1,"output":1,"cacheRead":0,"cacheWrite":0,"cost":{{"total":0.0}}}}}}}}' \
'{{"type":"agent_end"}}'
cat <<'EOF' > "$RALPH_EVENTS_FILE"
{{"topic":"review.done","payload":"{payload}","ts":"2026-01-01T00:00:00Z"}}
EOF"#,
        )
    }

    #[cfg(unix)]
    fn agy_backend_body(payload: &str) -> String {
        format!(
            r#"printf '%s\n' \
'{{"event":"init","conversation_id":"c1"}}' \
'{{"event":"step_update","step_update":{{"step_type":"agent_response","text_delta":"hello from named agy"}}}}' \
'{{"event":"result","result":{{"status":"SUCCESS","response":"hello from named agy"}}}}'
cat <<'EOF' > "$RALPH_EVENTS_FILE"
{{"topic":"review.done","payload":"{payload}","ts":"2026-01-01T00:00:00Z"}}
EOF"#,
        )
    }

    #[cfg(unix)]
    fn invocation_capture_backend_body(payload: &str) -> String {
        format!(
            r#"python3 -c '
import json
import os
import pathlib
import select
import sys

args = sys.argv[1:]
prompt = ""
if "--prompt-file" in args:
    prompt_flag_index = args.index("--prompt-file")
    prompt = pathlib.Path(args[prompt_flag_index + 1]).read_text()
elif "--print" in args:
    chunks = []
    fd = sys.stdin.fileno()
    while True:
        ready, _, _ = select.select([fd], [], [], 0.1)
        if not ready:
            break
        chunk = os.read(fd, 4096)
        if not chunk:
            break
        chunks.append(chunk)
    prompt = b"".join(chunks).decode()
elif args:
    prompt = args[-1]
    temp_file_prefix = "Please read and execute the task in "
    if prompt.startswith(temp_file_prefix):
        prompt = pathlib.Path(prompt[len(temp_file_prefix):]).read_text()

pathlib.Path(os.environ["RALPH_EVENTS_FILE"] + ".capture").write_text(json.dumps({{
    "args": args,
    "env": {{
        "RALPH_WAVE_WORKER": os.environ.get("RALPH_WAVE_WORKER", ""),
        "RALPH_WAVE_ID": os.environ.get("RALPH_WAVE_ID", ""),
        "RALPH_WAVE_INDEX": os.environ.get("RALPH_WAVE_INDEX", ""),
        "RALPH_EVENTS_FILE": os.environ.get("RALPH_EVENTS_FILE", ""),
        "TERM": os.environ.get("TERM", ""),
        "NO_COLOR": os.environ.get("NO_COLOR", ""),
    }},
    "prompt": prompt,
}}))
' "$@"
cat <<'EOF' > "$RALPH_EVENTS_FILE"
{{"topic":"review.done","payload":"{payload}","ts":"2026-01-01T00:00:00Z"}}
EOF"#,
        )
    }

    #[cfg(unix)]
    #[derive(Clone, Copy)]
    enum PromptDeliveryExpectation {
        Flag(&'static str),
        Positional,
        Stdin,
        TempFileFlag(&'static str),
        TempFilePositional,
        PromptFile,
    }

    #[cfg(unix)]
    impl PromptDeliveryExpectation {
        // Large prompts are passed through a temporary file only for backends
        // that ordinarily take their prompts via argv.
        fn large(self) -> Self {
            match self {
                Self::Flag(flag) => Self::TempFileFlag(flag),
                Self::Positional => Self::TempFilePositional,
                other => other,
            }
        }
    }

    #[cfg(unix)]
    fn assert_captured_wave_prompt(prompt: &str) {
        assert!(
            prompt.contains("# Instructions"),
            "missing instructions: {prompt}"
        );
        assert!(
            prompt.contains("Emit review.done when finished."),
            "missing worker instructions: {prompt}"
        );
        assert!(
            prompt.contains("# Wave Context"),
            "missing wave context: {prompt}"
        );
        assert!(
            prompt.contains("worker **1/1**"),
            "missing worker index: {prompt}"
        );
        assert!(prompt.contains("w-test"), "missing wave id: {prompt}");
        assert!(
            prompt.contains("# Your Task"),
            "missing task section: {prompt}"
        );
        assert!(
            prompt.contains("ROLE: Validate this backend"),
            "missing task payload: {prompt}"
        );
        assert!(
            prompt.contains("ralph emit review.done"),
            "missing publishing guidance: {prompt}"
        );
        assert!(prompt.contains("DO NOT"), "missing constraints: {prompt}");
    }

    #[cfg(unix)]
    fn assert_captured_wave_env(
        env: &std::collections::BTreeMap<String, String>,
        expect_terminal_env: bool,
    ) {
        assert_eq!(env.get("RALPH_WAVE_WORKER").map(String::as_str), Some("1"));
        assert_eq!(env.get("RALPH_WAVE_ID").map(String::as_str), Some("w-test"));
        assert_eq!(env.get("RALPH_WAVE_INDEX").map(String::as_str), Some("0"));
        if expect_terminal_env {
            assert_eq!(env.get("TERM").map(String::as_str), Some("dumb"));
            assert_eq!(env.get("NO_COLOR").map(String::as_str), Some("1"));
        }
        assert!(
            env.get("RALPH_EVENTS_FILE")
                .is_some_and(|path| path.ends_with("wave-w-test-0.jsonl")),
            "missing wave events file env: {:?}",
            env
        );
    }

    #[cfg(unix)]
    fn assert_temp_file_prompt_instruction(instruction: &str, captured_prompt: &str) {
        let prefix = "Please read and execute the task in ";
        assert!(
            instruction.starts_with(prefix),
            "expected temp-file handoff instruction, got {instruction:?}"
        );
        let path = &instruction[prefix.len()..];
        assert!(
            !path.is_empty(),
            "missing temp-file path in {instruction:?}"
        );
        assert!(
            path.starts_with('/'),
            "expected absolute temp-file path, got {instruction:?}"
        );
        assert_ne!(
            captured_prompt, instruction,
            "captured prompt should contain temp-file contents, not the handoff instruction"
        );
    }

    #[cfg(unix)]
    fn assert_named_backend_invocation_contract(
        captured: &CapturedWaveInvocation,
        expected_prefix: &[&str],
        prompt_delivery: PromptDeliveryExpectation,
    ) {
        let args = captured.args.iter().map(String::as_str).collect::<Vec<_>>();

        assert_eq!(
            &args[..expected_prefix.len()],
            expected_prefix,
            "unexpected fixed args: {:?}",
            captured.args
        );

        match prompt_delivery {
            PromptDeliveryExpectation::Flag(flag) => {
                assert_eq!(
                    args.len(),
                    expected_prefix.len() + 2,
                    "unexpected arg count: {:?}",
                    captured.args
                );
                assert_eq!(args[expected_prefix.len()], flag, "missing prompt flag");
                assert_eq!(
                    captured.prompt,
                    args[expected_prefix.len() + 1],
                    "prompt arg should match captured prompt"
                );
            }
            PromptDeliveryExpectation::Positional => {
                assert_eq!(
                    args.len(),
                    expected_prefix.len() + 1,
                    "unexpected arg count: {:?}",
                    captured.args
                );
                assert_eq!(
                    captured.prompt,
                    args[expected_prefix.len()],
                    "positional prompt should match captured prompt"
                );
            }
            PromptDeliveryExpectation::Stdin => {
                assert_eq!(
                    args.len(),
                    expected_prefix.len(),
                    "unexpected arg count: {:?}",
                    captured.args
                );
                assert!(
                    !captured.prompt.is_empty(),
                    "stdin-delivered prompt should be captured"
                );
            }
            PromptDeliveryExpectation::TempFileFlag(flag) => {
                assert_eq!(
                    args.len(),
                    expected_prefix.len() + 2,
                    "unexpected arg count: {:?}",
                    captured.args
                );
                assert_eq!(args[expected_prefix.len()], flag, "missing prompt flag");
                assert_temp_file_prompt_instruction(
                    args[expected_prefix.len() + 1],
                    &captured.prompt,
                );
            }
            PromptDeliveryExpectation::TempFilePositional => {
                assert_eq!(
                    args.len(),
                    expected_prefix.len() + 1,
                    "unexpected arg count: {:?}",
                    captured.args
                );
                assert_temp_file_prompt_instruction(args[expected_prefix.len()], &captured.prompt);
            }
            PromptDeliveryExpectation::PromptFile => {
                assert_eq!(
                    args.len(),
                    expected_prefix.len() + 2,
                    "unexpected arg count: {:?}",
                    captured.args
                );
                assert_eq!(
                    args[expected_prefix.len()],
                    "--prompt-file",
                    "missing roo prompt file flag"
                );
                assert!(
                    !args[expected_prefix.len() + 1].is_empty(),
                    "missing roo prompt file path"
                );
                assert!(
                    args[expected_prefix.len() + 1].contains("tmp")
                        || args[expected_prefix.len() + 1].contains("Temp"),
                    "expected temp prompt file path, got {:?}",
                    captured.args
                );
            }
        }

        assert_captured_wave_prompt(&captured.prompt);
        assert_captured_wave_env(&captured.env, true);
    }

    #[cfg(unix)]
    fn assert_acp_invocation_contract(
        captured: &CapturedAcpWaveInvocation,
        expected_args: &[&str],
    ) {
        assert_eq!(captured.command, "kiro-cli");
        assert_eq!(
            captured.args.iter().map(String::as_str).collect::<Vec<_>>(),
            expected_args,
            "unexpected ACP args: {:?}",
            captured.args
        );
        assert_captured_wave_prompt(&captured.prompt);
        assert_captured_wave_env(&captured.env, false);
    }

    #[cfg(unix)]
    fn body_with_post_event_sleep(body: String) -> String {
        format!("{body}\nsleep 2")
    }

    #[cfg(unix)]
    macro_rules! named_text_wave_backend_test {
        ($test_name:ident, $backend_name:literal, $payload:literal) => {
            #[tokio::test]
            async fn $test_name() {
                let completed =
                    run_wave_for_named_backend($backend_name, &text_backend_body($payload)).await;
                assert_single_success_marked(
                    &completed,
                    $payload,
                    concat!("named-backend:", $backend_name),
                );
            }
        };
    }

    #[cfg(unix)]
    fn assert_single_success(completed: &ralph_core::CompletedWave, expected_payload: &str) {
        assert!(
            completed.failures.is_empty(),
            "unexpected failures: {:?}",
            completed.failures
        );
        assert_eq!(
            completed.results.len(),
            1,
            "unexpected results: {:?}",
            completed.results
        );
        assert_eq!(completed.results[0].events.len(), 1);
        assert_eq!(completed.results[0].events[0].topic.as_str(), "review.done");
        assert_eq!(completed.results[0].events[0].payload, expected_payload);
    }

    #[cfg(unix)]
    fn emit_wave_validation_marker(id: &str, tags: &[&str]) {
        println!("WAVE_VALIDATION_MARKER id={id} tags={}", tags.join(","));
    }

    #[cfg(unix)]
    fn assert_single_success_marked(
        completed: &ralph_core::CompletedWave,
        expected_payload: &str,
        marker_id: &str,
    ) {
        assert_single_success(completed, expected_payload);
        emit_wave_validation_marker(marker_id, &["backend"]);
    }

    #[cfg(unix)]
    fn assert_single_failure_with_synthetic_events_marked(
        completed: &ralph_core::CompletedWave,
        expected_error: &str,
        marker_id: &str,
    ) {
        assert!(
            completed.results.is_empty(),
            "unexpected results: {completed:?}"
        );
        assert_eq!(
            completed.failures.len(),
            1,
            "unexpected failures: {completed:?}"
        );
        assert!(
            completed.failures[0].error.contains(expected_error),
            "unexpected failure: {:?}",
            completed.failures[0]
        );

        let temp_dir = tempfile::tempdir().expect("temp dir");
        let merged_events_path = temp_dir.path().join("events.jsonl");
        merge_wave_results_to_events_file(
            completed,
            &merged_events_path,
            &["review.done".to_string(), "review.audit".to_string()],
        )
        .expect("merge wave failure results");

        let merged = std::fs::read_to_string(&merged_events_path).expect("read merged events");
        let records: Vec<serde_json::Value> = merged
            .lines()
            .map(|line| serde_json::from_str(line).expect("json event"))
            .collect();

        assert_eq!(records.len(), 3, "unexpected merged records: {records:?}");
        assert!(records.iter().any(|record| {
            record["topic"] == "wave.worker.failed"
                && record["payload"]
                    .as_str()
                    .is_some_and(|payload| payload.contains(expected_error))
                && record["wave_index"] == 0
        }));
        for topic in ["review.done", "review.audit"] {
            assert!(records.iter().any(|record| {
                record["topic"] == topic
                    && record["payload"].as_str().is_some_and(|payload| {
                        payload.contains("## Worker 0 (FAILED)") && payload.contains(expected_error)
                    })
            }));
        }

        emit_wave_validation_marker(marker_id, &["backend", "error", "synthetic"]);
    }

    #[cfg(unix)]
    fn assert_partial_timeout_events_visible_marked(
        completed: &ralph_core::CompletedWave,
        expected_payload: &str,
        marker_id: &str,
    ) {
        assert!(
            completed.failures.is_empty(),
            "unexpected failures: {completed:?}"
        );
        assert_eq!(
            completed.results.len(),
            1,
            "unexpected results: {completed:?}"
        );
        assert_eq!(
            completed.results[0].events.len(),
            1,
            "unexpected result events: {completed:?}"
        );
        assert_eq!(completed.results[0].events[0].topic.as_str(), "review.done");
        assert_eq!(completed.results[0].events[0].payload, expected_payload);

        let temp_dir = tempfile::tempdir().expect("temp dir");
        let merged_events_path = temp_dir.path().join("events.jsonl");
        merge_wave_results_to_events_file(
            completed,
            &merged_events_path,
            &["review.done".to_string()],
        )
        .expect("merge partial-timeout results");

        let merged = std::fs::read_to_string(&merged_events_path).expect("read merged events");
        let records: Vec<serde_json::Value> = merged
            .lines()
            .map(|line| serde_json::from_str(line).expect("json event"))
            .collect();

        assert_eq!(records.len(), 1, "unexpected merged records: {records:?}");
        assert_eq!(records[0]["topic"], "review.done");
        assert_eq!(records[0]["payload"], expected_payload);
        assert!(
            records
                .iter()
                .all(|record| record["topic"] != "wave.worker.failed"),
            "partial timeout should not synthesize worker failures: {records:?}"
        );

        emit_wave_validation_marker(marker_id, &["backend", "error"]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_execute_wave_supports_text_backend() {
        let completed = run_wave_for_backend(
            BackendOutputFormat::Text,
            r#"printf 'plain text from worker\n'
cat <<'EOF' > "$RALPH_EVENTS_FILE"
{"topic":"review.done","payload":"text backend ok","ts":"2026-01-01T00:00:00Z"}
EOF"#,
        )
        .await;

        assert_single_success_marked(&completed, "text backend ok", "output-format:text");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_execute_wave_supports_claude_stream_json_backend() {
        let completed = run_wave_for_backend(
            BackendOutputFormat::StreamJson,
            r#"printf '%s\n' \
'{"type":"assistant","message":{"content":[{"type":"text","text":"hello from claude stream"}]}}' \
'{"type":"result","duration_ms":1,"total_cost_usd":0.0,"num_turns":1,"is_error":false}'
cat <<'EOF' > "$RALPH_EVENTS_FILE"
{"topic":"review.done","payload":"claude stream ok","ts":"2026-01-01T00:00:00Z"}
EOF"#,
        )
        .await;

        assert_single_success_marked(
            &completed,
            "claude stream ok",
            "output-format:claude-stream-json",
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_execute_wave_supports_pi_stream_json_backend() {
        let completed = run_wave_for_backend(
            BackendOutputFormat::PiStreamJson,
            r#"printf '%s\n' \
'{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"hello from pi"}}' \
'{"type":"tool_execution_start","toolCallId":"toolu_1","toolName":"bash","args":{"command":"echo hi"}}' \
'{"type":"tool_execution_end","toolCallId":"toolu_1","toolName":"bash","result":{"content":[{"type":"text","text":"hi\n"}]},"isError":false}' \
'{"type":"turn_end","message":{"usage":{"input":1,"output":1,"cacheRead":0,"cacheWrite":0,"cost":{"total":0.0}}}}'
cat <<'EOF' > "$RALPH_EVENTS_FILE"
{"topic":"review.done","payload":"pi stream ok","ts":"2026-01-01T00:00:00Z"}
EOF"#,
        )
        .await;

        assert_single_success_marked(&completed, "pi stream ok", "output-format:pi-stream-json");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_execute_wave_supports_agy_stream_json_backend() {
        let completed = run_wave_for_backend(
            BackendOutputFormat::AgyStreamJson,
            &agy_backend_body("agy stream ok"),
        )
        .await;

        assert_single_success_marked(&completed, "agy stream ok", "output-format:agy-stream-json");
    }

    #[cfg(unix)]
    named_text_wave_backend_test!(
        test_execute_wave_supports_named_kiro_backend,
        "kiro",
        "kiro backend ok"
    );

    #[cfg(unix)]
    named_text_wave_backend_test!(
        test_execute_wave_supports_named_gemini_backend,
        "gemini",
        "gemini backend ok"
    );

    #[cfg(unix)]
    named_text_wave_backend_test!(
        test_execute_wave_supports_named_codex_backend,
        "codex",
        "codex backend ok"
    );

    #[cfg(unix)]
    named_text_wave_backend_test!(
        test_execute_wave_supports_named_amp_backend,
        "amp",
        "amp backend ok"
    );

    #[cfg(unix)]
    named_text_wave_backend_test!(
        test_execute_wave_supports_named_copilot_backend,
        "copilot",
        "copilot backend ok"
    );

    #[cfg(unix)]
    named_text_wave_backend_test!(
        test_execute_wave_supports_named_opencode_backend,
        "opencode",
        "opencode backend ok"
    );

    #[cfg(unix)]
    named_text_wave_backend_test!(
        test_execute_wave_supports_named_roo_backend,
        "roo",
        "roo backend ok"
    );

    #[cfg(unix)]
    #[tokio::test]
    async fn test_execute_wave_supports_named_claude_backend() {
        let completed =
            run_wave_for_named_backend("claude", &claude_backend_body("claude backend ok")).await;
        assert_single_success_marked(&completed, "claude backend ok", "named-backend:claude");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_execute_wave_supports_named_pi_backend() {
        let completed = run_wave_for_named_backend("pi", &pi_backend_body("pi backend ok")).await;
        assert_single_success_marked(&completed, "pi backend ok", "named-backend:pi");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_execute_wave_supports_named_omp_backend() {
        // OMP runs through the loop's wave path (real PtyExecutor) with a fake
        // `omp` on PATH. Its Pi-family NDJSON stream parses and the worker event
        // is written. isError-omitted tool end + agent_end prove OMP tolerance.
        let completed =
            run_wave_for_named_backend("omp", &omp_backend_body("omp backend ok")).await;
        assert_single_success_marked(&completed, "omp backend ok", "named-backend:omp");
    }

    // ─────────────────────────────────────────────────────────────────────────
    // OMP step-4 focused tests.
    //
    // These are named with the plan's focused-filter substrings so
    // `cargo test -p ralph-cli omp_hat` and `cargo test -p ralph-cli omp_wave`
    // match them. They reuse the shared wave harness + Pi-family OMP body and
    // verify per-hat OMP construction, args-once, mixed/inherited backend
    // resolution, OMP wave success/failure/aggregation, and OmpStreamJson wave
    // routing — all through the real `execute_wave` production path.
    // ─────────────────────────────────────────────────────────────────────────

    /// Runs a multi-payload OMP wave (one fake `omp` worker per payload) through
    /// `execute_wave`, returning the aggregated `CompletedWave`.
    #[cfg(unix)]
    async fn run_omp_wave_with_payloads(payloads: &[&str]) -> ralph_core::CompletedWave {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let bin_dir = temp_dir.path().join("bin");
        std::fs::create_dir_all(&bin_dir).expect("bin dir");

        let mut backend = CliBackend::from_name("omp").expect("omp backend");
        write_fake_executable(&bin_dir, "omp", &omp_backend_body("omp wave aggregate ok"));

        prepend_backend_path(&mut backend, &bin_dir);

        let wave = make_test_wave_with_payloads(vec!["review.done".to_string()], 30, payloads);
        execute_test_wave(temp_dir.path(), &wave, &backend).await
    }

    /// Per-hat OMP (`backend: omp`) appends hat runtime args exactly once after
    /// the autonomous OMP prefix; no prefix flag is duplicated. Global backend is
    /// intentionally missing, so the worker runs only because the hat backend
    /// resolves to OMP. AC1 (args once).
    #[cfg(unix)]
    #[tokio::test]
    async fn test_omp_hat_named_backend_appends_runtime_args_once() {
        let body = invocation_capture_backend_body("omp hat named args once ok");
        let _fake = install_fake_path_backends(&[("omp", body.as_str())]);
        let (completed, captured) = run_wave_for_hat_backend_with_capture(
            ralph_core::HatBackend::Named("omp".to_string()),
            Some(vec!["--hat-runtime-arg".to_string()]),
        )
        .await;

        assert_single_success(&completed, "omp hat named args once ok");
        assert_named_backend_invocation_contract(
            &captured,
            &[
                "-p",
                "--mode",
                "json",
                "--no-session",
                "--auto-approve",
                "--hat-runtime-arg",
            ],
            PromptDeliveryExpectation::Positional,
        );
        // Args-once guard: the runtime arg and each autonomous-prefix flag appear
        // exactly once in the captured argv (no per-hat duplication).
        assert_eq!(
            captured
                .args
                .iter()
                .filter(|a| *a == "--hat-runtime-arg")
                .count(),
            1,
            "hat runtime arg duplicated: {:?}",
            captured.args
        );
        assert_eq!(
            captured
                .args
                .iter()
                .filter(|a| *a == "--auto-approve")
                .count(),
            1,
            "auto-approve duplicated: {:?}",
            captured.args
        );
        emit_wave_validation_marker("omp-hat:named:args-once", &["backend"]);
    }

    /// Per-hat OMP with backend args (`backend: { type: omp, args: [...] }`)
    /// preserves the backend args AND appends hat runtime args, each once, in
    /// order — no duplication between backend args and runtime args. AC1.
    #[cfg(unix)]
    #[tokio::test]
    async fn test_omp_hat_named_with_args_preserves_backend_args_once() {
        let body = invocation_capture_backend_body("omp hat named-with-args ok");
        let _fake = install_fake_path_backends(&[("omp", body.as_str())]);
        let (completed, captured) = run_wave_for_hat_backend_with_capture(
            ralph_core::HatBackend::NamedWithArgs {
                backend_type: "omp".to_string(),
                args: vec!["--model".to_string(), "claude-sonnet-5".to_string()],
            },
            Some(vec!["--hat-runtime-arg".to_string()]),
        )
        .await;

        assert_single_success(&completed, "omp hat named-with-args ok");
        assert_named_backend_invocation_contract(
            &captured,
            &[
                "-p",
                "--mode",
                "json",
                "--no-session",
                "--auto-approve",
                "--model",
                "claude-sonnet-5",
                "--hat-runtime-arg",
            ],
            PromptDeliveryExpectation::Positional,
        );
        // Backend arg and runtime arg each appear exactly once (no cross-dup).
        assert_eq!(
            captured.args.iter().filter(|a| *a == "--model").count(),
            1,
            "backend --model duplicated: {:?}",
            captured.args
        );
        assert_eq!(
            captured
                .args
                .iter()
                .filter(|a| *a == "--hat-runtime-arg")
                .count(),
            1,
            "hat runtime arg duplicated: {:?}",
            captured.args
        );
        emit_wave_validation_marker("omp-hat:named-with-args:args-once", &["backend"]);
    }

    /// Mixed-backend wave: a hat whose backend is OMP overrides the (missing)
    /// global backend — the worker runs OMP, proving the per-hat backend wins
    /// and fail-closed resolution does not fall through to a global substitute.
    /// AC1 (mixed-backend hats).
    #[cfg(unix)]
    #[tokio::test]
    async fn test_omp_hat_backend_overrides_global_mixed_backend() {
        let body = invocation_capture_backend_body("omp hat overrides global ok");
        let _fake = install_fake_path_backends(&[("omp", body.as_str())]);
        // Global backend is an intentionally missing executable; the worker only
        // succeeds because the per-hat OMP backend resolves and runs the fake.
        let (completed, captured) = run_wave_for_hat_backend_with_capture(
            ralph_core::HatBackend::Named("omp".to_string()),
            None,
        )
        .await;

        assert_single_success(&completed, "omp hat overrides global ok");
        // The captured argv starts with the OMP autonomous prefix, proving the
        // worker ran OMP (the hat backend), not the missing global backend.
        assert_eq!(
            &captured.args.iter().take(5).cloned().collect::<Vec<_>>()[..],
            &["-p", "--mode", "json", "--no-session", "--auto-approve"],
            "hat OMP did not override global backend: {:?}",
            captured.args
        );
        emit_wave_validation_marker("omp-hat:mixed:overrides-global", &["backend"]);
    }

    /// Inherited backend: a wave hat with NO backend override inherits the global
    /// OmpStreamJson backend. The worker routes through the PTY wave path (the
    /// shared Pi-family readable-delta behavior) and aggregates a result. AC1.
    #[cfg(unix)]
    #[tokio::test]
    async fn test_omp_hat_inherits_global_omp_output_format() {
        // OmpStreamJson always routes through the PTY wave worker (shared Pi-family
        // processor); the global backend (hat backend unset) is inherited as-is.
        assert_eq!(
            wave_worker_execution_mode(BackendOutputFormat::OmpStreamJson),
            WaveWorkerExecutionMode::Pty
        );
        let completed = run_wave_for_backend(
            BackendOutputFormat::OmpStreamJson,
            &omp_backend_body("omp inherited global ok"),
        )
        .await;
        assert_single_success(&completed, "omp inherited global ok");
        emit_wave_validation_marker("omp-hat:inherited:omp-stream", &["backend"]);
    }

    /// OMP wave single-worker success: the Pi-family NDJSON stream (isError
    /// omitted, agent_end ignored) parses, the worker event is written, and the
    /// readable deltas route through the shared processor. AC1/plan (success).
    #[cfg(unix)]
    #[tokio::test]
    async fn test_omp_wave_single_worker_success() {
        // Delta-routing proof (unit-level, inspectably correct): the OMP stream
        // arm of extract_readable_delta yields readable text/tool deltas.
        let text_delta = extract_readable_delta(
            "{\"type\":\"message_update\",\"assistantMessageEvent\":{\"type\":\"text_delta\",\"delta\":\"omp wave delta\"}}",
            BackendOutputFormat::OmpStreamJson,
        );
        assert_eq!(text_delta.as_deref(), Some("omp wave delta"));

        let completed =
            run_wave_for_named_backend("omp", &omp_backend_body("omp wave success ok")).await;
        assert_single_success_marked(&completed, "omp wave success ok", "omp-wave:success");
    }

    /// OMP wave worker failure: a worker that emits nothing and stalls past the
    // per-worker deadline is classified as a wave failure (timeout, no events),
    /// not a silent success — proving failure propagates through wave execution.
    /// Plan (worker failure).
    #[cfg(unix)]
    #[tokio::test]
    async fn test_omp_wave_worker_failure_on_timeout() {
        // `sleep` produces no stdout; with a 2s per-worker deadline the wave
        // worker times out without emitting events → one WaveFailure.
        let completed =
            run_wave_for_backend_with_timeout(BackendOutputFormat::OmpStreamJson, "sleep 30", 2)
                .await;

        assert!(
            completed.results.is_empty(),
            "stalling OMP worker should not produce a result: {completed:?}"
        );
        assert_eq!(
            completed.failures.len(),
            1,
            "expected one wave failure: {completed:?}"
        );
        assert!(
            completed.failures[0]
                .error
                .to_lowercase()
                .contains("timed out"),
            "expected timeout-classified failure: {:?}",
            completed.failures[0]
        );
        emit_wave_validation_marker("omp-wave:failure:timeout", &["backend"]);
    }

    /// OMP wave aggregation: a multi-payload OMP wave produces one result per
    /// worker, all aggregated into a single `CompletedWave` (no loss/duplication
    /// of events). Plan (aggregation).
    #[cfg(unix)]
    #[tokio::test]
    async fn test_omp_wave_aggregates_two_payloads() {
        let completed =
            run_omp_wave_with_payloads(&["omp wave payload a", "omp wave payload b"]).await;

        assert!(
            completed.failures.is_empty(),
            "unexpected failures: {completed:?}"
        );
        assert_eq!(
            completed.results.len(),
            2,
            "expected two aggregated results: {completed:?}"
        );
        // Each worker emits exactly one review.done event; none lost/duplicated.
        for result in &completed.results {
            assert_eq!(result.events.len(), 1, "unexpected events: {result:?}");
            assert_eq!(result.events[0].topic.as_str(), "review.done");
        }
        emit_wave_validation_marker("omp-wave:aggregation:two-payloads", &["backend"]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_execute_wave_supports_named_agy_backend() {
        let completed =
            run_wave_for_named_backend("agy", &agy_backend_body("agy backend ok")).await;
        assert_single_success_marked(&completed, "agy backend ok", "named-backend:agy");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_execute_wave_supports_named_antigravity_backend() {
        let completed =
            run_wave_for_named_backend("antigravity", &agy_backend_body("antigravity backend ok"))
                .await;
        assert_single_success_marked(
            &completed,
            "antigravity backend ok",
            "named-backend:antigravity",
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_execute_wave_supports_named_kiro_acp_backend() {
        let _mock = install_mock_acp_executions(vec![MockAcpExecution::success(
            true,
            vec![make_worker_event("review.done", "kiro-acp backend ok")],
        )]);

        let completed = run_wave_for_named_backend("kiro-acp", &text_backend_body("unused")).await;
        assert_single_success_marked(&completed, "kiro-acp backend ok", "named-backend:kiro-acp");
    }

    #[cfg(unix)]
    fn large_wave_task_payload() -> String {
        format!(
            "ROLE: Validate this backend\n{}",
            "large-temp-file-wave-payload ".repeat(320)
        )
    }

    #[cfg(unix)]
    struct NamedBackendCase {
        name: &'static str,
        expected_prefix: &'static [&'static str],
        prompt_delivery: PromptDeliveryExpectation,
    }

    #[cfg(unix)]
    fn named_backend_cases() -> [NamedBackendCase; 10] {
        [
            NamedBackendCase {
                name: "claude",
                expected_prefix: &[
                    "--dangerously-skip-permissions",
                    "--verbose",
                    "--output-format",
                    "stream-json",
                    "--setting-sources",
                    "user,project,local",
                    "--print",
                    "--disallowedTools=TodoWrite,TaskCreate,TaskUpdate,TaskList,TaskGet",
                ],
                prompt_delivery: PromptDeliveryExpectation::Stdin,
            },
            NamedBackendCase {
                name: "pi",
                expected_prefix: &["-p", "--mode", "json", "--no-session"],
                prompt_delivery: PromptDeliveryExpectation::Positional,
            },
            NamedBackendCase {
                name: "kiro",
                expected_prefix: &["chat", "--no-interactive", "--trust-all-tools"],
                prompt_delivery: PromptDeliveryExpectation::Positional,
            },
            NamedBackendCase {
                name: "gemini",
                expected_prefix: &["--yolo"],
                prompt_delivery: PromptDeliveryExpectation::Flag("-p"),
            },
            NamedBackendCase {
                name: "codex",
                expected_prefix: &["exec", "--yolo"],
                prompt_delivery: PromptDeliveryExpectation::Positional,
            },
            NamedBackendCase {
                name: "amp",
                expected_prefix: &["--dangerously-allow-all"],
                prompt_delivery: PromptDeliveryExpectation::Flag("-x"),
            },
            NamedBackendCase {
                name: "copilot",
                expected_prefix: &["--allow-all-tools", "--output-format", "json"],
                prompt_delivery: PromptDeliveryExpectation::Flag("-p"),
            },
            NamedBackendCase {
                name: "opencode",
                expected_prefix: &["run", "--format", "json"],
                prompt_delivery: PromptDeliveryExpectation::Positional,
            },
            NamedBackendCase {
                name: "roo",
                expected_prefix: &["--print", "--ephemeral"],
                prompt_delivery: PromptDeliveryExpectation::PromptFile,
            },
            NamedBackendCase {
                name: "omp",
                expected_prefix: &["-p", "--mode", "json", "--no-session", "--auto-approve"],
                prompt_delivery: PromptDeliveryExpectation::Positional,
            },
        ]
    }

    #[cfg(unix)]
    struct HatWithArgsCase {
        backend_type: &'static str,
        executable_name: &'static str,
        extra_args: &'static [&'static str],
        expected_prefix: &'static [&'static str],
        prompt_delivery: PromptDeliveryExpectation,
    }

    #[cfg(unix)]
    fn hat_with_args_cases() -> [HatWithArgsCase; 8] {
        [
            HatWithArgsCase {
                backend_type: "claude",
                executable_name: "claude",
                extra_args: &["--model", "claude-sonnet-4"],
                expected_prefix: &[
                    "--dangerously-skip-permissions",
                    "--verbose",
                    "--output-format",
                    "stream-json",
                    "--setting-sources",
                    "user,project,local",
                    "--print",
                    "--disallowedTools=TodoWrite,TaskCreate,TaskUpdate,TaskList,TaskGet",
                    "--model",
                    "claude-sonnet-4",
                    "--hat-runtime-arg",
                ],
                prompt_delivery: PromptDeliveryExpectation::Stdin,
            },
            HatWithArgsCase {
                backend_type: "pi",
                executable_name: "pi",
                extra_args: &["--provider", "anthropic", "--model", "claude-sonnet-4"],
                expected_prefix: &[
                    "-p",
                    "--mode",
                    "json",
                    "--no-session",
                    "--provider",
                    "anthropic",
                    "--model",
                    "claude-sonnet-4",
                    "--hat-runtime-arg",
                ],
                prompt_delivery: PromptDeliveryExpectation::Positional,
            },
            HatWithArgsCase {
                backend_type: "kiro",
                executable_name: "kiro-cli",
                extra_args: &["--profile", "reviewer"],
                expected_prefix: &[
                    "chat",
                    "--no-interactive",
                    "--trust-all-tools",
                    "--profile",
                    "reviewer",
                    "--hat-runtime-arg",
                ],
                prompt_delivery: PromptDeliveryExpectation::Positional,
            },
            HatWithArgsCase {
                backend_type: "gemini",
                executable_name: "gemini",
                extra_args: &["--model", "gemini-2.5-pro"],
                expected_prefix: &["--yolo", "--model", "gemini-2.5-pro", "--hat-runtime-arg"],
                prompt_delivery: PromptDeliveryExpectation::Flag("-p"),
            },
            HatWithArgsCase {
                backend_type: "codex",
                executable_name: "codex",
                extra_args: &["--dangerously-bypass-approvals-and-sandbox"],
                expected_prefix: &["exec", "--yolo", "--hat-runtime-arg"],
                prompt_delivery: PromptDeliveryExpectation::Positional,
            },
            HatWithArgsCase {
                backend_type: "amp",
                executable_name: "amp",
                extra_args: &["--model", "gpt-5"],
                expected_prefix: &[
                    "--dangerously-allow-all",
                    "--model",
                    "gpt-5",
                    "--hat-runtime-arg",
                ],
                prompt_delivery: PromptDeliveryExpectation::Flag("-x"),
            },
            HatWithArgsCase {
                backend_type: "copilot",
                executable_name: "copilot",
                extra_args: &["--model", "gpt-5"],
                expected_prefix: &[
                    "--allow-all-tools",
                    "--output-format",
                    "json",
                    "--model",
                    "gpt-5",
                    "--hat-runtime-arg",
                ],
                prompt_delivery: PromptDeliveryExpectation::Flag("-p"),
            },
            HatWithArgsCase {
                backend_type: "roo",
                executable_name: "roo",
                extra_args: &["--model", "claude-sonnet-4"],
                expected_prefix: &[
                    "--print",
                    "--ephemeral",
                    "--model",
                    "claude-sonnet-4",
                    "--hat-runtime-arg",
                ],
                prompt_delivery: PromptDeliveryExpectation::PromptFile,
            },
        ]
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_execute_wave_named_backend_invocation_contracts() {
        for case in named_backend_cases() {
            let payload = format!("{} invocation contract ok", case.name);
            let marker = format!("invocation-contract:named:{}", case.name);
            let (completed, captured) =
                run_wave_for_named_backend_with_capture(case.name, &payload).await;
            assert_single_success(&completed, &payload);
            assert_named_backend_invocation_contract(
                &captured,
                case.expected_prefix,
                case.prompt_delivery,
            );
            emit_wave_validation_marker(&marker, &["backend"]);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_execute_wave_named_backend_large_prompt_contracts() {
        let task_payload = large_wave_task_payload();
        assert!(task_payload.len() > 7000, "expected large task payload");

        for case in named_backend_cases() {
            // Roo uses native prompt files. Its large prompt case is covered
            // by the per-hat contracts below.
            if case.name == "roo" {
                continue;
            }
            let payload = format!("{} large prompt contract ok", case.name);
            let marker = format!("large-prompt-contract:named:{}", case.name);
            let (completed, captured) = run_wave_for_named_backend_with_capture_and_task_payload(
                case.name,
                &payload,
                &task_payload,
            )
            .await;
            assert_single_success(&completed, &payload);
            assert_named_backend_invocation_contract(
                &captured,
                case.expected_prefix,
                case.prompt_delivery.large(),
            );
            assert!(
                captured.prompt.contains(&task_payload),
                "captured prompt should include full large task payload for {}",
                case.name
            );
            emit_wave_validation_marker(&marker, &["backend"]);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_execute_wave_hat_backend_invocation_contracts() {
        {
            let body = invocation_capture_backend_body("hat named invocation contract ok");
            let _fake = install_fake_path_backends(&[("gemini", body.as_str())]);
            let (completed, captured) = run_wave_for_hat_backend_with_capture(
                ralph_core::HatBackend::Named("gemini".to_string()),
                Some(vec!["--hat-runtime-arg".to_string()]),
            )
            .await;

            assert_single_success(&completed, "hat named invocation contract ok");
            assert_named_backend_invocation_contract(
                &captured,
                &["--yolo", "--hat-runtime-arg"],
                PromptDeliveryExpectation::Flag("-p"),
            );
            emit_wave_validation_marker("invocation-contract:hat:named", &["backend"]);
        }

        {
            let body =
                invocation_capture_backend_body("hat named-with-args invocation contract ok");
            let _fake = install_fake_path_backends(&[("opencode", body.as_str())]);
            let (completed, captured) = run_wave_for_hat_backend_with_capture(
                ralph_core::HatBackend::NamedWithArgs {
                    backend_type: "opencode".to_string(),
                    args: vec!["--from-hat-backend".to_string()],
                },
                Some(vec!["--hat-runtime-arg".to_string()]),
            )
            .await;

            assert_single_success(&completed, "hat named-with-args invocation contract ok");
            assert_named_backend_invocation_contract(
                &captured,
                &[
                    "run",
                    "--format",
                    "json",
                    "--from-hat-backend",
                    "--hat-runtime-arg",
                ],
                PromptDeliveryExpectation::Positional,
            );
            emit_wave_validation_marker("invocation-contract:hat:named-with-args", &["backend"]);
        }

        {
            for case in hat_with_args_cases() {
                let payload = format!(
                    "hat {} named-with-args invocation contract ok",
                    case.backend_type
                );
                let marker = format!(
                    "invocation-contract:hat:named-with-args:{}",
                    case.backend_type
                );
                let body = invocation_capture_backend_body(&payload);
                let _fake = install_fake_path_backends(&[(case.executable_name, body.as_str())]);
                let (completed, captured) = run_wave_for_hat_backend_with_capture(
                    ralph_core::HatBackend::NamedWithArgs {
                        backend_type: case.backend_type.to_string(),
                        args: case
                            .extra_args
                            .iter()
                            .map(|arg| (*arg).to_string())
                            .collect(),
                    },
                    Some(vec!["--hat-runtime-arg".to_string()]),
                )
                .await;

                assert_single_success(&completed, &payload);
                assert_named_backend_invocation_contract(
                    &captured,
                    case.expected_prefix,
                    case.prompt_delivery,
                );
                emit_wave_validation_marker(&marker, &["backend"]);
            }
        }

        {
            let body = invocation_capture_backend_body("hat kiro agent invocation contract ok");
            let _fake = install_fake_path_backends(&[("kiro-cli", body.as_str())]);
            let (completed, captured) = run_wave_for_hat_backend_with_capture(
                ralph_core::HatBackend::KiroAgent {
                    backend_type: "kiro".to_string(),
                    agent: "reviewer-agent".to_string(),
                    args: vec!["--kiro-extra".to_string()],
                },
                Some(vec!["--hat-runtime-arg".to_string()]),
            )
            .await;

            assert_single_success(&completed, "hat kiro agent invocation contract ok");
            assert_named_backend_invocation_contract(
                &captured,
                &[
                    "chat",
                    "--no-interactive",
                    "--trust-all-tools",
                    "--agent",
                    "reviewer-agent",
                    "--kiro-extra",
                    "--hat-runtime-arg",
                ],
                PromptDeliveryExpectation::Positional,
            );
            emit_wave_validation_marker("invocation-contract:hat:kiro-agent", &["backend"]);
        }

        {
            let temp_dir = tempfile::tempdir().expect("temp dir");
            let body = invocation_capture_backend_body("hat custom invocation contract ok");
            let worker_path = write_fake_executable(temp_dir.path(), "custom-wave-worker", &body);
            let (completed, captured) = run_wave_for_hat_backend_with_capture(
                ralph_core::HatBackend::Custom {
                    command: worker_path.display().to_string(),
                    args: vec!["--from-custom-backend".to_string()],
                },
                Some(vec!["--hat-runtime-arg".to_string()]),
            )
            .await;

            assert_single_success(&completed, "hat custom invocation contract ok");
            assert_named_backend_invocation_contract(
                &captured,
                &["--from-custom-backend", "--hat-runtime-arg"],
                PromptDeliveryExpectation::Positional,
            );
            emit_wave_validation_marker("invocation-contract:hat:custom", &["backend"]);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_execute_wave_hat_backend_large_prompt_contracts() {
        struct HatNamedLargePromptCase {
            backend_type: &'static str,
            executable_name: &'static str,
            expected_prefix: &'static [&'static str],
            prompt_delivery: PromptDeliveryExpectation,
            success_payload: &'static str,
            marker_id: &'static str,
        }

        let task_payload = large_wave_task_payload();
        assert!(task_payload.len() > 7000, "expected large task payload");

        for case in [
            HatNamedLargePromptCase {
                backend_type: "claude",
                executable_name: "claude",
                expected_prefix: &[
                    "--dangerously-skip-permissions",
                    "--verbose",
                    "--output-format",
                    "stream-json",
                    "--setting-sources",
                    "user,project,local",
                    "--print",
                    "--disallowedTools=TodoWrite,TaskCreate,TaskUpdate,TaskList,TaskGet",
                    "--hat-runtime-arg",
                ],
                prompt_delivery: PromptDeliveryExpectation::Stdin,
                success_payload: "hat claude named large prompt contract ok",
                marker_id: "large-prompt-contract:hat:named:claude",
            },
            HatNamedLargePromptCase {
                backend_type: "pi",
                executable_name: "pi",
                expected_prefix: &["-p", "--mode", "json", "--no-session", "--hat-runtime-arg"],
                prompt_delivery: PromptDeliveryExpectation::TempFilePositional,
                success_payload: "hat pi named large prompt contract ok",
                marker_id: "large-prompt-contract:hat:named:pi",
            },
            HatNamedLargePromptCase {
                backend_type: "kiro",
                executable_name: "kiro-cli",
                expected_prefix: &[
                    "chat",
                    "--no-interactive",
                    "--trust-all-tools",
                    "--hat-runtime-arg",
                ],
                prompt_delivery: PromptDeliveryExpectation::TempFilePositional,
                success_payload: "hat kiro named large prompt contract ok",
                marker_id: "large-prompt-contract:hat:named:kiro",
            },
            HatNamedLargePromptCase {
                backend_type: "gemini",
                executable_name: "gemini",
                expected_prefix: &["--yolo", "--hat-runtime-arg"],
                prompt_delivery: PromptDeliveryExpectation::TempFileFlag("-p"),
                success_payload: "hat gemini named large prompt contract ok",
                marker_id: "large-prompt-contract:hat:named:gemini",
            },
            HatNamedLargePromptCase {
                backend_type: "codex",
                executable_name: "codex",
                expected_prefix: &["exec", "--yolo", "--hat-runtime-arg"],
                prompt_delivery: PromptDeliveryExpectation::TempFilePositional,
                success_payload: "hat codex named large prompt contract ok",
                marker_id: "large-prompt-contract:hat:named:codex",
            },
            HatNamedLargePromptCase {
                backend_type: "amp",
                executable_name: "amp",
                expected_prefix: &["--dangerously-allow-all", "--hat-runtime-arg"],
                prompt_delivery: PromptDeliveryExpectation::TempFileFlag("-x"),
                success_payload: "hat amp named large prompt contract ok",
                marker_id: "large-prompt-contract:hat:named:amp",
            },
            HatNamedLargePromptCase {
                backend_type: "copilot",
                executable_name: "copilot",
                expected_prefix: &[
                    "--allow-all-tools",
                    "--output-format",
                    "json",
                    "--hat-runtime-arg",
                ],
                prompt_delivery: PromptDeliveryExpectation::TempFileFlag("-p"),
                success_payload: "hat copilot named large prompt contract ok",
                marker_id: "large-prompt-contract:hat:named:copilot",
            },
            HatNamedLargePromptCase {
                backend_type: "opencode",
                executable_name: "opencode",
                expected_prefix: &["run", "--format", "json", "--hat-runtime-arg"],
                prompt_delivery: PromptDeliveryExpectation::TempFilePositional,
                success_payload: "hat opencode named large prompt contract ok",
                marker_id: "large-prompt-contract:hat:named:opencode",
            },
            HatNamedLargePromptCase {
                backend_type: "roo",
                executable_name: "roo",
                expected_prefix: &["--print", "--ephemeral", "--hat-runtime-arg"],
                prompt_delivery: PromptDeliveryExpectation::PromptFile,
                success_payload: "hat roo named large prompt contract ok",
                marker_id: "large-prompt-contract:hat:named:roo",
            },
        ] {
            let body = invocation_capture_backend_body(case.success_payload);
            let _fake = install_fake_path_backends(&[(case.executable_name, body.as_str())]);
            let (completed, captured) = run_wave_for_hat_backend_with_capture_and_task_payload(
                ralph_core::HatBackend::Named(case.backend_type.to_string()),
                Some(vec!["--hat-runtime-arg".to_string()]),
                &task_payload,
            )
            .await;

            assert_single_success(&completed, case.success_payload);
            assert_named_backend_invocation_contract(
                &captured,
                case.expected_prefix,
                case.prompt_delivery,
            );
            assert!(
                captured.prompt.contains(&task_payload),
                "captured prompt should include full large task payload for {}",
                case.backend_type
            );
            emit_wave_validation_marker(case.marker_id, &["backend"]);
        }

        {
            let (completed, captured) = run_wave_for_hat_backend_with_acp_capture_and_task_payload(
                ralph_core::HatBackend::Named("kiro-acp".to_string()),
                Some(vec!["--hat-runtime-arg".to_string()]),
                "hat kiro-acp named large prompt contract ok",
                &task_payload,
            )
            .await;

            assert_single_success(&completed, "hat kiro-acp named large prompt contract ok");
            assert_acp_invocation_contract(&captured, &["acp", "--hat-runtime-arg"]);
            assert!(
                captured.prompt.contains(&task_payload),
                "captured prompt should include full large task payload for kiro-acp named hat"
            );
            emit_wave_validation_marker("large-prompt-contract:hat:named:kiro-acp", &["backend"]);
        }

        for case in hat_with_args_cases() {
            let payload = format!(
                "hat {} named-with-args large prompt contract ok",
                case.backend_type
            );
            let marker = format!(
                "large-prompt-contract:hat:named-with-args:{}",
                case.backend_type
            );
            let body = invocation_capture_backend_body(&payload);
            let _fake = install_fake_path_backends(&[(case.executable_name, body.as_str())]);
            let (completed, captured) = run_wave_for_hat_backend_with_capture_and_task_payload(
                ralph_core::HatBackend::NamedWithArgs {
                    backend_type: case.backend_type.to_string(),
                    args: case
                        .extra_args
                        .iter()
                        .map(|arg| (*arg).to_string())
                        .collect(),
                },
                Some(vec!["--hat-runtime-arg".to_string()]),
                &task_payload,
            )
            .await;

            assert_single_success(&completed, &payload);
            assert_named_backend_invocation_contract(
                &captured,
                case.expected_prefix,
                case.prompt_delivery.large(),
            );
            assert!(
                captured.prompt.contains(&task_payload),
                "captured prompt should include full large task payload for {}",
                case.backend_type
            );
            emit_wave_validation_marker(&marker, &["backend"]);
        }

        {
            let body = invocation_capture_backend_body("hat kiro agent large prompt contract ok");
            let _fake = install_fake_path_backends(&[("kiro-cli", body.as_str())]);
            let (completed, captured) = run_wave_for_hat_backend_with_capture_and_task_payload(
                ralph_core::HatBackend::KiroAgent {
                    backend_type: "kiro".to_string(),
                    agent: "reviewer-agent".to_string(),
                    args: vec!["--kiro-extra".to_string()],
                },
                Some(vec!["--hat-runtime-arg".to_string()]),
                &task_payload,
            )
            .await;

            assert_single_success(&completed, "hat kiro agent large prompt contract ok");
            assert_named_backend_invocation_contract(
                &captured,
                &[
                    "chat",
                    "--no-interactive",
                    "--trust-all-tools",
                    "--agent",
                    "reviewer-agent",
                    "--kiro-extra",
                    "--hat-runtime-arg",
                ],
                PromptDeliveryExpectation::TempFilePositional,
            );
            assert!(
                captured.prompt.contains(&task_payload),
                "captured prompt should include full large task payload for kiro agent hat"
            );
            emit_wave_validation_marker("large-prompt-contract:hat:kiro-agent:kiro", &["backend"]);
        }

        {
            let (completed, captured) = run_wave_for_hat_backend_with_acp_capture_and_task_payload(
                ralph_core::HatBackend::KiroAgent {
                    backend_type: "kiro-acp".to_string(),
                    agent: "reviewer-agent".to_string(),
                    args: vec!["--ignored-extra".to_string()],
                },
                Some(vec!["--hat-runtime-arg".to_string()]),
                "hat kiro-acp agent large prompt contract ok",
                &task_payload,
            )
            .await;

            assert_single_success(&completed, "hat kiro-acp agent large prompt contract ok");
            assert_acp_invocation_contract(
                &captured,
                &["acp", "--agent", "reviewer-agent", "--hat-runtime-arg"],
            );
            assert!(
                captured.prompt.contains(&task_payload),
                "captured prompt should include full large task payload for kiro-acp agent hat"
            );
            emit_wave_validation_marker(
                "large-prompt-contract:hat:kiro-agent:kiro-acp",
                &["backend"],
            );
        }

        {
            let temp_dir = tempfile::tempdir().expect("temp dir");
            let body = invocation_capture_backend_body("hat custom large prompt contract ok");
            let worker_path = write_fake_executable(temp_dir.path(), "custom-wave-worker", &body);
            let (completed, captured) = run_wave_for_hat_backend_with_capture_and_task_payload(
                ralph_core::HatBackend::Custom {
                    command: worker_path.display().to_string(),
                    args: vec!["--from-custom-backend".to_string()],
                },
                Some(vec!["--hat-runtime-arg".to_string()]),
                &task_payload,
            )
            .await;

            assert_single_success(&completed, "hat custom large prompt contract ok");
            assert_named_backend_invocation_contract(
                &captured,
                &["--from-custom-backend", "--hat-runtime-arg"],
                PromptDeliveryExpectation::TempFilePositional,
            );
            assert!(
                captured.prompt.contains(&task_payload),
                "captured prompt should include full large task payload for custom backend"
            );
            emit_wave_validation_marker("large-prompt-contract:hat:custom", &["backend"]);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_execute_wave_acp_backend_invocation_contracts() {
        {
            let (completed, captured) = run_wave_for_named_acp_backend_with_capture(
                Some(vec!["--hat-runtime-arg".to_string()]),
                "named ACP invocation contract ok",
            )
            .await;

            assert_single_success(&completed, "named ACP invocation contract ok");
            assert_acp_invocation_contract(&captured, &["acp", "--hat-runtime-arg"]);
            emit_wave_validation_marker("invocation-contract:acp:named:kiro-acp", &["backend"]);
        }

        {
            let (completed, captured) = run_wave_for_hat_backend_with_acp_capture(
                ralph_core::HatBackend::KiroAgent {
                    backend_type: "kiro-acp".to_string(),
                    agent: "reviewer-agent".to_string(),
                    args: vec!["--ignored-extra".to_string()],
                },
                Some(vec!["--hat-runtime-arg".to_string()]),
                "hat ACP kiro-agent invocation contract ok",
            )
            .await;

            assert_single_success(&completed, "hat ACP kiro-agent invocation contract ok");
            assert_acp_invocation_contract(
                &captured,
                &["acp", "--agent", "reviewer-agent", "--hat-runtime-arg"],
            );
            emit_wave_validation_marker("invocation-contract:acp:hat:kiro-agent", &["backend"]);
        }

        {
            let (completed, captured) = run_wave_for_hat_backend_with_acp_capture(
                ralph_core::HatBackend::NamedWithArgs {
                    backend_type: "kiro-acp".to_string(),
                    args: vec!["--model".to_string(), "claude-sonnet-4".to_string()],
                },
                Some(vec!["--hat-runtime-arg".to_string()]),
                "hat ACP named-with-args invocation contract ok",
            )
            .await;

            assert_single_success(&completed, "hat ACP named-with-args invocation contract ok");
            assert_acp_invocation_contract(
                &captured,
                &["acp", "--model", "claude-sonnet-4", "--hat-runtime-arg"],
            );
            emit_wave_validation_marker(
                "invocation-contract:acp:hat:named-with-args",
                &["backend"],
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_execute_wave_surfaces_named_kiro_acp_executor_error_with_synthetic_events() {
        let _mock = install_mock_acp_executions(vec![MockAcpExecution::error(
            "mock acp executor exploded",
            vec![],
        )]);

        let completed = run_wave_for_named_backend("kiro-acp", &text_backend_body("unused")).await;

        assert_single_failure_with_synthetic_events_marked(
            &completed,
            "mock acp executor exploded",
            "acp:named-executor-error",
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_execute_wave_surfaces_hat_kiro_acp_timeout_without_events_with_synthetic_events()
    {
        let _mock = install_mock_acp_executions(vec![MockAcpExecution::timeout(vec![])]);

        let completed = run_wave_for_hat_backend(
            ralph_core::HatBackend::KiroAgent {
                backend_type: "kiro-acp".to_string(),
                agent: "reviewer-agent".to_string(),
                args: vec!["--unused-extra".to_string()],
            },
            Some(vec!["--hat-runtime-arg".to_string()]),
            missing_global_wave_backend(),
        )
        .await;

        assert_single_failure_with_synthetic_events_marked(
            &completed,
            "Worker timed out after 30s without emitting events",
            "acp:hat-timeout-without-events",
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_execute_wave_supports_hat_backend_named_with_backend_args() {
        let _fake = install_fake_path_backends(&[(
            "gemini",
            r#"found_hat_arg=0
for arg in "$@"; do
  if [ "$arg" = "--hat-runtime-arg" ]; then
    found_hat_arg=1
  fi
done
if [ "$found_hat_arg" -ne 1 ]; then
  echo "missing --hat-runtime-arg: $*" >&2
  exit 1
fi
cat <<'EOF' > "$RALPH_EVENTS_FILE"
{"topic":"review.done","payload":"hat named backend ok","ts":"2026-01-01T00:00:00Z"}
EOF"#,
        )]);

        let completed = run_wave_for_hat_backend(
            ralph_core::HatBackend::Named("gemini".to_string()),
            Some(vec!["--hat-runtime-arg".to_string()]),
            missing_global_wave_backend(),
        )
        .await;

        assert_single_success_marked(&completed, "hat named backend ok", "hat-backend:named");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_execute_wave_supports_hat_backend_named_with_args_and_backend_args() {
        let _fake = install_fake_path_backends(&[(
            "opencode",
            r#"found_hat_backend_arg=0
found_hat_runtime_arg=0
for arg in "$@"; do
  if [ "$arg" = "--from-hat-backend" ]; then
    found_hat_backend_arg=1
  fi
  if [ "$arg" = "--hat-runtime-arg" ]; then
    found_hat_runtime_arg=1
  fi
done
if [ "$found_hat_backend_arg" -ne 1 ] || [ "$found_hat_runtime_arg" -ne 1 ]; then
  echo "missing expected args: $*" >&2
  exit 1
fi
cat <<'EOF' > "$RALPH_EVENTS_FILE"
{"topic":"review.done","payload":"hat named-with-args backend ok","ts":"2026-01-01T00:00:00Z"}
EOF"#,
        )]);

        let completed = run_wave_for_hat_backend(
            ralph_core::HatBackend::NamedWithArgs {
                backend_type: "opencode".to_string(),
                args: vec!["--from-hat-backend".to_string()],
            },
            Some(vec!["--hat-runtime-arg".to_string()]),
            missing_global_wave_backend(),
        )
        .await;

        assert_single_success_marked(
            &completed,
            "hat named-with-args backend ok",
            "hat-backend:named-with-args",
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_execute_wave_supports_hat_backend_kiro_agent_with_backend_args() {
        let _fake = install_fake_path_backends(&[(
            "kiro-cli",
            r#"found_agent=0
found_kiro_arg=0
found_hat_runtime_arg=0
prev=''
for arg in "$@"; do
  if [ "$prev" = "--agent" ] && [ "$arg" = "reviewer-agent" ]; then
    found_agent=1
  fi
  if [ "$arg" = "--kiro-extra" ]; then
    found_kiro_arg=1
  fi
  if [ "$arg" = "--hat-runtime-arg" ]; then
    found_hat_runtime_arg=1
  fi
  prev="$arg"
done
if [ "$found_agent" -ne 1 ] || [ "$found_kiro_arg" -ne 1 ] || [ "$found_hat_runtime_arg" -ne 1 ]; then
  echo "missing expected kiro args: $*" >&2
  exit 1
fi
cat <<'EOF' > "$RALPH_EVENTS_FILE"
{"topic":"review.done","payload":"hat kiro agent backend ok","ts":"2026-01-01T00:00:00Z"}
EOF"#,
        )]);

        let completed = run_wave_for_hat_backend(
            ralph_core::HatBackend::KiroAgent {
                backend_type: "kiro".to_string(),
                agent: "reviewer-agent".to_string(),
                args: vec!["--kiro-extra".to_string()],
            },
            Some(vec!["--hat-runtime-arg".to_string()]),
            missing_global_wave_backend(),
        )
        .await;

        assert_single_success_marked(
            &completed,
            "hat kiro agent backend ok",
            "hat-backend:kiro-agent",
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_execute_wave_supports_hat_backend_kiro_acp_agent() {
        let _mock = install_mock_acp_executions(vec![MockAcpExecution::success(
            true,
            vec![make_worker_event(
                "review.done",
                "hat kiro-acp agent backend ok",
            )],
        )]);

        let completed = run_wave_for_hat_backend(
            ralph_core::HatBackend::KiroAgent {
                backend_type: "kiro-acp".to_string(),
                agent: "reviewer-agent".to_string(),
                args: vec!["--unused-extra".to_string()],
            },
            Some(vec!["--hat-runtime-arg".to_string()]),
            missing_global_wave_backend(),
        )
        .await;

        assert_single_success_marked(
            &completed,
            "hat kiro-acp agent backend ok",
            "hat-backend:kiro-acp-agent",
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_execute_wave_supports_custom_hat_backend_with_backend_args() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let worker_path = write_fake_executable(
            temp_dir.path(),
            "custom-wave-worker",
            r#"found_custom_arg=0
found_hat_runtime_arg=0
for arg in "$@"; do
  if [ "$arg" = "--from-custom-backend" ]; then
    found_custom_arg=1
  fi
  if [ "$arg" = "--hat-runtime-arg" ]; then
    found_hat_runtime_arg=1
  fi
done
if [ "$found_custom_arg" -ne 1 ] || [ "$found_hat_runtime_arg" -ne 1 ]; then
  echo "missing expected custom args: $*" >&2
  exit 1
fi
cat <<'EOF' > "$RALPH_EVENTS_FILE"
{"topic":"review.done","payload":"hat custom backend ok","ts":"2026-01-01T00:00:00Z"}
EOF"#,
        );

        let completed = run_wave_for_hat_backend(
            ralph_core::HatBackend::Custom {
                command: worker_path.display().to_string(),
                args: vec!["--from-custom-backend".to_string()],
            },
            Some(vec!["--hat-runtime-arg".to_string()]),
            missing_global_wave_backend(),
        )
        .await;

        assert_single_success_marked(&completed, "hat custom backend ok", "hat-backend:custom");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_execute_wave_synthesizes_failure_events_for_missing_custom_hat_backend_command() {
        let completed = run_wave_for_hat_backend(
            ralph_core::HatBackend::Custom {
                command: "/definitely/missing-custom-wave-worker".to_string(),
                args: vec!["--from-custom-backend".to_string()],
            },
            Some(vec!["--hat-runtime-arg".to_string()]),
            missing_global_wave_backend(),
        )
        .await;

        assert_single_failure_with_synthetic_events_marked(
            &completed,
            "missing-custom-wave-worker",
            "hat-backend:custom-missing-command",
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_execute_wave_synthesizes_failure_events_for_missing_text_backend_command() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let wave = make_test_wave(vec!["review.done".to_string()]);

        let completed =
            execute_test_wave(temp_dir.path(), &wave, &missing_global_wave_backend()).await;

        assert_single_failure_with_synthetic_events_marked(
            &completed,
            "missing-wave-worker",
            "execution-mode:pty-spawn-failure-visible",
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_execute_wave_synthesizes_failure_events_for_pty_open_failure() {
        let completed = run_wave_for_backend_with_test_env(
            BackendOutputFormat::Text,
            &text_backend_body("unused"),
            30,
            vec![("RALPH_TEST_FORCE_PTY_OPEN_FAIL", "mock openpty exploded")],
        )
        .await;

        assert_single_failure_with_synthetic_events_marked(
            &completed,
            "mock openpty exploded",
            "pty:open-failure-visible",
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_execute_wave_synthesizes_failure_events_for_pty_reader_failure() {
        let completed = run_wave_for_backend_with_test_env(
            BackendOutputFormat::Text,
            &text_backend_body("unused"),
            30,
            vec![(
                "RALPH_TEST_FORCE_PTY_READER_FAIL",
                "mock reader clone exploded",
            )],
        )
        .await;

        assert_single_failure_with_synthetic_events_marked(
            &completed,
            "mock reader clone exploded",
            "pty:reader-failure-visible",
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_execute_wave_fails_closed_when_hat_backend_is_invalid() {
        // TR6: an invalid hat backend must NOT fall back to the global backend.
        // The wave fails closed — execute_wave returns an error naming the bad
        // backend and spawns no worker. (Previously it logged and fell back, which
        // silently launched a different backend than the hat configured.)
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let events_file = temp_dir.path().join("events.jsonl");

        // The global backend points at a missing executable. If a worker were
        // spawned with it, execute_wave would synthesize failure events and return
        // Ok-with-failures — so an Err here proves no fallback spawn happened.
        let global_backend = missing_global_wave_backend();
        let mut wave = make_test_wave(vec!["review.done".to_string()]);
        wave.hat_config.backend = Some(ralph_core::HatBackend::Named(
            "definitely-invalid-backend".to_string(),
        ));

        let result = execute_wave(
            &wave,
            &global_backend,
            &ralph_core::CliConfig::default(),
            wave_per_worker_secs(&wave),
            None,
            &events_file,
            false,
            false,
            None,
            None,
        )
        .await;

        let err = result.expect_err(
            "invalid hat backend must fail closed, not fall back to the global backend",
        );
        let msg = format!("{err:#}");
        assert!(
            msg.contains("definitely-invalid-backend"),
            "error should name the invalid backend: {msg}"
        );
        // No worker spawned → no result events written.
        assert!(
            !events_file.exists(),
            "fail-closed must not produce wave result events"
        );
        emit_wave_validation_marker("hat-backend:invalid-fail-closed", &["error"]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_run_wave_worker_acp_timeout_with_partial_events_keeps_events_visible() {
        let _mock =
            install_mock_acp_executions(vec![MockAcpExecution::timeout(vec![make_worker_event(
                "review.done",
                "partial acp result",
            )])]);
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let worker_events_path = temp_dir.path().join("wave-events.jsonl");
        let merged_events_path = temp_dir.path().join("events.jsonl");
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let backend = CliBackend::kiro_acp();

        let (_cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        let (_index, outcome, _meta) = run_wave_worker_acp(
            0,
            &backend,
            "prompt",
            &worker_events_path,
            Duration::from_millis(1),
            temp_dir.path().to_path_buf(),
            ralph_core::StallDetectionConfig::default(),
            cancel_rx,
            tx,
            None,
            None,
        )
        .await;

        let (events, _duration, success) =
            outcome.expect("partial ACP timeout should preserve emitted events");
        assert!(!success, "timed out worker should not be marked successful");
        assert_eq!(events.len(), 1, "unexpected partial events: {events:?}");
        assert_eq!(events[0].topic.as_str(), "review.done");
        assert_eq!(events[0].payload.as_deref(), Some("partial acp result"));

        let completed = ralph_core::CompletedWave {
            wave_id: "w-acp".to_string(),
            results: vec![ralph_core::WaveResult {
                index: 0,
                events: events.into_iter().map(ralph_proto::Event::from).collect(),
            }],
            failures: vec![],
            duration: Duration::from_millis(1),
        };

        merge_wave_results_to_events_file(
            &completed,
            &merged_events_path,
            &["review.done".to_string()],
        )
        .expect("merge partial ACP results");

        let merged = std::fs::read_to_string(&merged_events_path).expect("read merged events");
        let records: Vec<serde_json::Value> = merged
            .lines()
            .map(|line| serde_json::from_str(line).expect("json event"))
            .collect();

        assert_eq!(records.len(), 1, "unexpected merged records: {records:?}");
        assert_eq!(records[0]["topic"], "review.done");
        assert_eq!(records[0]["payload"], "partial acp result");
        assert!(
            records
                .iter()
                .all(|record| record["topic"] != "wave.worker.failed"),
            "partial ACP timeout should not synthesize worker failures: {records:?}"
        );
        emit_wave_validation_marker("acp:partial-timeout-visible-events", &["backend", "error"]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_execute_wave_keeps_text_partial_timeout_events_visible() {
        let completed = run_wave_for_backend_with_timeout(
            BackendOutputFormat::Text,
            &body_with_post_event_sleep(text_backend_body("text partial timeout ok")),
            1,
        )
        .await;

        assert_partial_timeout_events_visible_marked(
            &completed,
            "text partial timeout ok",
            "pty:text-partial-timeout-visible-events",
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_execute_wave_keeps_claude_stream_partial_timeout_events_visible() {
        let completed = run_wave_for_backend_with_timeout(
            BackendOutputFormat::StreamJson,
            &body_with_post_event_sleep(claude_backend_body("claude partial timeout ok")),
            1,
        )
        .await;

        assert_partial_timeout_events_visible_marked(
            &completed,
            "claude partial timeout ok",
            "pty:claude-stream-partial-timeout-visible-events",
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_execute_wave_keeps_pi_stream_partial_timeout_events_visible() {
        let completed = run_wave_for_backend_with_timeout(
            BackendOutputFormat::PiStreamJson,
            &body_with_post_event_sleep(pi_backend_body("pi partial timeout ok")),
            1,
        )
        .await;

        assert_partial_timeout_events_visible_marked(
            &completed,
            "pi partial timeout ok",
            "pty:pi-stream-partial-timeout-visible-events",
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_wave_worker_execution_mode_uses_acp_for_kiro_acp_backend() {
        let backend = CliBackend::kiro_acp();
        assert_eq!(
            wave_worker_execution_mode(backend.output_format),
            WaveWorkerExecutionMode::Acp
        );
        emit_wave_validation_marker("execution-mode:kiro-acp-backend", &["backend"]);
    }

    #[cfg(unix)]
    #[test]
    fn test_wave_worker_execution_mode_uses_acp_for_kiro_acp_hat_backend() {
        let backend = CliBackend::from_hat_backend(&ralph_core::HatBackend::KiroAgent {
            backend_type: "kiro-acp".to_string(),
            agent: "reviewer".to_string(),
            args: vec![],
        })
        .expect("kiro-acp backend");
        assert_eq!(
            wave_worker_execution_mode(backend.output_format),
            WaveWorkerExecutionMode::Acp
        );
        emit_wave_validation_marker("execution-mode:kiro-acp-hat-backend", &["backend"]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_run_wave_worker_pty_surfaces_spawn_failure() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let missing_cmd = temp_dir.path().join("missing-wave-worker");
        let worker_events_path = temp_dir.path().join("wave-events.jsonl");
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let backend = CliBackend {
            command: missing_cmd.display().to_string(),
            args: vec![],
            prompt_mode: ralph_adapters::PromptMode::Arg,
            prompt_flag: None,
            output_format: BackendOutputFormat::Text,
            env_vars: vec![],
        };

        let (_cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        let active_pids = Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
        let (_index, outcome, _meta) = run_wave_worker_pty(
            0,
            &backend,
            "prompt",
            &worker_events_path,
            Duration::from_secs(1),
            temp_dir.path().to_path_buf(),
            ralph_core::StallDetectionConfig::default(),
            cancel_rx,
            active_pids,
            tx,
            None,
            None,
        )
        .await;

        let (error, _duration) = outcome.expect_err("missing worker should fail to spawn");
        assert!(
            error.contains("PTY spawn failed"),
            "unexpected error: {error}"
        );
        emit_wave_validation_marker("pty:spawn-failure", &["error"]);
    }

    // --- wave-worker PTY group-kill regression (OMP validation.blocking) -----

    #[cfg(unix)]
    fn wave_pid_alive(pid: u32) -> bool {
        // kill(pid, 0) checks process existence without delivering a signal.
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid as i32), None).is_ok()
    }

    /// Mock OMP worker script: spawn a SIGHUP-immune grandchild, record
    /// `<script_pid>:<grandchild_pid>` to a pid file, then stall on a
    /// foreground `sleep`. The grandchild (`nohup sleep 300`) ignores SIGHUP
    /// (defeats the PTY-close hangup backstop) but dies to SIGTERM/SIGKILL, so
    /// it can ONLY be reaped by a process-GROUP kill (`kill(-pgid)`) — the
    /// lifecycle `run_wave_worker_pty`'s per-worker timeout must perform.
    /// portable-pty 0.9.0 spawns the PTY child as a session leader (setsid in
    /// `pre_exec`), so `pid == pgid` and the backgrounded `nohup` shares that
    /// group. Under single-PID `child.kill()` (SIGHUP then SIGKILL to the
    /// direct pid only) the grandchild survives → the test fails; it passes
    /// only under a negative-pgid group kill.
    #[cfg(unix)]
    fn create_stalling_wave_omp_script(dir: &Path) -> (PathBuf, PathBuf) {
        let script_path = dir.join("mock-wave-omp.sh");
        let pid_file = dir.join("wave-omp-pids.txt");
        let script = format!(
            r#"#!/usr/bin/env bash
nohup sleep 300 </dev/null >/dev/null 2>&1 &
echo "$$:$!" >> {pid_file}
sleep 300
"#,
            pid_file = pid_file.display()
        );
        std::fs::write(&script_path, &script).unwrap();
        std::fs::set_permissions(
            &script_path,
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        (script_path, pid_file)
    }

    /// Wait until the stalling script has recorded a grandchild pid.
    #[cfg(unix)]
    async fn await_wave_grandchild(pid_file: &Path) -> u32 {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(gc) = std::fs::read_to_string(pid_file).ok().and_then(|c| {
                c.lines()
                    .rfind(|l| !l.is_empty())
                    .and_then(|line| line.split(':').nth(1).and_then(|s| s.parse::<u32>().ok()))
            }) {
                return gc;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "mock wave OMP script never recorded a grandchild pid"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Poll until the grandchild is reaped; fail loudly if it survives (orphan
    /// leak after the wave-worker timeout).
    #[cfg(unix)]
    async fn assert_wave_grandchild_reaped(grandchild: u32) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        loop {
            if !wave_pid_alive(grandchild) {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "OMP wave-worker grandchild {grandchild} still alive after per-worker timeout — \
                 process-GROUP kill did not reach the descendant (single-PID termination leaks an \
                 orphan)"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// RED under single-PID `child.kill()` (grandchild survives SIGHUP); GREEN
    /// once the wave-worker timeout performs a negative-pgid group kill.
    /// Guards the third process-cleanup path — the wave-PTY path — which
    /// `omp_process_cleanup.rs` never exercises (it covers only
    /// `CliExecutor` + `PtyExecutor::run_observe`).
    #[cfg(unix)]
    #[tokio::test]
    async fn run_wave_worker_pty_reaps_omp_grandchild_on_timeout() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let (script, pid_file) = create_stalling_wave_omp_script(temp_dir.path());
        let worker_events_path = temp_dir.path().join("wave-events.jsonl");
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();

        let backend = CliBackend {
            command: script.display().to_string(),
            args: vec![],
            prompt_mode: ralph_adapters::PromptMode::Arg,
            prompt_flag: None,
            output_format: BackendOutputFormat::OmpStreamJson,
            env_vars: vec![],
        };

        // wave_timeout (1s) is well above grandchild-spawn time (~ms). The
        // stalling script emits no stdout, so `stream_result` blocks on
        // `line_rx.recv()` and the timeout branch fires → terminate the child.
        let (_cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        let active_pids = Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
        let (_index, _outcome, _meta) = run_wave_worker_pty(
            0,
            &backend,
            "review",
            &worker_events_path,
            Duration::from_secs(1),
            temp_dir.path().to_path_buf(),
            ralph_core::StallDetectionConfig::default(),
            cancel_rx,
            active_pids,
            tx,
            None,
            None,
        )
        .await;

        let grandchild = await_wave_grandchild(&pid_file).await;
        assert_wave_grandchild_reaped(grandchild).await;
        emit_wave_validation_marker("pty:wave-group-reap:omp-grandchild", &["lifecycle", "wave"]);
    }

    #[cfg(unix)]
    #[test]
    fn test_merge_wave_results_to_events_file_synthesizes_failure_events() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let events_file = temp_dir.path().join("events.jsonl");
        let completed = ralph_core::CompletedWave {
            wave_id: "w-test".to_string(),
            results: vec![ralph_core::WaveResult {
                index: 0,
                events: vec![ralph_proto::Event::new("review.done", "worker ok")],
            }],
            failures: vec![ralph_core::WaveFailure {
                index: 1,
                error: "PTY spawn failed: missing-worker".to_string(),
                duration: Duration::from_secs(1),
            }],
            duration: Duration::from_secs(1),
        };

        merge_wave_results_to_events_file(
            &completed,
            &events_file,
            &["review.done".to_string(), "review.audit".to_string()],
        )
        .expect("merge wave results");

        let content = std::fs::read_to_string(&events_file).expect("read merged events");
        let records: Vec<serde_json::Value> = content
            .lines()
            .map(|line| serde_json::from_str(line).expect("json event"))
            .collect();

        assert_eq!(records.len(), 4, "unexpected merged records: {records:?}");
        assert!(records.iter().any(|record| {
            record["topic"] == "wave.worker.failed"
                && record["payload"]
                    .as_str()
                    .is_some_and(|payload| payload.contains("PTY spawn failed: missing-worker"))
                && record["wave_index"] == 1
        }));
        assert!(records.iter().any(|record| {
            record["topic"] == "review.done"
                && record["payload"]
                    .as_str()
                    .is_some_and(|payload| payload.contains("## Worker 1 (FAILED)"))
        }));
        assert!(records.iter().any(|record| {
            record["topic"] == "review.audit"
                && record["payload"].as_str().is_some_and(|payload| {
                    payload.contains("Error: PTY spawn failed: missing-worker")
                })
        }));
        emit_wave_validation_marker(
            "merge-wave-results:synthetic-failure-events",
            &["error", "synthetic"],
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_get_last_commit_info_returns_none_without_git() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let _cwd = CwdGuard::set(temp_dir.path());
        let missing_git = temp_dir.path().join("git");
        assert!(get_last_commit_info_with_cmd(missing_git.as_os_str()).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn test_get_last_commit_info_reads_last_commit() {
        if Command::new("git").arg("--version").output().is_err() {
            return;
        }

        let temp_dir = tempfile::tempdir().expect("temp dir");
        let repo_root = temp_dir.path();

        Command::new("git")
            .args(["init", "-q"])
            .current_dir(repo_root)
            .status()
            .expect("git init");

        std::fs::write(repo_root.join("README.md"), "hello").expect("write file");
        Command::new("git")
            .args(["add", "."])
            .current_dir(repo_root)
            .status()
            .expect("git add");

        Command::new("git")
            .args([
                "-c",
                "user.name=Test User",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-m",
                "Initial commit",
                "--quiet",
            ])
            .current_dir(repo_root)
            .status()
            .expect("git commit");

        let _cwd = CwdGuard::set(repo_root);
        let info = get_last_commit_info_with_cmd(OsStr::new("git")).expect("commit info");
        assert!(
            info.contains("Initial commit"),
            "unexpected commit info: {info}"
        );
    }

    #[test]
    fn test_process_pending_merges_missing_command_keeps_queue() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let repo_root = temp_dir.path();
        let queue = ralph_core::merge_queue::MergeQueue::new(repo_root);
        queue.enqueue("loop-9999", "merge prompt").expect("enqueue");

        process_pending_merges_with_command(repo_root, OsStr::new("ralph-command-missing-12345"));

        let config_path = repo_root.join(".ralph/merge-loop-config.yml");
        assert!(config_path.exists());
        let entries = queue
            .list_by_state(ralph_core::merge_queue::MergeState::Queued)
            .expect("list queued");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].loop_id, "loop-9999");
    }

    #[test]
    fn test_process_pending_merges_with_empty_queue_no_config_written() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let repo_root = temp_dir.path();
        std::fs::create_dir_all(repo_root.join(".ralph/merge-queue")).expect("queue dir");

        let config_path = repo_root.join(".ralph/merge-loop-config.yml");
        assert!(!config_path.exists());

        process_pending_merges(repo_root);

        assert!(!config_path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn test_process_pending_merges_redirects_subprocess_output_to_log_file() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let repo_root = temp_dir.path();

        // Enqueue a merge entry using the proper API
        let queue = ralph_core::merge_queue::MergeQueue::new(repo_root);
        queue.enqueue("test-loop", "merge prompt").expect("enqueue");

        // Create a fake ralph that writes to both stdout and stderr
        let bin_dir = repo_root.join("bin");
        std::fs::create_dir_all(&bin_dir).expect("bin dir");
        let ralph_path = write_fake_executable(
            &bin_dir,
            "ralph",
            "printf '%s\\n' \"$@\" && echo 'stdout output' && echo 'stderr output' >&2 && sleep 0.1",
        );

        process_pending_merges_with_command(repo_root, ralph_path.as_os_str());

        // Wait for subprocess to finish writing
        let logs_dir = repo_root.join(".ralph/diagnostics/logs");
        let mut log_content = String::new();
        for _ in 0..60 {
            std::thread::sleep(std::time::Duration::from_millis(50));
            if logs_dir.exists()
                && let Ok(entries) = std::fs::read_dir(&logs_dir)
            {
                let log_files: Vec<_> = entries
                    .filter_map(|e| e.ok())
                    .filter(|e| e.file_name().to_string_lossy().starts_with("ralph-merge-"))
                    .collect();
                if !log_files.is_empty()
                    && let Ok(content) = std::fs::read_to_string(log_files[0].path())
                {
                    if content.contains("stdout output") && content.contains("stderr output") {
                        log_content = content;
                        break;
                    }
                    log_content = content;
                }
            }
        }

        assert!(logs_dir.exists(), "diagnostics logs directory should exist");
        assert!(
            log_content.lines().any(|arg| arg == "--exclusive"),
            "{log_content}"
        );
        assert!(
            log_content.contains("stdout output"),
            "log file should contain stdout, got: {log_content}"
        );
        assert!(
            log_content.contains("stderr output"),
            "log file should contain stderr, got: {log_content}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_process_pending_merges_falls_back_to_null_on_log_creation_failure() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let repo_root = temp_dir.path();

        // Block log file creation by placing a regular file where the logs directory would be
        let diagnostics_dir = repo_root.join(".ralph/diagnostics");
        std::fs::create_dir_all(&diagnostics_dir).expect("diagnostics dir");
        std::fs::write(diagnostics_dir.join("logs"), "not a directory").expect("block logs dir");

        // Enqueue a merge entry using the proper API
        let queue = ralph_core::merge_queue::MergeQueue::new(repo_root);
        queue.enqueue("test-loop", "merge prompt").expect("enqueue");

        // Create a fake ralph
        let bin_dir = repo_root.join("bin");
        std::fs::create_dir_all(&bin_dir).expect("bin dir");
        let ralph_path = write_fake_executable(&bin_dir, "ralph", "exit 0");

        // Should not panic even though log file creation fails
        process_pending_merges_with_command(repo_root, ralph_path.as_os_str());
    }

    #[test]
    fn test_resolve_prompt_content_inline_precedence() {
        let mut config = RalphConfig::default();
        config.event_loop.prompt = Some("inline prompt".to_string());
        config.event_loop.prompt_file = "missing.md".to_string();

        let resolved = resolve_prompt_content(&config.event_loop).expect("inline prompt");
        assert_eq!(resolved, "inline prompt");
    }

    #[test]
    fn test_resolve_prompt_content_from_file() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let prompt_path = temp_dir.path().join("PROMPT.md");
        std::fs::write(&prompt_path, "file prompt").expect("write prompt");

        let mut config = RalphConfig::default();
        config.event_loop.prompt = None;
        config.event_loop.prompt_file = prompt_path.to_string_lossy().to_string();

        let resolved = resolve_prompt_content(&config.event_loop).expect("file prompt");
        assert_eq!(resolved, "file prompt");
    }

    #[test]
    fn test_resolve_prompt_content_missing_file_errors() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let missing_path = temp_dir.path().join("missing.md");

        let mut config = RalphConfig::default();
        config.event_loop.prompt = None;
        config.event_loop.prompt_file = missing_path.to_string_lossy().to_string();

        let err = resolve_prompt_content(&config.event_loop).expect_err("missing prompt");
        assert!(
            err.to_string().contains("Prompt file"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn test_resolve_prompt_content_no_prompt_errors() {
        let mut config = RalphConfig::default();
        config.event_loop.prompt = None;
        config.event_loop.prompt_file = String::new();

        let err = resolve_prompt_content(&config.event_loop).expect_err("missing prompt");
        assert!(
            err.to_string().contains("No prompt specified"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn test_log_events_from_output_records_orphan_event() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let log_path = temp_dir.path().join("events.jsonl");
        let mut logger = EventLogger::new(&log_path);

        let mut registry = HatRegistry::new();
        let mut hat = Hat::new("planner", "Planner");
        hat.subscriptions.push(Topic::new("task.start"));
        registry.register(hat);

        let output = "<event topic=\"task.start\">start</event>\n\
<event topic=\"unknown.event\">oops</event>";
        let hat_id = HatId::new("tester");

        log_events_from_output(&mut logger, 1, &hat_id, output, &registry);

        let content = std::fs::read_to_string(&log_path).expect("read events");
        let records: Vec<EventRecord> = content
            .lines()
            .map(|line| serde_json::from_str(line).expect("record"))
            .collect();

        let topics: std::collections::HashSet<String> =
            records.iter().map(|record| record.topic.clone()).collect();
        assert!(topics.contains("task.start"));
        assert!(topics.contains("unknown.event"));
        assert!(topics.contains("event.orphaned"));

        let triggered = records
            .iter()
            .find(|record| record.topic == "task.start")
            .and_then(|record| record.triggered.clone());
        assert_eq!(triggered.as_deref(), Some("planner"));
    }

    #[test]
    fn test_log_iteration_summary_writes_payload() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let log_path = temp_dir.path().join("events.jsonl");
        let mut logger = EventLogger::new(&log_path);

        let metrics = IterationSummaryMetrics {
            duration_ms: 12_345,
            total_cost_usd: 0.0526,
            num_turns: 3,
            input_tokens: 88_000,
            output_tokens: 1_200,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            context_window: 200_000,
            context_tokens: 88_000,
        };

        log_iteration_summary(&mut logger, 42, "claude", metrics);

        let content = std::fs::read_to_string(&log_path).expect("read events");
        let records: Vec<EventRecord> = content
            .lines()
            .map(|line| serde_json::from_str(line).expect("record"))
            .collect();

        assert_eq!(records.len(), 1);
        let record = &records[0];
        assert_eq!(record.topic, "iteration.summary");
        assert_eq!(record.hat, "loop");
        assert_eq!(record.iteration, 42);
        assert!(record.triggered.is_none());
        assert!(record.blocked_count.is_none());

        let payload: serde_json::Value =
            serde_json::from_str(&record.payload).expect("payload json");
        assert_eq!(payload["duration_ms"], 12_345);
        assert_eq!(payload["cost_usd"], 0.0526);
        assert_eq!(payload["num_turns"], 3);
        assert_eq!(payload["input_tokens"], 88_000);
        assert_eq!(payload["output_tokens"], 1_200);
        assert_eq!(payload["cache_read_tokens"], 0);
        assert_eq!(payload["cache_write_tokens"], 0);
        assert_eq!(payload["context_window"], 200_000);
        assert_eq!(payload["context_tokens"], 88_000);
        assert_eq!(payload["context_pct"], 44);
    }

    #[test]
    fn test_log_iteration_summary_suppresses_pct_when_window_zero() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let log_path = temp_dir.path().join("events.jsonl");
        let mut logger = EventLogger::new(&log_path);

        let metrics = IterationSummaryMetrics {
            duration_ms: 1,
            total_cost_usd: 0.0,
            num_turns: 0,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            context_window: 0,
            context_tokens: 0,
        };

        log_iteration_summary(&mut logger, 1, "claude", metrics);

        let content = std::fs::read_to_string(&log_path).expect("read events");
        let record: EventRecord =
            serde_json::from_str(content.lines().next().expect("one line")).expect("record");
        let payload: serde_json::Value =
            serde_json::from_str(&record.payload).expect("payload json");
        assert_eq!(payload["context_window"], 0);
        assert_eq!(payload["context_pct"], 0);
    }

    #[test]
    fn test_log_terminate_event_writes_record() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let log_path = temp_dir.path().join("events.jsonl");
        let mut logger = EventLogger::new(&log_path);

        let event = Event::new("loop.terminate", "done");
        log_terminate_event(&mut logger, 7, &event);

        let content = std::fs::read_to_string(&log_path).expect("read events");
        let records: Vec<EventRecord> = content
            .lines()
            .map(|line| serde_json::from_str(line).expect("record"))
            .collect();

        assert_eq!(records.len(), 1);
        assert_eq!(records[0].topic, "loop.terminate");
        assert_eq!(records[0].hat, "loop");
        assert_eq!(records[0].iteration, 7);
    }

    #[test]
    fn test_check_planning_session_responses_publishes_user_response() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let session_id = format!(
            "session-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("time")
                .as_nanos()
        );

        let mut config = RalphConfig::default();
        config.core.workspace_root = temp_dir.path().to_path_buf();
        let ctx = ralph_core::LoopContext::primary(temp_dir.path().to_path_buf());
        let mut event_loop = EventLoop::with_context(config, ctx.clone());

        let conversation_path = ctx.planning_conversation_path(&session_id);
        std::fs::create_dir_all(conversation_path.parent().expect("parent"))
            .expect("create conversation dir");

        let prompt_entry = ConversationEntry {
            entry_type: ConversationType::UserPrompt,
            id: "prompt-1".to_string(),
            text: "Which option?".to_string(),
            ts: "2026-01-31T00:00:00Z".to_string(),
        };
        let response_entry = ConversationEntry {
            entry_type: ConversationType::UserResponse,
            id: "response-1".to_string(),
            text: "Option A".to_string(),
            ts: "2026-01-31T00:00:01Z".to_string(),
        };
        let conversation = format!(
            "{}\n{}\n",
            serde_json::to_string(&prompt_entry).expect("serialize prompt"),
            serde_json::to_string(&response_entry).expect("serialize response")
        );
        std::fs::write(&conversation_path, conversation).expect("write conversation");

        let published = std::sync::Arc::new(Mutex::new(Vec::new()));
        let published_clone = std::sync::Arc::clone(&published);
        event_loop
            .bus()
            .add_observer(move |event| published_clone.lock().unwrap().push(event.clone()));

        check_planning_session_responses_for_session(&mut event_loop, &session_id)
            .expect("check responses");
        {
            let events = published.lock().unwrap();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].topic.as_str(), "user.response");
            assert!(events[0].payload.contains("response-1"));
        }

        check_planning_session_responses_for_session(&mut event_loop, &session_id)
            .expect("dedup responses");
        let events = published.lock().unwrap();
        assert_eq!(events.len(), 1);
    }

    #[test]
    fn test_check_planning_session_responses_for_session_no_context_is_ok() {
        let config = RalphConfig::default();
        let mut event_loop = EventLoop::new(config);

        let published = std::sync::Arc::new(Mutex::new(Vec::new()));
        let published_clone = std::sync::Arc::clone(&published);
        event_loop
            .bus()
            .add_observer(move |event| published_clone.lock().unwrap().push(event.clone()));

        check_planning_session_responses_for_session(&mut event_loop, "session-no-context")
            .expect("check responses");

        assert!(published.lock().unwrap().is_empty());
    }

    #[test]
    fn test_check_planning_session_responses_skips_invalid_json() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let session_id = format!(
            "session-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("time")
                .as_nanos()
        );

        let mut config = RalphConfig::default();
        config.core.workspace_root = temp_dir.path().to_path_buf();
        let ctx = ralph_core::LoopContext::primary(temp_dir.path().to_path_buf());
        let mut event_loop = EventLoop::with_context(config, ctx.clone());

        let conversation_path = ctx.planning_conversation_path(&session_id);
        std::fs::create_dir_all(conversation_path.parent().expect("parent"))
            .expect("create conversation dir");

        let prompt_entry = ConversationEntry {
            entry_type: ConversationType::UserPrompt,
            id: "prompt-1".to_string(),
            text: "Choose one".to_string(),
            ts: "2026-01-31T00:00:00Z".to_string(),
        };
        let conversation = format!(
            "not-json\n{}\n",
            serde_json::to_string(&prompt_entry).expect("serialize prompt")
        );
        std::fs::write(&conversation_path, conversation).expect("write conversation");

        let published = std::sync::Arc::new(Mutex::new(Vec::new()));
        let published_clone = std::sync::Arc::clone(&published);
        event_loop
            .bus()
            .add_observer(move |event| published_clone.lock().unwrap().push(event.clone()));

        check_planning_session_responses_for_session(&mut event_loop, &session_id)
            .expect("check responses");

        assert!(published.lock().unwrap().is_empty());
    }

    #[test]
    fn test_recover_late_events_before_fallback_routes_pending_work() {
        use std::io::Write;

        let temp_dir = tempfile::tempdir().expect("temp dir");
        let yaml = r#"
hats:
  investigator:
    name: "Investigator"
    triggers: ["debug.start", "hypothesis.rejected", "hypothesis.confirmed", "fix.verified"]
    publishes: ["hypothesis.test", "fix.propose", "DEBUG_COMPLETE"]
  tester:
    name: "Tester"
    triggers: ["hypothesis.test"]
    publishes: ["hypothesis.confirmed", "hypothesis.rejected"]
"#;
        let (mut event_loop, loop_ctx) =
            dispatch_test_event_loop_from_yaml_with_context(temp_dir.path(), yaml);
        let events_path = loop_ctx.events_path();
        std::fs::create_dir_all(events_path.parent().expect("events path parent"))
            .expect("create events directory");

        let mut events_file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&events_path)
            .expect("open events file");
        writeln!(
            events_file,
            r#"{{"topic":"hypothesis.test","payload":"Race condition suspected","ts":"2026-03-08T00:00:00Z"}}"#
        )
        .expect("write late event");
        events_file.flush().expect("flush late event");

        let outcome =
            recover_late_events_before_fallback(&mut event_loop).expect("recover late events");
        assert_eq!(outcome, LateEventRecovery::PendingWork);
        assert_eq!(
            event_loop.next_hat().map(|hat| hat.as_str()),
            Some("ralph"),
            "late downstream work should route the next iteration to Ralph in multi-hat mode"
        );

        let tester_id = HatId::new("tester");
        let tester_pending = event_loop
            .bus()
            .peek_pending(&tester_id)
            .cloned()
            .unwrap_or_default();
        assert_eq!(tester_pending.len(), 1);
        assert_eq!(tester_pending[0].topic.as_str(), "hypothesis.test");
    }

    #[test]
    fn test_recover_late_events_before_fallback_honors_completion() {
        use std::io::Write;

        let temp_dir = tempfile::tempdir().expect("temp dir");
        let (mut event_loop, loop_ctx) = dispatch_test_event_loop_with_context(temp_dir.path());
        let events_path = loop_ctx.events_path();
        std::fs::create_dir_all(events_path.parent().expect("events path parent"))
            .expect("create events directory");

        let mut events_file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&events_path)
            .expect("open events file");
        writeln!(
            events_file,
            r#"{{"topic":"LOOP_COMPLETE","payload":"done","ts":"2026-03-08T00:00:00Z"}}"#
        )
        .expect("write completion event");
        events_file.flush().expect("flush completion event");

        let outcome =
            recover_late_events_before_fallback(&mut event_loop).expect("recover completion");
        assert_eq!(
            outcome,
            LateEventRecovery::Terminate(TerminationReason::CompletionPromise)
        );
    }

    #[test]
    fn test_recover_late_events_before_fallback_polls_for_delayed_completion() {
        use std::io::Write;

        let temp_dir = tempfile::tempdir().expect("temp dir");
        let (mut event_loop, loop_ctx) = dispatch_test_event_loop_with_context(temp_dir.path());
        let events_path = loop_ctx.events_path();
        std::fs::create_dir_all(events_path.parent().expect("events path parent"))
            .expect("create events directory");

        let delayed_events_path = events_path.clone();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            let mut events_file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&delayed_events_path)
                .expect("open delayed events file");
            writeln!(
                events_file,
                r#"{{"topic":"LOOP_COMPLETE","payload":"done","ts":"2026-03-08T00:00:00Z"}}"#
            )
            .expect("write delayed completion event");
            events_file.flush().expect("flush delayed completion event");
        });

        let outcome =
            recover_late_events_before_fallback(&mut event_loop).expect("recover completion");
        writer.join().expect("join delayed event writer");

        assert_eq!(
            outcome,
            LateEventRecovery::Terminate(TerminationReason::CompletionPromise)
        );
    }

    #[test]
    fn test_recover_expected_emit_after_output_polls_for_delayed_completion() {
        use std::io::Write;

        let temp_dir = tempfile::tempdir().expect("temp dir");
        let (mut event_loop, loop_ctx) = dispatch_test_event_loop_with_context(temp_dir.path());
        let events_path = loop_ctx.events_path();
        std::fs::create_dir_all(events_path.parent().expect("events path parent"))
            .expect("create events directory");

        let delayed_events_path = events_path.clone();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            let mut events_file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&delayed_events_path)
                .expect("open delayed events file");
            writeln!(
                events_file,
                r#"{{"topic":"LOOP_COMPLETE","payload":"done","ts":"2026-03-08T00:00:00Z"}}"#
            )
            .expect("write delayed completion event");
            events_file.flush().expect("flush delayed completion event");
        });

        let outcome =
            recover_expected_emit_after_output(&mut event_loop).expect("recover expected emit");
        writer.join().expect("join delayed event writer");

        assert_eq!(
            outcome,
            LateEventRecovery::Terminate(TerminationReason::CompletionPromise)
        );
    }

    #[test]
    fn test_resolve_display_hat_for_execution_prefers_prompt_selected_hat_for_ralph() {
        let yaml = r#"
hats:
  investigator:
    name: "Investigator"
    triggers: ["debug.start", "hypothesis.confirmed"]
  tester:
    name: "Tester"
    triggers: ["hypothesis.test"]
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).expect("yaml config");
        let mut event_loop = EventLoop::new(config);

        event_loop
            .bus()
            .publish(Event::new("hypothesis.test", "Test the hypothesis"));
        event_loop
            .build_prompt(&HatId::new("ralph"))
            .expect("prompt should build");

        let display_hat = resolve_display_hat_for_execution(
            &event_loop,
            &HatId::new("ralph"),
            &HatId::new("investigator"),
        );

        assert_eq!(display_hat.as_str(), "tester");
    }

    #[test]
    fn test_resolve_display_hat_for_execution_ignores_targeted_task_resume_noise() {
        let yaml = r#"
hats:
  investigator:
    name: "Investigator"
    triggers: ["task.resume", "debug.start", "hypothesis.confirmed"]
  tester:
    name: "Tester"
    triggers: ["hypothesis.test"]
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).expect("yaml config");
        let mut event_loop = EventLoop::new(config);

        event_loop
            .bus()
            .publish(Event::new("task.resume", "Recovery").with_target("investigator"));
        event_loop
            .bus()
            .publish(Event::new("hypothesis.test", "Test the hypothesis"));
        event_loop
            .build_prompt(&HatId::new("ralph"))
            .expect("prompt should build");

        let display_hat = resolve_display_hat_for_execution(
            &event_loop,
            &HatId::new("ralph"),
            &HatId::new("investigator"),
        );

        assert_eq!(display_hat.as_str(), "tester");
    }

    #[test]
    fn test_resolve_display_hat_for_execution_prefers_downstream_event_over_start_event() {
        let yaml = r#"
hats:
  investigator:
    name: "Investigator"
    triggers: ["debug.start", "hypothesis.confirmed"]
  tester:
    name: "Tester"
    triggers: ["hypothesis.test"]
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).expect("yaml config");
        let mut event_loop = EventLoop::new(config);

        event_loop
            .bus()
            .publish(Event::new("debug.start", "Investigate the bug"));
        event_loop
            .bus()
            .publish(Event::new("hypothesis.test", "Test the hypothesis"));
        event_loop
            .build_prompt(&HatId::new("ralph"))
            .expect("prompt should build");

        let display_hat = resolve_display_hat_for_execution(
            &event_loop,
            &HatId::new("ralph"),
            &HatId::new("investigator"),
        );

        assert_eq!(display_hat.as_str(), "tester");
    }

    #[test]
    fn test_resolve_display_hat_for_execution_keeps_explicit_non_ralph_hat() {
        let event_loop = EventLoop::new(RalphConfig::default());

        let display_hat = resolve_display_hat_for_execution(
            &event_loop,
            &HatId::new("fixer"),
            &HatId::new("investigator"),
        );

        assert_eq!(display_hat.as_str(), "fixer");
    }

    #[test]
    fn test_output_mentions_ralph_emit_detects_tool_call_output() {
        assert!(output_mentions_ralph_emit(
            r#"[Tool] Bash: ralph emit "hypothesis.test" "payload""#
        ));
        assert!(!output_mentions_ralph_emit("[Tool] Bash: cargo test"));
    }

    // ─────────────────────────────────────────────────────────────────────────
    // Hat `model:` reaches the backend command line.
    // ─────────────────────────────────────────────────────────────────────────

    const MODEL_CONFIG: &str = r#"
cli:
  backend: claude
  model: claude-opus-5-5
hats:
  planner:
    name: Planner
    description: Planner hat
    triggers: ["plan.start"]
    publishes: ["plan.done"]
    model: claude-fable-5-2
    instructions: plan
  builder:
    name: Builder
    description: Builder hat
    triggers: ["build.start"]
    publishes: ["build.done"]
    instructions: build
  reviewer:
    name: Reviewer
    description: Reviewer hat
    triggers: ["review.start"]
    publishes: ["review.done"]
    backend: codex
    model: gpt-review
    instructions: review
  pinned_backend:
    name: Pinned Backend
    description: Pinned Backend hat
    triggers: ["pin.a"]
    publishes: ["pin.done"]
    backend:
      type: claude
      args: ["--model", "X"]
    model: "Y"
    instructions: pinned
  pinned_args:
    name: Pinned Args
    description: Pinned Args hat
    triggers: ["pin.b"]
    publishes: ["pin.done"]
    backend_args: ["--model", "X"]
    model: "Y"
    instructions: pinned
  drafter:
    name: Drafter
    description: Drafter hat
    triggers: ["draft.start"]
    publishes: ["draft.done"]
    backend: gemini
    model: claude-fable-5-2
    instructions: draft
"#;

    fn load_model_config(yaml: &str) -> RalphConfig {
        let mut config = RalphConfig::parse_yaml(yaml).expect("config parses");
        config.normalize();
        config.validate().expect("config validates");
        config
    }

    /// The argv the hat's iteration would launch, resolved the way the loop does.
    fn hat_launch_args(config: &RalphConfig, hat_id: &str) -> Vec<String> {
        let global = CliBackend::from_config(&config.cli).expect("global backend");
        let (backend, _) =
            resolve_hat_backend(hat_id, config.hats.get(hat_id), &config.cli, &global)
                .expect("hat backend resolves");
        backend.build_command("prompt", false).1
    }

    fn arg_after<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .map(String::as_str)
    }

    fn count(args: &[String], value: &str) -> usize {
        args.iter().filter(|a| *a == value).count()
    }

    #[test]
    fn test_hat_model_reaches_claude_and_codex_command_lines() {
        let config = load_model_config(MODEL_CONFIG);
        assert_eq!(
            config.hats["planner"].model.as_deref(),
            Some("claude-fable-5-2")
        );
        assert_eq!(config.cli.model.as_deref(), Some("claude-opus-5-5"));

        let planner = hat_launch_args(&config, "planner");
        assert_eq!(arg_after(&planner, "--model"), Some("claude-fable-5-2"));
        assert_eq!(count(&planner, "--model"), 1, "{planner:?}");
        assert_eq!(count(&planner, "claude-opus-5-5"), 0, "{planner:?}");

        // No hat-level model: cli.model applies.
        let builder = hat_launch_args(&config, "builder");
        assert_eq!(arg_after(&builder, "--model"), Some("claude-opus-5-5"));
        assert_eq!(count(&builder, "--model"), 1, "{builder:?}");

        let reviewer = hat_launch_args(&config, "reviewer");
        assert_eq!(arg_after(&reviewer, "-m"), Some("gpt-review"));
        assert_eq!(count(&reviewer, "-m"), 1, "{reviewer:?}");
        assert!(!reviewer.iter().any(|a| a == "--model"), "{reviewer:?}");
    }

    #[test]
    fn test_explicit_model_flag_in_hat_args_wins_over_model_field() {
        let config = load_model_config(MODEL_CONFIG);
        for hat in ["pinned_backend", "pinned_args"] {
            let args = hat_launch_args(&config, hat);
            assert_eq!(count(&args, "--model"), 1, "{hat}: {args:?}");
            assert_eq!(arg_after(&args, "--model"), Some("X"), "{hat}: {args:?}");
            assert!(
                !args
                    .iter()
                    .any(|a| a.contains('Y') || a == "claude-opus-5-5"),
                "{hat}: {args:?}"
            );
        }
    }

    #[test]
    fn test_model_on_backend_without_model_flag_leaves_args_unchanged() {
        let config = load_model_config(MODEL_CONFIG);
        let args = hat_launch_args(&config, "drafter");
        let (_, plain, _, _) = CliBackend::gemini().build_command("prompt", false);
        assert_eq!(args, plain);
    }

    #[test]
    fn test_no_model_anywhere_adds_no_model_flag() {
        let config = load_model_config(
            "hats:\n  builder:\n    name: Builder\n    description: Builds\n    triggers: [\"b\"]\n    publishes: [\"d\"]\n    instructions: x\n",
        );
        let args = hat_launch_args(&config, "builder");
        assert!(!args.iter().any(|a| a == "--model"), "{args:?}");
    }

    /// A wave worker launches with its hat's model (else cli.model), and an
    /// explicit flag in its `backend_args` still wins.
    #[cfg(unix)]
    #[tokio::test]
    async fn test_wave_worker_launches_with_hat_model() {
        let body = invocation_capture_backend_body("wave model ok");
        let _fake = install_fake_path_backends(&[("claude", body.as_str())]);
        let cli = ralph_core::CliConfig {
            model: Some("claude-opus-5-5".to_string()),
            ..ralph_core::CliConfig::default()
        };

        for (hat_model, backend_args, expected) in [
            (Some("claude-fable-5-2"), None, "claude-fable-5-2"),
            (None, None, "claude-opus-5-5"),
            (
                Some("Y"),
                Some(vec!["--model".to_string(), "X".to_string()]),
                "X",
            ),
        ] {
            let temp_dir = tempfile::tempdir().expect("temp dir");
            let capture_path = temp_dir.path().join("wave-w-test-0.jsonl.capture");
            let events_file = temp_dir.path().join("events.jsonl");
            let mut wave =
                make_test_wave_with_payloads(vec!["review.done".to_string()], 30, &["ROLE: model"]);
            wave.hat_config.backend = Some(ralph_core::HatBackend::Named("claude".to_string()));
            wave.hat_config.model = hat_model.map(String::from);
            wave.hat_config.backend_args = backend_args;

            let completed = execute_wave(
                &wave,
                &missing_global_wave_backend(),
                &cli,
                wave_per_worker_secs(&wave),
                None,
                &events_file,
                false,
                false,
                None,
                None,
            )
            .await
            .expect("wave execution");
            assert_single_success(&completed, "wave model ok");
            let captured: CapturedWaveInvocation = serde_json::from_str(
                &std::fs::read_to_string(&capture_path).expect("read captured invocation"),
            )
            .expect("parse captured invocation");
            assert_eq!(count(&captured.args, "--model"), 1, "{:?}", captured.args);
            assert_eq!(
                arg_after(&captured.args, "--model"),
                Some(expected),
                "{:?}",
                captured.args
            );
        }
    }

    fn make_default_publishes_test_loop() -> EventLoop {
        let yaml = r#"
event_loop:
  starting_event: "work.start"
  enforce_hat_scope: true
hats:
  builder:
    name: "Builder"
    triggers: ["work.start"]
    publishes: ["verify.ready"]
    default_publishes: "verify.ready"
  verify_gate:
    name: "Verify Gate"
    triggers: ["verify.ready"]
    publishes: ["checks.green"]
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).expect("parse yaml");
        EventLoop::new(config)
    }

    #[test]
    fn test_maybe_inject_default_publishes_suppresses_on_nonzero_exit() {
        let mut event_loop = make_default_publishes_test_loop();
        let builder = HatId::new("builder");
        event_loop.process_output(&HatId::new("ralph"), "", false);

        let injected =
            maybe_inject_default_publishes(&mut event_loop, &builder, false, false, false);
        assert!(
            !injected,
            "non-zero backend exit without events must suppress default_publishes"
        );
        assert!(
            !event_loop.has_pending_events(),
            "suppressed default_publishes must not enqueue verify.ready"
        );
    }

    #[test]
    fn test_maybe_inject_default_publishes_injects_on_zero_exit_without_events() {
        let mut event_loop = make_default_publishes_test_loop();
        let builder = HatId::new("builder");
        event_loop.process_output(&HatId::new("ralph"), "", true);

        let injected =
            maybe_inject_default_publishes(&mut event_loop, &builder, true, false, false);
        assert!(
            injected,
            "exit 0 without events should still inject default_publishes"
        );
        assert!(event_loop.has_pending_events());
        assert_eq!(event_loop.get_active_hat_id().as_str(), "verify_gate");
    }

    #[test]
    fn test_maybe_inject_default_publishes_skips_when_events_or_waves_present() {
        let mut event_loop = make_default_publishes_test_loop();
        let builder = HatId::new("builder");

        assert!(!maybe_inject_default_publishes(
            &mut event_loop,
            &builder,
            true,
            true,
            false
        ));
        assert!(!maybe_inject_default_publishes(
            &mut event_loop,
            &builder,
            true,
            false,
            true
        ));
        assert!(!event_loop.has_pending_events());
    }
}

#[cfg(all(test, unix))]
mod swarm_v3_chaos_tests {
    use super::*;
    use ralph_core::{
        AggregateConfig, AggregateMode, IsolationMode, ScaleConfig, SwarmTrailStore, TrailKind,
    };
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    fn write_exec_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write script");
        let mut perms = std::fs::metadata(&path).expect("metadata").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).expect("chmod");
        path
    }

    fn custom_text_backend(script: &Path) -> CliBackend {
        CliBackend {
            command: script.display().to_string(),
            args: vec![],
            prompt_mode: ralph_adapters::PromptMode::Arg,
            prompt_flag: None,
            output_format: BackendOutputFormat::Text,
            env_vars: vec![],
        }
    }

    fn make_wave(
        wave_id: &str,
        payloads: &[&str],
        concurrency: u32,
        isolation: IsolationMode,
        disallowed_tools: Vec<&str>,
    ) -> ralph_core::DetectedWave {
        let total = payloads.len() as u32;
        let events = payloads
            .iter()
            .enumerate()
            .map(|(i, p)| ralph_core::Event {
                topic: "work.item".to_string(),
                payload: Some((*p).to_string()),
                ts: chrono::Utc::now().to_rfc3339(),
                wave_id: Some(wave_id.to_string()),
                wave_index: Some(i as u32),
                wave_total: Some(total),
            })
            .collect();
        ralph_core::DetectedWave {
            wave_id: wave_id.to_string(),
            target_hat: "worker".into(),
            hat_config: ralph_core::HatConfig {
                name: "Worker".to_string(),
                description: Some("Chaos test worker".to_string()),
                triggers: vec!["work.item".to_string()],
                publishes: vec!["work.done".to_string()],
                instructions: "Process work.".to_string(),
                extra_instructions: vec![],
                backend: None,
                backend_args: None,
                effort: None,
                model: None,
                default_publishes: None,
                max_activations: None,
                scratchpad: None,
                disallowed_tools: disallowed_tools.into_iter().map(String::from).collect(),
                timeout: Some(15),
                concurrency,
                max_in_flight: None,
                token_budget: None,
                wall_budget_secs: None,
                scale: None,
                isolation,
                requires_seen: vec![],
                aggregate: None,
                run: None,
            },
            events,
            total,
        }
    }

    fn init_git_repo(dir: &Path) {
        let run = |args: &[&str]| {
            let out = Command::new("git")
                .args(args)
                .current_dir(dir)
                .output()
                .expect("git");
            assert!(
                out.status.success(),
                "git {args:?} failed: {:?}",
                out.stderr
            );
        };
        run(&["init", "-b", "main"]);
        run(&["config", "user.name", "Test"]);
        run(&["config", "user.email", "test@localhost"]);
        std::fs::write(dir.join("base.txt"), "base\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-m", "init"]);
    }

    async fn wait_for_pid_dead(pid: i32) {
        let deadline = std::time::Instant::now() + Duration::from_secs(4);
        while std::time::Instant::now() < deadline {
            let alive = nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok();
            if !alive {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("grandchild PID {pid} is still alive after group SIGKILL");
    }

    #[tokio::test]
    async fn test_chaos_aggregate_timeout_preserves_completed_and_kills_sigterm_immune_grandchild()
    {
        let tmp = tempfile::TempDir::new().unwrap();
        let pid_file = tmp.path().join("grandchild.pid");
        let script = write_exec_script(
            tmp.path(),
            "worker.sh",
            &format!(
                r#"if [ "$RALPH_WAVE_INDEX" = "0" ]; then
  printf '{{"topic":"work.done","payload":"fast-ok","ts":"2026-01-01T00:00:00Z"}}\n' >> "$RALPH_EVENTS_FILE"
  exit 0
fi
(trap '' TERM; sleep 60) &
echo $! > "{}"
trap '' TERM
sleep 60"#,
                pid_file.display()
            ),
        );
        let wave = make_wave(
            "timeout1",
            &["fast", "slow"],
            2,
            IsolationMode::Auto,
            vec![],
        );
        let opts = crate::swarm_runner::WaveExecutionOptions {
            workspace_root: tmp.path().to_path_buf(),
            trail_store: Some(SwarmTrailStore::new(tmp.path())),
            ..Default::default()
        };
        let completed = execute_wave_with_options(
            &wave,
            &custom_text_backend(&script),
            &ralph_core::CliConfig::default(),
            15,
            Some(Duration::from_secs(1)),
            &tmp.path().join(".ralph/events.jsonl"),
            false,
            false,
            None,
            None,
            opts,
        )
        .await
        .unwrap();

        assert_eq!(
            completed.results.len(),
            1,
            "completed worker 0 must be preserved"
        );
        assert_eq!(completed.results[0].index, 0);
        assert_eq!(completed.results[0].events[0].payload.as_str(), "fast-ok");
        assert_eq!(completed.failures.len(), 1);
        assert_eq!(completed.failures[0].index, 1);

        let pid: i32 = std::fs::read_to_string(&pid_file)
            .expect("grandchild pid file")
            .trim()
            .parse()
            .expect("pid integer");
        wait_for_pid_dead(pid).await;
    }

    #[tokio::test]
    async fn test_chaos_quorum_returns_early_and_kills_straggler() {
        let tmp = tempfile::TempDir::new().unwrap();
        let pid_file = tmp.path().join("straggler.pid");
        let script = write_exec_script(
            tmp.path(),
            "quorum.sh",
            &format!(
                r#"if [ "$RALPH_WAVE_INDEX" = "2" ]; then
  (trap '' TERM; sleep 60) &
  echo $! > "{}"
  sleep 60
fi
printf '{{"topic":"work.done","payload":"ok-%s","ts":"2026-01-01T00:00:00Z"}}\n' "$RALPH_WAVE_INDEX" >> "$RALPH_EVENTS_FILE"
exit 0"#,
                pid_file.display()
            ),
        );
        let wave = make_wave("quorum1", &["a", "b", "c"], 3, IsolationMode::Auto, vec![]);
        let opts = crate::swarm_runner::WaveExecutionOptions {
            workspace_root: tmp.path().to_path_buf(),
            aggregate_config: Some(AggregateConfig {
                mode: AggregateMode::Quorum {
                    min: 2,
                    cancel_remaining: true,
                },
                timeout: 15,
            }),
            ..Default::default()
        };
        let start = std::time::Instant::now();
        let completed = execute_wave_with_options(
            &wave,
            &custom_text_backend(&script),
            &ralph_core::CliConfig::default(),
            15,
            Some(Duration::from_secs(15)),
            &tmp.path().join(".ralph/events.jsonl"),
            false,
            false,
            None,
            None,
            opts,
        )
        .await
        .unwrap();

        assert!(
            start.elapsed() < Duration::from_secs(8),
            "quorum must exit early"
        );
        assert_eq!(completed.results.len(), 2);
        if pid_file.exists() {
            let pid: i32 = std::fs::read_to_string(&pid_file)
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            wait_for_pid_dead(pid).await;
        }
    }

    #[tokio::test]
    async fn test_chaos_veto_on_fail_cancels_sibling() {
        let tmp = tempfile::TempDir::new().unwrap();
        let meta_tmp = tempfile::TempDir::new().unwrap();
        let pid_file = meta_tmp.path().join("sibling.pid");
        let script = write_exec_script(
            meta_tmp.path(),
            "veto.sh",
            &format!(
                r#"if [ "$RALPH_WAVE_INDEX" = "0" ]; then
  printf '{{"topic":"verify.rejected","payload":"repro exit=1","ts":"2026-01-01T00:00:00Z"}}\n' >> "$RALPH_EVENTS_FILE"
  exit 0
fi
(trap '' TERM; sleep 60) &
echo $! > "{}"
sleep 60"#,
                pid_file.display()
            ),
        );
        init_git_repo(tmp.path());
        let wave = make_wave(
            "veto1",
            &["probe-a", "probe-b"],
            2,
            IsolationMode::ReadOnly,
            vec!["Edit", "Write"],
        );
        let opts = crate::swarm_runner::WaveExecutionOptions {
            workspace_root: tmp.path().to_path_buf(),
            aggregate_config: Some(AggregateConfig {
                mode: AggregateMode::VetoOnFail {
                    cancel_remaining: true,
                },
                timeout: 15,
            }),
            ..Default::default()
        };
        let start = std::time::Instant::now();
        let completed = execute_wave_with_options(
            &wave,
            &custom_text_backend(&script),
            &ralph_core::CliConfig::default(),
            15,
            Some(Duration::from_secs(15)),
            &tmp.path().join(".ralph/events.jsonl"),
            false,
            false,
            None,
            None,
            opts,
        )
        .await
        .unwrap();

        assert!(
            start.elapsed() < Duration::from_secs(8),
            "veto_on_fail must cancel sibling"
        );
        assert!(
            completed
                .results
                .iter()
                .flat_map(|r| &r.events)
                .any(|e| e.topic.as_str() == "verify.rejected")
        );
        if pid_file.exists() {
            let pid: i32 = std::fs::read_to_string(&pid_file)
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            wait_for_pid_dead(pid).await;
        }
    }

    #[tokio::test]
    async fn test_chaos_first_verified_picks_winner_merges_and_cleans_worktrees() {
        let tmp = tempfile::TempDir::new().unwrap();
        init_git_repo(tmp.path());
        let script = write_exec_script(
            tmp.path(),
            "race.sh",
            r#"if [ "$RALPH_WAVE_INDEX" = "0" ]; then
  echo "winner" > winner.txt
  printf '{"topic":"work.done","payload":"cand-0","ts":"2026-01-01T00:00:00Z"}\n' >> "$RALPH_EVENTS_FILE"
  exit 0
fi
sleep 10
echo "loser" > loser.txt
exit 0"#,
        );
        let wave = make_wave(
            "race1",
            &["cand-0", "cand-1"],
            2,
            IsolationMode::Worktree,
            vec![],
        );
        let opts = crate::swarm_runner::WaveExecutionOptions {
            workspace_root: tmp.path().to_path_buf(),
            aggregate_config: Some(AggregateConfig {
                mode: AggregateMode::FirstVerified {
                    gate: vec!["test".into(), "-f".into(), "winner.txt".into()],
                    cancel_remaining: true,
                },
                timeout: 15,
            }),
            ..Default::default()
        };
        let start = std::time::Instant::now();
        let completed = execute_wave_with_options(
            &wave,
            &custom_text_backend(&script),
            &ralph_core::CliConfig::default(),
            15,
            Some(Duration::from_secs(15)),
            &tmp.path().join(".ralph/events.jsonl"),
            false,
            false,
            None,
            None,
            opts,
        )
        .await
        .unwrap();

        assert!(start.elapsed() < Duration::from_secs(8));
        assert!(
            tmp.path().join("winner.txt").exists(),
            "winning worktree must merge"
        );
        assert!(
            !tmp.path().join("loser.txt").exists(),
            "losing worktree must not merge"
        );
        assert_eq!(completed.results.len(), 1);
        let wt_dir = tmp.path().join(".worktrees");
        let remaining = if wt_dir.exists() {
            std::fs::read_dir(&wt_dir).unwrap().count()
        } else {
            0
        };
        assert_eq!(remaining, 0, "ephemeral worktrees must be cleaned up");
    }

    #[tokio::test]
    async fn test_chaos_read_only_catches_dirty_file_mutation() {
        let tmp = tempfile::TempDir::new().unwrap();
        init_git_repo(tmp.path());
        let script = write_exec_script(
            tmp.path(),
            "dirty.sh",
            r#"echo "oops" > stray.txt
printf '{"topic":"work.done","payload":"ok","ts":"2026-01-01T00:00:00Z"}\n' >> "$RALPH_EVENTS_FILE"
exit 0"#,
        );
        let wave = make_wave(
            "ro1",
            &["check"],
            2,
            IsolationMode::ReadOnly,
            vec!["Edit", "Write"],
        );
        let opts = crate::swarm_runner::WaveExecutionOptions {
            workspace_root: tmp.path().to_path_buf(),
            ..Default::default()
        };
        let completed = execute_wave_with_options(
            &wave,
            &custom_text_backend(&script),
            &ralph_core::CliConfig::default(),
            10,
            Some(Duration::from_secs(10)),
            &tmp.path().join(".ralph/events.jsonl"),
            false,
            false,
            None,
            None,
            opts,
        )
        .await
        .unwrap();

        assert_eq!(completed.failures.len(), 1);
        assert!(
            completed
                .results
                .iter()
                .flat_map(|r| &r.events)
                .any(|e| e.topic.as_str() == "worker.scope_violation")
        );
    }

    #[tokio::test]
    async fn test_chaos_read_only_catches_already_dirty_tracked_file_and_fails_closed_without_git()
    {
        // 1. Mutating an already-dirty tracked file (same git status ` M base.txt`) MUST trigger scope_violation.
        let tmp = tempfile::TempDir::new().unwrap();
        init_git_repo(tmp.path());
        std::fs::write(tmp.path().join("base.txt"), "pre-existing dirty edit\n").unwrap();
        let script = write_exec_script(
            tmp.path(),
            "mutate_dirty.sh",
            r#"echo "mutated again during read_only wave" > base.txt
printf '{"topic":"work.done","payload":"ok","ts":"2026-01-01T00:00:00Z"}\n' >> "$RALPH_EVENTS_FILE"
exit 0"#,
        );
        let wave = make_wave(
            "ro-dirty",
            &["check"],
            2,
            IsolationMode::ReadOnly,
            vec!["Edit", "Write"],
        );
        let opts = crate::swarm_runner::WaveExecutionOptions {
            workspace_root: tmp.path().to_path_buf(),
            ..Default::default()
        };
        let completed = execute_wave_with_options(
            &wave,
            &custom_text_backend(&script),
            &ralph_core::CliConfig::default(),
            10,
            Some(Duration::from_secs(10)),
            &tmp.path().join(".ralph/events.jsonl"),
            false,
            false,
            None,
            None,
            opts,
        )
        .await
        .unwrap();
        assert_eq!(completed.failures.len(), 1);
        assert!(
            completed
                .results
                .iter()
                .flat_map(|r| &r.events)
                .any(|e| e.topic.as_str() == "worker.scope_violation"
                    && e.payload.contains("base.txt")),
            "mutating already-dirty tracked file must trigger worker.scope_violation: {completed:?}"
        );

        // 2. Non-git workspace MUST fail closed before launching workers.
        let non_git = tempfile::TempDir::new().unwrap();
        let marker = non_git.path().join("ran.txt");
        let guard_script = write_exec_script(
            non_git.path(),
            "should_not_run.sh",
            &format!("touch '{}'\nexit 0", marker.display()),
        );
        let completed_nogit = execute_wave_with_options(
            &make_wave(
                "ro-nogit",
                &["check"],
                2,
                IsolationMode::ReadOnly,
                vec!["Edit", "Write"],
            ),
            &custom_text_backend(&guard_script),
            &ralph_core::CliConfig::default(),
            10,
            Some(Duration::from_secs(10)),
            &non_git.path().join(".ralph/events.jsonl"),
            false,
            false,
            None,
            None,
            crate::swarm_runner::WaveExecutionOptions {
                workspace_root: non_git.path().to_path_buf(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(!marker.exists(), "worker must not run when snapshot fails");
        assert_eq!(completed_nogit.failures.len(), 1);
        assert!(
            completed_nogit
                .results
                .iter()
                .flat_map(|r| &r.events)
                .any(|e| e.topic.as_str() == "worker.scope_violation")
        );
    }

    #[tokio::test]
    async fn test_chaos_first_verified_rejects_blocked_candidate_via_exit_code_gate() {
        let tmp = tempfile::TempDir::new().unwrap();
        init_git_repo(tmp.path());
        std::fs::write(
            tmp.path().join(".gitignore"),
            "node_modules/\n.ralph/\n.worktrees/\n",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("AGENTS.md"),
            "# AGENTS\n- Stack: Node\n- Test: npm test\n",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("package.json"),
            r#"{"name":"fv-demo","type":"module","scripts":{"test":"node --test"}}"#,
        )
        .unwrap();
        std::fs::create_dir_all(tmp.path().join("src")).unwrap();
        std::fs::create_dir_all(tmp.path().join("test")).unwrap();
        std::fs::write(
            tmp.path().join("src/index.mjs"),
            "export const ok = true;\n",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("test/index.test.mjs"),
            "import test from 'node:test';\nimport assert from 'node:assert/strict';\ntest('ok', () => assert.equal(1, 1));\n",
        )
        .unwrap();
        std::process::Command::new("git")
            .args(["add", "-A"])
            .current_dir(tmp.path())
            .status()
            .unwrap();
        std::process::Command::new("git")
            .args(["commit", "-q", "-m", "fixture"])
            .current_dir(tmp.path())
            .status()
            .unwrap();

        let script = write_exec_script(
            tmp.path(),
            "fv_blocked.sh",
            r#"echo "blocked-$RALPH_WAVE_INDEX" > cand.txt
printf 'import test from "node:test"; test("s", (t) => t.skip("blocked"));\n' > test/skip.test.mjs
printf '{"topic":"work.done","payload":"blocked-%s","ts":"2026-01-01T00:00:00Z"}\n' "$RALPH_WAVE_INDEX" >> "$RALPH_EVENTS_FILE"
exit 0"#,
        );
        // Gate script mimics `ralph factory verify --exit-code` exiting non-zero on verify.blocked.
        let gate_script = write_exec_script(
            tmp.path(),
            "gate_exit.sh",
            r#"grep -q "t.skip" test/skip.test.mjs && exit 1 || exit 0"#,
        );
        let completed = execute_wave_with_options(
            &make_wave(
                "fv-block",
                &["cand-0", "cand-1"],
                2,
                IsolationMode::Worktree,
                vec![],
            ),
            &custom_text_backend(&script),
            &ralph_core::CliConfig::default(),
            15,
            Some(Duration::from_secs(15)),
            &tmp.path().join(".ralph/events.jsonl"),
            false,
            false,
            None,
            None,
            crate::swarm_runner::WaveExecutionOptions {
                workspace_root: tmp.path().to_path_buf(),
                aggregate_config: Some(AggregateConfig {
                    mode: AggregateMode::FirstVerified {
                        gate: vec![gate_script.display().to_string()],
                        cancel_remaining: true,
                    },
                    timeout: 15,
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        assert_eq!(
            completed.failures.len(),
            2,
            "blocked candidates must never win FirstVerified: {completed:?}"
        );
        assert!(
            !tmp.path().join("cand.txt").exists(),
            "blocked candidate worktree must never be merged"
        );
    }

    #[tokio::test]
    async fn test_chaos_worktree_isolates_writers_and_surfaces_merge_conflict() {
        let tmp = tempfile::TempDir::new().unwrap();
        init_git_repo(tmp.path());
        let script = write_exec_script(
            tmp.path(),
            "conflict.sh",
            r#"echo "change-$RALPH_WAVE_INDEX" > base.txt
printf '{"topic":"work.done","payload":"ok-%s","ts":"2026-01-01T00:00:00Z"}\n' "$RALPH_WAVE_INDEX" >> "$RALPH_EVENTS_FILE"
exit 0"#,
        );
        let wave = make_wave("wtc1", &["w0", "w1"], 2, IsolationMode::Worktree, vec![]);
        let opts = crate::swarm_runner::WaveExecutionOptions {
            workspace_root: tmp.path().to_path_buf(),
            ..Default::default()
        };
        let completed = execute_wave_with_options(
            &wave,
            &custom_text_backend(&script),
            &ralph_core::CliConfig::default(),
            10,
            Some(Duration::from_secs(10)),
            &tmp.path().join(".ralph/events.jsonl"),
            false,
            false,
            None,
            None,
            opts,
        )
        .await
        .unwrap();

        assert!(
            completed
                .results
                .iter()
                .flat_map(|r| &r.events)
                .any(|e| e.topic.as_str() == "merge.conflict"),
            "conflicting parallel worktree edits must emit merge.conflict"
        );
        let base_content = std::fs::read_to_string(tmp.path().join("base.txt")).unwrap();
        assert_eq!(
            base_content, "change-0\n",
            "first merge stays intact without conflict markers"
        );
    }

    #[tokio::test]
    async fn test_chaos_wave_watchdog_kills_stalled_worker_and_releases_lease() {
        let tmp = tempfile::TempDir::new().unwrap();
        let pid_file = tmp.path().join("stalled.pid");
        let script = write_exec_script(
            tmp.path(),
            "stall.sh",
            &format!(
                r#"(trap '' TERM; sleep 60) &
echo $! > "{}"
printf '{{"type":"assistant","message":{{"content":[{{"type":"tool_use","id":"1","name":"Read","input":{{"file_path":"a.txt"}}}}]}}}}\n'
printf '{{"type":"assistant","message":{{"content":[{{"type":"tool_use","id":"2","name":"Read","input":{{"file_path":"a.txt"}}}}]}}}}\n'
sleep 60"#,
                pid_file.display()
            ),
        );
        let backend = CliBackend {
            command: script.display().to_string(),
            args: vec![],
            prompt_mode: ralph_adapters::PromptMode::Arg,
            prompt_flag: None,
            output_format: BackendOutputFormat::StreamJson,
            env_vars: vec![],
        };
        let wave = make_wave("stall1", &["item"], 2, IsolationMode::Auto, vec![]);
        let store = SwarmTrailStore::new(tmp.path());
        let opts = crate::swarm_runner::WaveExecutionOptions {
            workspace_root: tmp.path().to_path_buf(),
            trail_store: Some(store.clone()),
            stall_detection: ralph_core::StallDetectionConfig {
                enabled: true,
                max_identical_reads: 2,
                max_no_progress_tool_calls: 8,
                no_progress_timeout_secs: 120,
                max_stalls: 2,
            },
            ..Default::default()
        };
        let start = std::time::Instant::now();
        let completed = execute_wave_with_options(
            &wave,
            &backend,
            &ralph_core::CliConfig::default(),
            30,
            Some(Duration::from_secs(30)),
            &tmp.path().join(".ralph/events.jsonl"),
            false,
            false,
            None,
            None,
            opts,
        )
        .await
        .unwrap();

        assert!(
            start.elapsed() < Duration::from_secs(8),
            "watchdog must prune stalled worker immediately"
        );
        assert_eq!(completed.failures.len(), 1);
        assert!(
            completed.failures[0].error.contains("stalled"),
            "{}",
            completed.failures[0].error
        );

        let active_leases = store.active_leases(chrono::Utc::now()).unwrap();
        assert!(
            active_leases.is_empty(),
            "stalled worker lease must be released synchronously"
        );
        let records = store.active_records(chrono::Utc::now()).unwrap();
        assert!(records.iter().any(|r| r.kind == TrailKind::Release));

        let pid: i32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        wait_for_pid_dead(pid).await;
    }

    #[tokio::test]
    async fn test_chaos_tier2_caps_max_in_flight_and_token_budget() {
        let tmp = tempfile::TempDir::new().unwrap();
        let script = write_exec_script(
            tmp.path(),
            "cap.sh",
            r#"printf '{"topic":"work.done","payload":"ok","ts":"2026-01-01T00:00:00Z"}\n' >> "$RALPH_EVENTS_FILE"
exit 0"#,
        );
        let mut wave = make_wave("cap1", &["a", "b", "c"], 2, IsolationMode::Auto, vec![]);
        wave.hat_config.max_in_flight = Some(1);
        wave.hat_config.scale = Some(ScaleConfig {
            min: 1,
            max: 2,
            recruit_on: ralph_core::RecruitTrigger {
                pending_items: Some(2),
                failures: None,
            },
        });
        let completed = execute_wave_with_options(
            &wave,
            &custom_text_backend(&script),
            &ralph_core::CliConfig::default(),
            10,
            Some(Duration::from_secs(10)),
            &tmp.path().join(".ralph/events.jsonl"),
            false,
            false,
            None,
            None,
            crate::swarm_runner::WaveExecutionOptions {
                workspace_root: tmp.path().to_path_buf(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(completed.results.len(), 1);
        assert_eq!(completed.failures.len(), 2);
        assert!(completed.failures[0].error.contains("max_in_flight"));

        let pre_spent = Arc::new(std::sync::atomic::AtomicU64::new(500));
        let wave2 = make_wave("tok1", &["a"], 2, IsolationMode::Auto, vec![]);
        let completed2 = execute_wave_with_options(
            &wave2,
            &custom_text_backend(&script),
            &ralph_core::CliConfig::default(),
            10,
            Some(Duration::from_secs(10)),
            &tmp.path().join(".ralph/events.jsonl"),
            false,
            false,
            None,
            None,
            crate::swarm_runner::WaveExecutionOptions {
                workspace_root: tmp.path().to_path_buf(),
                global_tokens: Some((pre_spent, Some(500))),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(completed2.results.is_empty());
        assert!(completed2.failures[0].error.contains("max_tokens"));
    }

    #[tokio::test]
    async fn test_chaos_parallel_hat_batch_runs_concurrently_and_merges_events() {
        let tmp = tempfile::TempDir::new().unwrap();
        let script_tmp = tempfile::TempDir::new().unwrap();
        init_git_repo(tmp.path());
        let script = write_exec_script(
            script_tmp.path(),
            "hat.sh",
            r#"sleep 1
if [ "$RALPH_PARALLEL_HAT" = "planner" ]; then
  printf '{"topic":"plan.build","payload":"plan-ok","ts":"2026-01-01T00:00:00Z"}\n' >> "$RALPH_EVENTS_FILE"
else
  printf '{"topic":"invariants.written","payload":"inv-ok","ts":"2026-01-01T00:00:00Z"}\n' >> "$RALPH_EVENTS_FILE"
fi
exit 0"#,
        );
        let yaml = r#"
event_loop:
  starting_event: upgrade.passed
  swarm:
    max_parallel_workers: 2
    allow_parallel_hats: true
hats:
  planner:
    name: Planner
    description: Read-only planner
    triggers: ["upgrade.passed"]
    publishes: ["plan.build"]
    isolation: read_only
    disallowed_tools: [Edit, Write]
    instructions: "Plan."
  author:
    name: Author
    description: Single writer
    triggers: ["upgrade.passed"]
    publishes: ["invariants.written"]
    instructions: "Author."
"#;
        let mut config = RalphConfig::parse_yaml(yaml).unwrap();
        config.core.workspace_root = tmp.path().to_path_buf();
        config.validate().unwrap();
        let ctx = LoopContext::primary(tmp.path().to_path_buf());
        std::fs::create_dir_all(tmp.path().join(".ralph")).unwrap();
        let mut event_loop = ralph_core::EventLoop::with_context(config.clone(), ctx.clone());
        event_loop.initialize("prompt");
        let batch = event_loop
            .take_parallel_hat_batch()
            .expect("expected parallel batch");
        assert_eq!(batch.len(), 2);

        let (_tx, interrupt_rx) = tokio::sync::watch::channel(false);
        let sem = Arc::new(tokio::sync::Semaphore::new(2));
        let start = std::time::Instant::now();
        let interrupted = handle_parallel_hat_batch(
            batch,
            1,
            &mut event_loop,
            &custom_text_backend(&script),
            &config,
            &ctx,
            &sem,
            &interrupt_rx,
            false,
            false,
            None,
            None,
        )
        .await;
        let elapsed = start.elapsed();
        assert!(!interrupted);
        assert!(
            elapsed < Duration::from_millis(1900),
            "2x 1s hats must overlap (~1s), took {elapsed:?}"
        );
        let merged = std::fs::read_to_string(resolve_current_events_path(&ctx)).unwrap();
        assert!(
            merged.contains("plan.build") && merged.contains("plan-ok"),
            "{merged}"
        );
        assert!(
            merged.contains("invariants.written") && merged.contains("inv-ok"),
            "{merged}"
        );
    }

    #[tokio::test]
    async fn test_chaos_parallel_read_only_ignores_sibling_invariants_but_catches_src_write() {
        let yaml_mixed = r#"
event_loop:
  starting_event: upgrade.passed
  swarm:
    max_parallel_workers: 2
    allow_parallel_hats: true
hats:
  build_planner:
    name: Build Planner
    description: Read-only planner
    triggers: ["upgrade.passed"]
    publishes: ["plan.build"]
    isolation: read_only
    disallowed_tools: [Edit, Write]
    instructions: "Plan."
  invariant_author:
    name: Invariant Author
    description: Sole writer of .ralph-invariants/
    triggers: ["upgrade.passed"]
    publishes: ["invariants.written"]
    instructions: "Author."
"#;

        // Case A: sibling invariant_author writes .ralph-invariants/verify_invariants.mjs
        // while read_only build_planner finishes -> 0 false scope_violation.
        let tmp_a = tempfile::TempDir::new().unwrap();
        init_git_repo(tmp_a.path());
        let script_a = write_exec_script(
            tmp_a.path(),
            "mixed_ok.sh",
            r#"if [ "$RALPH_PARALLEL_HAT" = "invariant_author" ]; then
  mkdir -p .ralph-invariants
  printf 'export const ok = true;\n' > .ralph-invariants/verify_invariants.mjs
  printf '{"topic":"invariants.written","payload":"inv-ok","ts":"2026-01-01T00:00:00Z"}\n' >> "$RALPH_EVENTS_FILE"
else
  sleep 0.2
  printf '{"topic":"plan.build","payload":"plan-ok","ts":"2026-01-01T00:00:00Z"}\n' >> "$RALPH_EVENTS_FILE"
fi
exit 0"#,
        );
        let mut config_a = RalphConfig::parse_yaml(yaml_mixed).unwrap();
        config_a.core.workspace_root = tmp_a.path().to_path_buf();
        config_a.validate().unwrap();
        let ctx_a = LoopContext::primary(tmp_a.path().to_path_buf());
        std::fs::create_dir_all(tmp_a.path().join(".ralph")).unwrap();
        let mut loop_a = ralph_core::EventLoop::with_context(config_a.clone(), ctx_a.clone());
        loop_a.initialize("prompt");
        let batch_a = loop_a.take_parallel_hat_batch().unwrap();
        let (_tx_a, interrupt_a) = tokio::sync::watch::channel(false);
        let sem_a = Arc::new(tokio::sync::Semaphore::new(2));
        let interrupted_a = handle_parallel_hat_batch(
            batch_a,
            1,
            &mut loop_a,
            &custom_text_backend(&script_a),
            &config_a,
            &ctx_a,
            &sem_a,
            &interrupt_a,
            false,
            false,
            None,
            None,
        )
        .await;
        assert!(!interrupted_a);
        let merged_a = std::fs::read_to_string(resolve_current_events_path(&ctx_a)).unwrap();
        assert!(
            !merged_a.contains("scope_violation"),
            "sibling .ralph-invariants/ write must NOT trigger false scope_violation: {merged_a}"
        );
        assert!(merged_a.contains("plan.build") && merged_a.contains("invariants.written"));

        // Case B: sibling writes .ralph-invariants/ AND read_only hat writes src/foo.js
        // -> build_planner.scope_violation MUST fire citing src/foo.js only.
        let tmp_b = tempfile::TempDir::new().unwrap();
        init_git_repo(tmp_b.path());
        let script_b = write_exec_script(
            tmp_b.path(),
            "mixed_bad.sh",
            r#"if [ "$RALPH_PARALLEL_HAT" = "invariant_author" ]; then
  mkdir -p .ralph-invariants
  printf 'export const ok = true;\n' > .ralph-invariants/verify_invariants.mjs
  printf '{"topic":"invariants.written","payload":"inv-ok","ts":"2026-01-01T00:00:00Z"}\n' >> "$RALPH_EVENTS_FILE"
else
  mkdir -p src
  printf 'export const bad = 1;\n' > src/foo.js
  printf '{"topic":"plan.build","payload":"plan-bad","ts":"2026-01-01T00:00:00Z"}\n' >> "$RALPH_EVENTS_FILE"
fi
exit 0"#,
        );
        let mut config_b = RalphConfig::parse_yaml(yaml_mixed).unwrap();
        config_b.core.workspace_root = tmp_b.path().to_path_buf();
        config_b.validate().unwrap();
        let ctx_b = LoopContext::primary(tmp_b.path().to_path_buf());
        std::fs::create_dir_all(tmp_b.path().join(".ralph")).unwrap();
        let mut loop_b = ralph_core::EventLoop::with_context(config_b.clone(), ctx_b.clone());
        loop_b.initialize("prompt");
        let batch_b = loop_b.take_parallel_hat_batch().unwrap();
        let (_tx_b, interrupt_b) = tokio::sync::watch::channel(false);
        let sem_b = Arc::new(tokio::sync::Semaphore::new(2));
        let interrupted_b = handle_parallel_hat_batch(
            batch_b,
            1,
            &mut loop_b,
            &custom_text_backend(&script_b),
            &config_b,
            &ctx_b,
            &sem_b,
            &interrupt_b,
            false,
            false,
            None,
            None,
        )
        .await;
        assert!(!interrupted_b);
        let merged_b = std::fs::read_to_string(resolve_current_events_path(&ctx_b)).unwrap();
        assert!(
            merged_b.contains("build_planner.scope_violation"),
            "src/foo.js write must trigger build_planner.scope_violation: {merged_b}"
        );
        assert!(
            merged_b.contains("src/foo.js"),
            "violation must cite src/foo.js: {merged_b}"
        );
        assert!(
            !merged_b.contains("verify_invariants.mjs"),
            "sibling .ralph-invariants/ file must not be blamed on build_planner: {merged_b}"
        );
        assert!(
            !merged_b.contains("invariant_author.scope_violation"),
            "sibling writer must not receive read_only scope_violation: {merged_b}"
        );

        // Case C: pure read_only batch mutating .ralph-invariants/ MUST still fire scope_violation.
        let yaml_pure_ro = r#"
event_loop:
  starting_event: upgrade.passed
  swarm:
    max_parallel_workers: 2
    allow_parallel_hats: true
hats:
  ro_a:
    name: RO A
    description: Read-only A
    triggers: ["upgrade.passed"]
    publishes: ["a.passed"]
    isolation: read_only
    disallowed_tools: [Edit, Write]
    instructions: "Read."
  ro_b:
    name: RO B
    description: Read-only B
    triggers: ["upgrade.passed"]
    publishes: ["b.passed"]
    isolation: read_only
    disallowed_tools: [Edit, Write]
    instructions: "Read."
"#;
        let tmp_c = tempfile::TempDir::new().unwrap();
        init_git_repo(tmp_c.path());
        let script_c = write_exec_script(
            tmp_c.path(),
            "pure_ro_bad.sh",
            r#"if [ "$RALPH_PARALLEL_HAT" = "ro_a" ]; then
  mkdir -p .ralph-invariants
  printf '// tamper\n' > .ralph-invariants/verify_invariants.mjs
  printf '{"topic":"a.passed","payload":"ok","ts":"2026-01-01T00:00:00Z"}\n' >> "$RALPH_EVENTS_FILE"
else
  printf '{"topic":"b.passed","payload":"ok","ts":"2026-01-01T00:00:00Z"}\n' >> "$RALPH_EVENTS_FILE"
fi
exit 0"#,
        );
        let mut config_c = RalphConfig::parse_yaml(yaml_pure_ro).unwrap();
        config_c.core.workspace_root = tmp_c.path().to_path_buf();
        config_c.validate().unwrap();
        let ctx_c = LoopContext::primary(tmp_c.path().to_path_buf());
        std::fs::create_dir_all(tmp_c.path().join(".ralph")).unwrap();
        let mut loop_c = ralph_core::EventLoop::with_context(config_c.clone(), ctx_c.clone());
        loop_c.initialize("prompt");
        let batch_c = loop_c.take_parallel_hat_batch().unwrap();
        let (_tx_c, interrupt_c) = tokio::sync::watch::channel(false);
        let sem_c = Arc::new(tokio::sync::Semaphore::new(2));
        handle_parallel_hat_batch(
            batch_c,
            1,
            &mut loop_c,
            &custom_text_backend(&script_c),
            &config_c,
            &ctx_c,
            &sem_c,
            &interrupt_c,
            false,
            false,
            None,
            None,
        )
        .await;
        let merged_c = std::fs::read_to_string(resolve_current_events_path(&ctx_c)).unwrap();
        assert!(
            merged_c.contains("ro_a.scope_violation") && merged_c.contains("verify_invariants.mjs"),
            "pure read_only batch mutating .ralph-invariants/ must still fire scope_violation: {merged_c}"
        );
    }
}
