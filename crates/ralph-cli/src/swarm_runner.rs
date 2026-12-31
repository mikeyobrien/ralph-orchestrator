//! Bounded swarm runtime helpers for Ralph v3.0.
//!
//! Provides process-group `waitid(WNOWAIT)` termination, wave-worker
//! `ProgressWatchdog` feeding, `read_only` git mutation checks, ephemeral
//! `worktree` isolation with deterministic merge-or-conflict handling, and
//! argv-only `first_verified` gate execution.

use anyhow::{Context, Result};
use ralph_adapters::{
    AgySessionState, AgyStreamParser, ClaudeSessionMetrics, ClaudeStreamEvent, ClaudeStreamParser,
    ContentBlock, CopilotStreamEvent, CopilotStreamParser, OpenCodeSessionMetrics,
    OpenCodeStreamParser, OutputFormat, PiFamilySessionState, ProgressWatchdog, UserContentBlock,
    WatchdogOnlyHandler, dispatch_agy_stream_event, dispatch_opencode_stream_event,
};
use ralph_core::worktree::{Worktree, WorktreeConfig, create_worktree, remove_worktree};
use ralph_core::{AggregateConfig, StallDetectionConfig, SwarmTrailStore};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant};
use tracing::{debug, warn};

/// Per-wave execution controls threaded from `EventLoop` / `RalphConfig` into
/// `execute_wave_with_options`.
#[derive(Clone)]
pub(crate) struct WaveExecutionOptions {
    /// Workspace root (used for git status checks, worktrees, and trails).
    pub workspace_root: PathBuf,
    /// Tier 1 global semaphore limiting concurrently active workers across the loop.
    pub global_semaphore: Option<Arc<tokio::sync::Semaphore>>,
    /// Tier 1 global cumulative effective tokens counter + ceiling.
    pub global_tokens: Option<(Arc<AtomicU64>, Option<u64>)>,
    /// Tier 2 per-hat cumulative effective tokens counter + ceiling.
    pub hat_tokens: Option<(Arc<AtomicU64>, Option<u64>)>,
    /// Recent consecutive failures (used for Tier 3 adaptive `scale`).
    pub recent_failures: u32,
    /// Effective global parallel worker ceiling (used for Tier 3 `scale`).
    pub global_max_workers: u32,
    /// Default evaporation TTL (seconds) for `.ralph/swarm-trails.jsonl`.
    pub trail_ttl_secs: u64,
    /// Native `ProgressWatchdog` configuration for every wave worker.
    pub stall_detection: StallDetectionConfig,
    /// Optional downstream aggregator config (`wait_for_all`, `quorum`,
    /// `first_verified`, `veto_on_fail`).
    pub aggregate_config: Option<AggregateConfig>,
    /// Optional `.ralph/swarm-trails.jsonl` store.
    pub trail_store: Option<SwarmTrailStore>,
}

impl Default for WaveExecutionOptions {
    fn default() -> Self {
        Self {
            workspace_root: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            global_semaphore: None,
            global_tokens: None,
            hat_tokens: None,
            recent_failures: 0,
            global_max_workers: u32::MAX,
            trail_ttl_secs: 600,
            stall_detection: StallDetectionConfig::default(),
            aggregate_config: None,
            trail_store: None,
        }
    }
}

/// Extra outcome metadata collected alongside a worker's emitted events.
#[derive(Debug, Default, Clone)]
pub(crate) struct WaveWorkerMeta {
    pub tokens: u64,
    pub stalled: Option<String>,
    #[allow(dead_code)]
    pub cancelled: bool,
    pub worktree: Option<WaveWorktreeInfo>,
}

#[derive(Debug, Clone)]
pub(crate) struct WaveWorktreeInfo {
    pub path: PathBuf,
    pub branch: String,
    /// Untracked files copied into the worktree by `create_worktree` so we do
    /// not accidentally commit unchanged pre-existing untracked files onto the
    /// worker branch and trigger a self-inflicted merge overwrite error.
    pub pre_existing_untracked: BTreeSet<String>,
}

/// Terminate a Unix process group: `SIGTERM` -> bounded grace polling
/// `waitid(..., WEXITED | WNOHANG | WNOWAIT)` (prevents PID/PGID reuse) ->
/// unconditional `SIGKILL` to `-pgid` unless the leader already disappeared.
#[cfg(unix)]
pub(crate) async fn terminate_pid_group(pid_raw: i32, grace: Duration) {
    use nix::sys::signal::{Signal, kill};
    use nix::sys::wait::{Id, WaitPidFlag, WaitStatus, waitid};
    use nix::unistd::Pid;

    if pid_raw <= 0 {
        return;
    }

    let pid = Pid::from_raw(pid_raw);
    let pgid = Pid::from_raw(-pid_raw);

    debug!(worker_pid = %pid, "Sending SIGTERM to process group");
    let _ = kill(pgid, Signal::SIGTERM);

    let start = Instant::now();
    let mut leader_gone = false;
    while start.elapsed() < grace {
        match waitid(
            Id::Pid(pid),
            WaitPidFlag::WEXITED | WaitPidFlag::WNOHANG | WaitPidFlag::WNOWAIT,
        ) {
            Ok(WaitStatus::StillAlive) => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Ok(_) => break,
            Err(_) => {
                leader_gone = true;
                break;
            }
        }
    }

    if !leader_gone {
        debug!(worker_pid = %pid, "Sending SIGKILL to process group");
        let _ = kill(pgid, Signal::SIGKILL);
    }
}

/// Synchronous fallback `SIGKILL` sweep used only if a cancelled task had to be
/// aborted after the graceful drain window.
#[cfg(unix)]
pub(crate) fn force_kill_pid_group(pid_raw: i32) {
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;

    if pid_raw > 0 {
        let _ = kill(Pid::from_raw(-pid_raw), Signal::SIGKILL);
    }
}

/// Terminate a `portable_pty` child's whole process group using the hardened
/// `waitid(..., WNOWAIT)` + unconditional `-pgid` `SIGKILL` sequence.
#[cfg(unix)]
pub(crate) async fn terminate_wave_worker_pty_group(
    child: &mut Box<dyn portable_pty::Child + Send + Sync>,
) {
    let Some(pid_u32) = child.process_id() else {
        return;
    };
    let Ok(pid_raw) = i32::try_from(pid_u32) else {
        return;
    };
    terminate_pid_group(pid_raw, Duration::from_secs(2)).await;
}

/// Per-worker stream parser state used to feed `ProgressWatchdog` and collect
/// effective token usage in PTY wave workers.
pub(crate) struct WaveStreamWatchdogState {
    claude: ClaudeSessionMetrics,
    agy: AgySessionState,
    opencode: OpenCodeSessionMetrics,
    pi_family: PiFamilySessionState,
    extracted_text: String,
    observed_tokens: u64,
}

impl WaveStreamWatchdogState {
    pub(crate) fn new() -> Self {
        Self {
            claude: ClaudeSessionMetrics::default(),
            agy: AgySessionState::default(),
            opencode: OpenCodeSessionMetrics::default(),
            pi_family: PiFamilySessionState::new(),
            extracted_text: String::new(),
            observed_tokens: 0,
        }
    }

    /// Feed a single stdout line into the backend-appropriate parser, updating
    /// `watchdog` and tracking reported `(input + output)` tokens.
    pub(crate) fn observe_line(
        &mut self,
        line: &str,
        format: OutputFormat,
        watchdog: &mut ProgressWatchdog,
    ) {
        match format {
            OutputFormat::Text | OutputFormat::Acp => {
                if format == OutputFormat::Text {
                    watchdog.on_text_activity();
                }
            }
            OutputFormat::StreamJson => {
                if let Some(event) = ClaudeStreamParser::parse_line(line) {
                    match &event {
                        ClaudeStreamEvent::Assistant { message } => {
                            for block in &message.content {
                                if let ContentBlock::ToolUse { id, name, input } = block {
                                    watchdog.on_tool_call(name, id, input);
                                }
                            }
                        }
                        ClaudeStreamEvent::User { message } => {
                            for block in &message.content {
                                let UserContentBlock::ToolResult {
                                    tool_use_id,
                                    content,
                                } = block;
                                watchdog.on_tool_result(tool_use_id, content);
                            }
                        }
                        _ => {}
                    }
                    if let Some(result) = self.claude.observe(&event, 0) {
                        self.observed_tokens = self
                            .observed_tokens
                            .max(result.input_tokens.saturating_add(result.output_tokens));
                    }
                }
            }
            OutputFormat::CopilotStreamJson => {
                if let Some(event) = CopilotStreamParser::parse_line(line) {
                    match &event {
                        CopilotStreamEvent::ToolExecutionStart { data } => {
                            watchdog.on_tool_call(
                                &data.tool_name,
                                &data.tool_call_id,
                                &data.arguments,
                            );
                        }
                        CopilotStreamEvent::ToolExecutionComplete { data } => {
                            let out = if data.success {
                                data.output_text().unwrap_or_default()
                            } else {
                                data.error_text().unwrap_or_default()
                            };
                            watchdog.on_tool_result(&data.tool_call_id, &out);
                        }
                        _ => {}
                    }
                }
            }
            OutputFormat::PiStreamJson | OutputFormat::OmpStreamJson => {
                let mut handler = WatchdogOnlyHandler::new(watchdog);
                self.pi_family.process_line(line, &mut handler, false);
            }
            OutputFormat::OpenCodeStreamJson => {
                if let Some(event) = OpenCodeStreamParser::parse_line(line) {
                    let mut handler = WatchdogOnlyHandler::new(watchdog);
                    dispatch_opencode_stream_event(
                        event,
                        &mut handler,
                        &mut self.extracted_text,
                        &mut self.opencode,
                    );
                    if let Some(result) = self.opencode.finalize(Duration::ZERO, true, 0) {
                        self.observed_tokens = self
                            .observed_tokens
                            .max(result.input_tokens.saturating_add(result.output_tokens));
                    }
                }
            }
            OutputFormat::AgyStreamJson => {
                if let Some(event) = AgyStreamParser::parse_line(line) {
                    let mut handler = WatchdogOnlyHandler::new(watchdog);
                    if let Some(result) = dispatch_agy_stream_event(
                        event,
                        &mut handler,
                        &mut self.extracted_text,
                        &mut self.agy,
                        0,
                    ) {
                        self.observed_tokens = self
                            .observed_tokens
                            .max(result.input_tokens.saturating_add(result.output_tokens));
                    }
                }
            }
        }
    }

    pub(crate) fn observed_tokens(&self) -> u64 {
        self.observed_tokens
    }
}

/// Returns true if `repo_root` is inside a git work tree.
pub(crate) fn is_git_repo(repo_root: &Path) -> bool {
    repo_root.join(".git").exists()
}

fn is_ralph_runtime_path(path: &str) -> bool {
    path.starts_with(".ralph/")
        || path == ".ralph"
        || path.starts_with(".worktrees/")
        || path == ".worktrees"
}

fn porcelain_entry_path(entry: &str) -> &str {
    // Handles both `XY path` porcelain lines and plain relative paths returned
    // by `detect_read_only_mutations`.
    let raw = if entry.len() >= 4
        && entry.as_bytes()[2] == b' '
        && matches!(
            entry.as_bytes()[0],
            b' ' | b'M' | b'T' | b'A' | b'D' | b'R' | b'C' | b'U' | b'?' | b'!'
        ) {
        entry.get(3..).unwrap_or(entry).trim()
    } else {
        entry.trim()
    };
    raw.split(" -> ").last().unwrap_or(raw).trim_matches('"')
}

/// Content-hashed state of one dirty or untracked file observed by the
/// `read_only` isolation guard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReadOnlyFileState {
    pub status: String,
    pub size: Option<u64>,
    pub sha256: Option<[u8; 32]>,
}

/// Snapshot of git porcelain status plus content hashes (SHA-256 + byte size)
/// for every modified, staged, or untracked path outside `.ralph/` and `.worktrees/`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct ReadOnlySnapshot {
    entries: BTreeMap<String, ReadOnlyFileState>,
}

/// Returns true when a git-status relative path lies inside `.ralph-invariants/`.
pub(crate) fn is_invariant_dir_path(path: &str) -> bool {
    path.starts_with(".ralph-invariants/") || path == ".ralph-invariants"
}

/// Exclude `.ralph-invariants/` mutations when a `read_only` hat runs
/// concurrently alongside a sibling writer hat (e.g. `build_planner ||
/// invariant_author`). Pure `read_only` batches/waves keep strict enforcement.
pub(crate) fn filter_sibling_invariant_mutations(
    mutations: Vec<String>,
    allow_sibling_invariants: bool,
) -> Vec<String> {
    if !allow_sibling_invariants {
        return mutations;
    }
    mutations
        .into_iter()
        .filter(|entry| !is_invariant_dir_path(porcelain_entry_path(entry)))
        .collect()
}

fn hash_path_state(
    repo_root: &Path,
    rel_path: &str,
) -> Result<(Option<u64>, Option<[u8; 32]>), String> {
    let full = repo_root.join(rel_path);
    let meta = match std::fs::symlink_metadata(&full) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((None, None)),
        Err(e) => {
            return Err(format!(
                "failed to stat '{rel_path}' for read_only snapshot: {e}"
            ));
        }
    };
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(&full)
            .map_err(|e| format!("failed to read symlink '{rel_path}': {e}"))?;
        let target_bytes = target.to_string_lossy();
        let mut hasher = Sha256::new();
        hasher.update(b"symlink\0");
        hasher.update(target_bytes.as_bytes());
        let digest: [u8; 32] = hasher.finalize().into();
        return Ok((Some(target_bytes.len() as u64), Some(digest)));
    }
    if meta.is_dir() {
        // Git reports untracked nested git repos/submodules as directories.
        let mut hasher = Sha256::new();
        hasher.update(b"dir\0");
        hasher.update(rel_path.as_bytes());
        let digest: [u8; 32] = hasher.finalize().into();
        return Ok((Some(0), Some(digest)));
    }
    let mut file = std::fs::File::open(&full)
        .map_err(|e| format!("failed to open '{rel_path}' for read_only snapshot: {e}"))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("failed to read '{rel_path}' for read_only snapshot: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest: [u8; 32] = hasher.finalize().into();
    Ok((Some(meta.len()), Some(digest)))
}

/// Capture `git status --porcelain -uall -z` plus `(size, sha256)` for every
/// tracked modified and untracked file (excluding `.ralph/` and `.worktrees/`).
/// Fails closed with `Err(...)` if not a git repo, if git fails, or if any
/// dirty/untracked file cannot be inspected/hashed.
pub(crate) fn snapshot_read_only_state(repo_root: &Path) -> Result<ReadOnlySnapshot, String> {
    if !is_git_repo(repo_root) {
        return Err("read_only guard requires a git repository to snapshot".to_string());
    }
    let output = Command::new("git")
        .args(["status", "--porcelain", "-uall", "-z"])
        .current_dir(repo_root)
        .output()
        .map_err(|e| format!("failed to run git status for read_only snapshot: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "git status failed for read_only snapshot: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    let mut entries = BTreeMap::new();
    let mut parts = output.stdout.split(|b| *b == 0);
    while let Some(raw_entry) = parts.next() {
        if raw_entry.is_empty() {
            continue;
        }
        let entry = String::from_utf8_lossy(raw_entry);
        if entry.len() < 4 {
            continue;
        }
        let status = entry[..2].to_string();
        let path = entry[3..].to_string();
        // With `-z`, rename/copy records carry an extra NUL-terminated orig path.
        if status.starts_with('R') || status.starts_with('C') {
            let _orig = parts.next();
        }
        if is_ralph_runtime_path(&path) {
            continue;
        }
        let (size, sha256) = hash_path_state(repo_root, &path)?;
        entries.insert(
            path,
            ReadOnlyFileState {
                status,
                size,
                sha256,
            },
        );
    }
    Ok(ReadOnlySnapshot { entries })
}

/// Capture untracked relative file paths (excluding `.ralph/` and `.worktrees/`).
pub(crate) fn snapshot_untracked_files(repo_root: &Path) -> BTreeSet<String> {
    let Ok(snapshot) = snapshot_read_only_state(repo_root) else {
        return BTreeSet::new();
    };
    snapshot
        .entries
        .into_iter()
        .filter_map(|(path, state)| (state.status == "??").then_some(path))
        .collect()
}

/// Compare post-worker content-hashed state against pre-worker snapshot and
/// return all added, removed, status-changed, or content-mutated entries.
/// Fails closed (returns a synthetic error entry) if the post-run snapshot
/// cannot be taken.
pub(crate) fn detect_read_only_mutations(
    before: &ReadOnlySnapshot,
    repo_root: &Path,
) -> Vec<String> {
    let after = match snapshot_read_only_state(repo_root) {
        Ok(snapshot) => snapshot,
        Err(err) => return vec![format!("<read_only snapshot failed: {err}>")],
    };

    let mut mutations = Vec::new();
    for (path, after_state) in &after.entries {
        match before.entries.get(path) {
            None => mutations.push(format!("{} {}", after_state.status, path)),
            Some(before_state) if before_state != after_state => {
                mutations.push(format!("{} {} (content changed)", after_state.status, path));
            }
            Some(_) => {}
        }
    }
    for (path, before_state) in &before.entries {
        if !after.entries.contains_key(path) {
            mutations.push(format!(
                "{} {} (removed/reverted)",
                before_state.status, path
            ));
        }
    }
    mutations
}

/// Create an ephemeral git worktree for one parallel worker at
/// `.worktrees/wave-<wave_id>-<index>` on branch `ralph/wave-<wave_id>-<index>`.
pub(crate) fn create_wave_worktree(
    repo_root: &Path,
    wave_id: &str,
    index: u32,
) -> Result<Worktree> {
    let loop_id = format!("wave-{wave_id}-{index}");
    let cfg = WorktreeConfig::default();
    create_worktree(repo_root, &loop_id, &cfg)
        .with_context(|| format!("failed to create wave worktree '{loop_id}'"))
}

/// Outcome of attempting to commit and merge one wave worker's worktree back
/// into the main repository checkout.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum WorktreeMergeOutcome {
    /// No file mutations occurred inside the worktree.
    CleanNoChanges,
    /// Worktree changes merged cleanly.
    Merged,
    /// Deterministic merge conflict; merge was aborted cleanly without overwrite.
    Conflict { details: String },
}

/// Commit any dirty changes in `worktree` and merge `branch` into `repo_root`
/// via `git merge --no-ff --no-edit`. Never silently overwrites on conflict.
pub(crate) fn commit_and_merge_wave_worktree(
    repo_root: &Path,
    worktree: &WaveWorktreeInfo,
    wave_id: &str,
    index: u32,
) -> Result<WorktreeMergeOutcome> {
    let status = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(&worktree.path)
        .output()
        .context("failed to inspect wave worktree status")?;
    if !status.status.success() {
        anyhow::bail!(
            "git status failed in worktree {}: {}",
            worktree.path.display(),
            String::from_utf8_lossy(&status.stderr)
        );
    }

    let dirty_paths: Vec<String> = String::from_utf8_lossy(&status.stdout)
        .lines()
        .filter(|line| line.len() >= 4)
        .filter_map(|line| {
            let code = &line[..2];
            let path = line[3..].trim();
            let path = path.split(" -> ").last().unwrap_or(path);
            if path.starts_with(".ralph/")
                || path == ".ralph"
                || path.starts_with(".worktrees/")
                || path == ".worktrees"
            {
                return None;
            }
            if code == "??" && worktree.pre_existing_untracked.contains(path) {
                let wt_bytes = std::fs::read(worktree.path.join(path)).ok();
                let main_bytes = std::fs::read(repo_root.join(path)).ok();
                if wt_bytes.is_some() && wt_bytes == main_bytes {
                    return None;
                }
            }
            Some(path.to_string())
        })
        .collect();

    if !dirty_paths.is_empty() {
        let mut add_cmd = Command::new("git");
        add_cmd.args(["add", "-A", "--"]);
        for path in &dirty_paths {
            add_cmd.arg(path);
        }
        let add = add_cmd
            .current_dir(&worktree.path)
            .output()
            .context("failed to stage wave worktree changes")?;
        if !add.status.success() {
            anyhow::bail!(
                "git add failed in worktree {}: {}",
                worktree.path.display(),
                String::from_utf8_lossy(&add.stderr)
            );
        }

        let msg = format!("ralph wave {wave_id} worker {index}");
        let commit = Command::new("git")
            .args([
                "-c",
                "user.name=Ralph Swarm",
                "-c",
                "user.email=ralph@localhost",
                "commit",
                "-m",
                &msg,
            ])
            .current_dir(&worktree.path)
            .output()
            .context("failed to commit wave worktree changes")?;
        if !commit.status.success() {
            let combined = format!(
                "{}{}",
                String::from_utf8_lossy(&commit.stdout),
                String::from_utf8_lossy(&commit.stderr)
            );
            if !combined.contains("nothing to commit") {
                anyhow::bail!(
                    "git commit failed in worktree {}: {combined}",
                    worktree.path.display()
                );
            }
        }
    }

    // Check if the worker branch has any commits ahead of main HEAD.
    let rev = Command::new("git")
        .args(["rev-list", "--count", &format!("HEAD..{}", worktree.branch)])
        .current_dir(repo_root)
        .output()
        .context("failed to compare wave branch against HEAD")?;
    let ahead: u64 = String::from_utf8_lossy(&rev.stdout)
        .trim()
        .parse()
        .unwrap_or(0);
    if ahead == 0 {
        return Ok(WorktreeMergeOutcome::CleanNoChanges);
    }

    let merge = Command::new("git")
        .args([
            "-c",
            "user.name=Ralph Swarm",
            "-c",
            "user.email=ralph@localhost",
            "merge",
            "--no-ff",
            "--no-edit",
            &worktree.branch,
        ])
        .current_dir(repo_root)
        .output()
        .context("failed to merge wave worktree branch")?;
    if merge.status.success() {
        return Ok(WorktreeMergeOutcome::Merged);
    }

    let details = format!(
        "{}\n{}",
        String::from_utf8_lossy(&merge.stdout).trim(),
        String::from_utf8_lossy(&merge.stderr).trim()
    )
    .trim()
    .to_string();
    // Always abort conflict cleanly so the main checkout stays intact.
    let _ = Command::new("git")
        .args(["merge", "--abort"])
        .current_dir(repo_root)
        .output();

    Ok(WorktreeMergeOutcome::Conflict { details })
}

/// Best-effort cleanup of an ephemeral wave worktree and its branch.
pub(crate) fn cleanup_wave_worktree(repo_root: &Path, info: &WaveWorktreeInfo) {
    if info.path.exists() {
        if let Err(e) = remove_worktree(repo_root, &info.path) {
            warn!(
                worktree = %info.path.display(),
                error = %e,
                "Failed to remove ephemeral wave worktree cleanly"
            );
        }
    } else {
        let _ = Command::new("git")
            .args(["worktree", "prune"])
            .current_dir(repo_root)
            .output();
    }
    let _ = Command::new("git")
        .args(["branch", "-D", &info.branch])
        .current_dir(repo_root)
        .output();
}

/// Run a `first_verified` deterministic gate argv directly (zero shell
/// interpolation) inside `cwd` with process-group timeout enforcement.
///
/// Automatically appends `--exit-code` to `ralph factory verify` invocations
/// that omit it so event-emitting `verify.blocked` (exit 0) can never be
/// mistaken for verification success.
pub(crate) async fn run_first_verified_gate(
    gate_argv: &[String],
    cwd: &Path,
    timeout: Duration,
) -> std::result::Result<bool, String> {
    let Some((exe, rest)) = gate_argv.split_first() else {
        return Err("first_verified gate argv is empty".to_string());
    };
    let mut args: Vec<String> = rest.to_vec();
    let exe_name = Path::new(exe)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(exe.as_str());
    if exe_name == "ralph"
        && args.len() >= 2
        && args[0] == "factory"
        && args[1] == "verify"
        && !args.iter().any(|a| a == "--exit-code")
    {
        args.push("--exit-code".to_string());
    }

    let mut cmd = tokio::process::Command::new(exe);
    cmd.args(&args)
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn gate '{exe}': {e}"))?;
    let pid_raw = child.id().and_then(|id| i32::try_from(id).ok());

    match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(status)) => Ok(status.success()),
        Ok(Err(e)) => Err(format!("gate wait failed: {e}")),
        Err(_) => {
            #[cfg(unix)]
            if let Some(pid) = pid_raw {
                terminate_pid_group(pid, Duration::from_secs(2)).await;
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
            Err(format!("gate timed out after {}s", timeout.as_secs()))
        }
    }
}

/// Returns true if an event emitted by a parallel worker counts as a
/// cross-inhibition veto/rejection for `AggregateMode::VetoOnFail`.
pub(crate) fn is_veto_event(event: &ralph_core::Event) -> bool {
    let topic = event.topic.as_str();
    let last_segment = topic.rsplit_once('.').map(|(_, suffix)| suffix);
    topic == "verify.rejected"
        || matches!(
            last_segment,
            Some("rejected" | "veto" | "failed" | "scope_violation")
        )
}
