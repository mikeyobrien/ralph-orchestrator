//! Backend-agnostic intra-iteration stall detection (`ProgressWatchdog`).
//!
//! Monitors normalized tool calls and lightweight workspace/events progress
//! probes during a single iteration. Detects three failure modes without
//! relying on prompt prose:
//! - [`StallTrigger::IdenticalReadLoop`]: repeating the same read-only
//!   `(tool, path, slice/query)` without intervening mutation or emit.
//! - [`StallTrigger::NoProgressToolCalls`]: completing too many tool calls
//!   since the last progress token without any new evidence or mutation.
//! - [`StallTrigger::NoProgressTimeout`]: wall-clock time elapsed since the
//!   last progress token while actively completing tool calls without
//!   progress. Never interrupts a single slow in-flight command mid-execution.

use crate::stream_handler::{SessionResult, StreamHandler};
use ralph_core::StallDetectionConfig;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Instant, SystemTime};

const MAX_DIRTY_FILES_TO_STAT: usize = 64;

/// Reason the [`ProgressWatchdog`] halted an iteration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StallTrigger {
    /// Repeated identical read-only tool call with zero intervening progress.
    IdenticalReadLoop { signature: String, count: u32 },
    /// Too many tool calls elapsed without any progress token.
    NoProgressToolCalls { calls: u32, limit: u32 },
    /// Too much wall-clock time elapsed between progress tokens while churning.
    NoProgressTimeout { elapsed_secs: u64, limit_secs: u64 },
}

impl StallTrigger {
    /// Concise single-line description suitable for logs, events, and prompts.
    pub fn summary(&self) -> String {
        match self {
            Self::IdenticalReadLoop { signature, count } => {
                format!("identical read repeated {count}x: {signature}")
            }
            Self::NoProgressToolCalls { calls, limit } => {
                format!("{calls} tool calls without progress (limit {limit})")
            }
            Self::NoProgressTimeout {
                elapsed_secs,
                limit_secs,
            } => {
                format!("{elapsed_secs}s elapsed without progress (limit {limit_secs}s)")
            }
        }
    }
}

impl fmt::Display for StallTrigger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.summary())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ToolKind {
    Read(&'static str),
    Mutate,
    Exec,
    Other,
}

#[derive(Debug, Clone)]
enum InFlightTool {
    Read,
    Mutate,
    Exec { cmd_sig: String, is_emit: bool },
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct WorkspaceFingerprint {
    events_marker: Vec<(PathBuf, u64, u128)>,
    git_hash: Option<u64>,
}

/// Tracks intra-iteration progress across tool calls and workspace probes.
#[derive(Debug)]
pub struct ProgressWatchdog {
    config: StallDetectionConfig,
    workspace_root: Option<PathBuf>,
    baseline_fp: WorkspaceFingerprint,
    seen_reads: HashMap<String, u32>,
    last_read_sig: Option<String>,
    consec_read_count: u32,
    seen_cmd_results: HashMap<String, HashSet<u64>>,
    in_flight: HashMap<String, InFlightTool>,
    no_progress_tool_calls: u32,
    last_progress_at: Instant,
    tripped: Option<StallTrigger>,
}

impl ProgressWatchdog {
    /// Creates an enabled or disabled watchdog based on `config.enabled`.
    pub fn new(config: StallDetectionConfig, workspace_root: Option<PathBuf>) -> Self {
        let now = Instant::now();
        Self::new_at(config, workspace_root, now)
    }

    /// Creates a watchdog anchored at an explicit `Instant` (deterministic tests).
    pub fn new_at(
        config: StallDetectionConfig,
        workspace_root: Option<PathBuf>,
        now: Instant,
    ) -> Self {
        let baseline_fp = if config.enabled {
            workspace_root
                .as_deref()
                .map(probe_workspace_fingerprint)
                .unwrap_or_default()
        } else {
            WorkspaceFingerprint::default()
        };

        Self {
            config,
            workspace_root,
            baseline_fp,
            seen_reads: HashMap::new(),
            last_read_sig: None,
            consec_read_count: 0,
            seen_cmd_results: HashMap::new(),
            in_flight: HashMap::new(),
            no_progress_tool_calls: 0,
            last_progress_at: now,
            tripped: None,
        }
    }

    /// Creates a disabled watchdog that never trips.
    pub fn disabled() -> Self {
        Self::new(
            StallDetectionConfig {
                enabled: false,
                ..StallDetectionConfig::default()
            },
            None,
        )
    }

    /// Returns whether detection is active.
    pub fn is_enabled(&self) -> bool {
        self.config.enabled
    }

    /// Returns the active stall trigger, if any.
    pub fn tripped(&self) -> Option<&StallTrigger> {
        self.tripped.as_ref()
    }

    /// Takes the recorded stall trigger, if any.
    pub fn take_tripped(&mut self) -> Option<StallTrigger> {
        self.tripped.take()
    }

    /// Records the start of a tool call.
    pub fn on_tool_call(&mut self, name: &str, id: &str, input: &Value) -> Option<StallTrigger> {
        self.on_tool_call_at(name, id, input, Instant::now())
    }

    /// Records the start of a tool call at an explicit timestamp.
    pub fn on_tool_call_at(
        &mut self,
        name: &str,
        id: &str,
        input: &Value,
        now: Instant,
    ) -> Option<StallTrigger> {
        if !self.config.enabled {
            return None;
        }
        if self.tripped.is_some() {
            return self.tripped.clone();
        }

        match classify_tool(name) {
            ToolKind::Mutate => {
                self.in_flight.insert(id.to_string(), InFlightTool::Mutate);
                self.reset_progress(now, true);
                None
            }
            ToolKind::Read(norm_tool) => {
                self.in_flight.insert(id.to_string(), InFlightTool::Read);
                let sig = canonical_read_signature(norm_tool, input);

                // Before calling a read duplicate, check whether a shell edit or
                // events emit changed the workspace since the previous baseline.
                if self.seen_reads.contains_key(&sig) && self.probe_and_reset_if_changed(now).0 {
                    // Workspace changed since prior read; treat this read as fresh evidence.
                    self.seen_reads.insert(sig.clone(), 1);
                    self.last_read_sig = Some(sig);
                    self.consec_read_count = 1;
                    return None;
                }

                if self.last_read_sig.as_deref() == Some(sig.as_str()) {
                    self.consec_read_count = self.consec_read_count.saturating_add(1);
                } else {
                    self.last_read_sig = Some(sig.clone());
                    self.consec_read_count = 1;
                }

                let prev_count = self.seen_reads.get(&sig).copied().unwrap_or(0);
                let total_count = prev_count.saturating_add(1);
                self.seen_reads.insert(sig.clone(), total_count);

                if prev_count == 0 {
                    // Distinct new evidence resets stall counters and clock,
                    // while retaining `seen_reads` so A -> B -> A -> B loops
                    // remain detectable until a mutation or emit occurs.
                    self.no_progress_tool_calls = 0;
                    self.last_progress_at = now;
                    return None;
                }

                self.no_progress_tool_calls = self.no_progress_tool_calls.saturating_add(1);

                if self.config.max_identical_reads > 0 {
                    let consec_limit = self.config.max_identical_reads;
                    let total_limit = self.config.max_identical_reads.saturating_add(1);
                    if self.consec_read_count >= consec_limit {
                        let trigger = StallTrigger::IdenticalReadLoop {
                            signature: sig,
                            count: self.consec_read_count,
                        };
                        self.tripped = Some(trigger.clone());
                        return Some(trigger);
                    }
                    if total_count >= total_limit {
                        let trigger = StallTrigger::IdenticalReadLoop {
                            signature: sig,
                            count: total_count,
                        };
                        self.tripped = Some(trigger.clone());
                        return Some(trigger);
                    }
                }

                self.check_no_progress_limits(now)
            }
            ToolKind::Exec => {
                let cmd_sig = canonical_command_signature(input);
                let is_emit = cmd_sig.contains("ralph emit");
                self.last_read_sig = None;
                self.consec_read_count = 0;
                self.in_flight
                    .insert(id.to_string(), InFlightTool::Exec { cmd_sig, is_emit });
                None
            }
            ToolKind::Other => {
                self.last_read_sig = None;
                self.consec_read_count = 0;
                self.in_flight.insert(id.to_string(), InFlightTool::Other);
                None
            }
        }
    }

    /// Records completion of a tool call.
    pub fn on_tool_result(&mut self, id: &str, output: &str) -> Option<StallTrigger> {
        self.on_tool_result_at(id, output, Instant::now())
    }

    /// Records completion of a tool call at an explicit timestamp.
    pub fn on_tool_result_at(
        &mut self,
        id: &str,
        output: &str,
        now: Instant,
    ) -> Option<StallTrigger> {
        if !self.config.enabled {
            return None;
        }
        if self.tripped.is_some() {
            return self.tripped.clone();
        }

        let tool = self.in_flight.remove(id)?;

        match tool {
            InFlightTool::Read => {
                // Already accounted for on `on_tool_call`.
                None
            }
            InFlightTool::Mutate => {
                self.refresh_baseline();
                self.reset_progress(now, true);
                None
            }
            InFlightTool::Exec { cmd_sig, is_emit } => {
                let (changed, events_advanced) = self.probe_and_reset_if_changed(now);
                if changed {
                    return None;
                }
                if is_emit && (events_advanced || output.contains("Event emitted:")) {
                    self.reset_progress(now, true);
                    return None;
                }

                let out_hash = hash_str(output);
                let is_new_output = self
                    .seen_cmd_results
                    .entry(cmd_sig)
                    .or_default()
                    .insert(out_hash);
                if is_new_output {
                    self.no_progress_tool_calls = 0;
                    self.last_progress_at = now;
                    return None;
                }

                self.no_progress_tool_calls = self.no_progress_tool_calls.saturating_add(1);
                self.check_no_progress_limits(now)
            }
            InFlightTool::Other => {
                if self.probe_and_reset_if_changed(now).0 {
                    return None;
                }
                self.no_progress_tool_calls = self.no_progress_tool_calls.saturating_add(1);
                self.check_no_progress_limits(now)
            }
        }
    }

    /// Conservative progress check for `OutputFormat::Text` output lines.
    ///
    /// Never trips on silence or tool counts — only checks workspace/events
    /// fingerprint when output arrives, tripping `NoProgressTimeout` if active
    /// text output continues beyond `no_progress_timeout_secs` without any
    /// workspace or events-file progress.
    pub fn on_text_activity(&mut self) -> Option<StallTrigger> {
        self.on_text_activity_at(Instant::now())
    }

    /// Timestamp-injectable variant of [`Self::on_text_activity`].
    pub fn on_text_activity_at(&mut self, now: Instant) -> Option<StallTrigger> {
        if !self.config.enabled || self.config.no_progress_timeout_secs == 0 {
            return None;
        }
        if self.tripped.is_some() {
            return self.tripped.clone();
        }
        if self.probe_and_reset_if_changed(now).0 {
            return None;
        }
        let elapsed_secs = now
            .saturating_duration_since(self.last_progress_at)
            .as_secs();
        if elapsed_secs >= self.config.no_progress_timeout_secs {
            let trigger = StallTrigger::NoProgressTimeout {
                elapsed_secs,
                limit_secs: self.config.no_progress_timeout_secs,
            };
            self.tripped = Some(trigger.clone());
            return Some(trigger);
        }
        None
    }

    fn check_no_progress_limits(&mut self, now: Instant) -> Option<StallTrigger> {
        if self.config.max_no_progress_tool_calls > 0
            && self.no_progress_tool_calls >= self.config.max_no_progress_tool_calls
        {
            let trigger = StallTrigger::NoProgressToolCalls {
                calls: self.no_progress_tool_calls,
                limit: self.config.max_no_progress_tool_calls,
            };
            self.tripped = Some(trigger.clone());
            return Some(trigger);
        }

        if self.config.no_progress_timeout_secs > 0 {
            let elapsed_secs = now
                .saturating_duration_since(self.last_progress_at)
                .as_secs();
            if elapsed_secs >= self.config.no_progress_timeout_secs {
                let trigger = StallTrigger::NoProgressTimeout {
                    elapsed_secs,
                    limit_secs: self.config.no_progress_timeout_secs,
                };
                self.tripped = Some(trigger.clone());
                return Some(trigger);
            }
        }

        None
    }

    fn reset_progress(&mut self, now: Instant, clear_evidence: bool) {
        if clear_evidence {
            self.seen_reads.clear();
            self.seen_cmd_results.clear();
            self.last_read_sig = None;
            self.consec_read_count = 0;
        }
        self.no_progress_tool_calls = 0;
        self.last_progress_at = now;
    }

    fn refresh_baseline(&mut self) {
        if let Some(root) = self.workspace_root.as_deref() {
            self.baseline_fp = probe_workspace_fingerprint(root);
        }
    }

    /// Probes workspace/events fingerprints; returns `(any_changed, events_changed)`.
    fn probe_and_reset_if_changed(&mut self, now: Instant) -> (bool, bool) {
        let Some(root) = self.workspace_root.as_deref() else {
            return (false, false);
        };
        let current = probe_workspace_fingerprint(root);
        let events_changed = current.events_marker != self.baseline_fp.events_marker;
        let git_changed = current.git_hash != self.baseline_fp.git_hash;
        if events_changed || git_changed {
            self.baseline_fp = current;
            self.reset_progress(now, true);
            (true, events_changed)
        } else {
            (false, false)
        }
    }
}

/// [`StreamHandler`] wrapper that feeds tool calls and results into a
/// [`ProgressWatchdog`] while forwarding every event untouched to `inner`.
pub struct WatchdogStreamHandler<'a, H: StreamHandler> {
    inner: &'a mut H,
    watchdog: &'a mut ProgressWatchdog,
}

impl<'a, H: StreamHandler> WatchdogStreamHandler<'a, H> {
    pub fn new(inner: &'a mut H, watchdog: &'a mut ProgressWatchdog) -> Self {
        Self { inner, watchdog }
    }
}

impl<H: StreamHandler> StreamHandler for WatchdogStreamHandler<'_, H> {
    fn on_text(&mut self, text: &str) {
        self.inner.on_text(text);
    }

    fn on_tool_call(&mut self, name: &str, id: &str, input: &Value) {
        self.watchdog.on_tool_call(name, id, input);
        self.inner.on_tool_call(name, id, input);
    }

    fn on_tool_result(&mut self, id: &str, output: &str) {
        self.watchdog.on_tool_result(id, output);
        self.inner.on_tool_result(id, output);
    }

    fn on_error(&mut self, error: &str) {
        self.inner.on_error(error);
    }

    fn on_complete(&mut self, result: &SessionResult) {
        self.inner.on_complete(result);
    }
}

/// Silent [`StreamHandler`] that feeds tool lifecycle events solely to a
/// [`ProgressWatchdog`] (used when the executor keeps writing raw NDJSON).
pub struct WatchdogOnlyHandler<'a> {
    watchdog: &'a mut ProgressWatchdog,
}

impl<'a> WatchdogOnlyHandler<'a> {
    pub fn new(watchdog: &'a mut ProgressWatchdog) -> Self {
        Self { watchdog }
    }
}

impl StreamHandler for WatchdogOnlyHandler<'_> {
    fn on_text(&mut self, _text: &str) {}

    fn on_tool_call(&mut self, name: &str, id: &str, input: &Value) {
        self.watchdog.on_tool_call(name, id, input);
    }

    fn on_tool_result(&mut self, id: &str, output: &str) {
        self.watchdog.on_tool_result(id, output);
    }

    fn on_error(&mut self, _error: &str) {}

    fn on_complete(&mut self, _result: &SessionResult) {}
}

fn classify_tool(name: &str) -> ToolKind {
    let lower = name.trim().to_ascii_lowercase();
    match lower.as_str() {
        "read_file" | "read" | "view_file" | "view_file_outline" | "view_code_item" => {
            ToolKind::Read("read")
        }
        "glob" | "find_by_name" | "find" => ToolKind::Read("glob"),
        "grep" | "grep_search" | "search" | "ripgrep" => ToolKind::Read("grep"),
        "list_dir" | "ls" | "list_files" => ToolKind::Read("ls"),
        "edit"
        | "write"
        | "multiedit"
        | "multi_edit"
        | "notebookedit"
        | "notebook_edit"
        | "edit_file"
        | "write_file"
        | "replace_file_content"
        | "multi_replace_file_content"
        | "apply_patch"
        | "patch"
        | "create_file"
        | "delete_file"
        | "str_replace"
        | "str_replace_editor"
        | "fs_write" => ToolKind::Mutate,
        "bash" | "run_command" | "shell" | "exec" | "command" | "execute_command"
        | "execute_bash" | "terminal" | "run_shell_command" => ToolKind::Exec,
        _ => ToolKind::Other,
    }
}

fn canonical_read_signature(norm_tool: &str, input: &Value) -> String {
    let path = first_str(
        input,
        &[
            "Path",
            "path",
            "file_path",
            "AbsolutePath",
            "DirectoryPath",
            "SearchPath",
            "target_file",
            "file",
            "uri",
            "dir",
        ],
    );
    let start = first_scalar(
        input,
        &["StartLine", "start_line", "offset", "Offset", "start"],
    );
    let end = first_scalar(input, &["EndLine", "end_line", "limit", "Limit", "end"]);
    let query = first_str(
        input,
        &[
            "pattern",
            "Pattern",
            "query",
            "Query",
            "SearchQuery",
            "glob",
            "regex",
            "include",
        ],
    );
    format!("{norm_tool}:{path}:{start}-{end}:{query}")
}

fn canonical_command_signature(input: &Value) -> String {
    let raw = first_str(input, &["CommandLine", "command", "cmd", "script"]);
    raw.trim().to_string()
}

fn first_str(value: &Value, keys: &[&str]) -> String {
    let Some(map) = value.as_object() else {
        return String::new();
    };
    for key in keys {
        if let Some(s) = map.get(*key).and_then(Value::as_str)
            && !s.is_empty()
        {
            return s.to_string();
        }
    }
    String::new()
}

fn first_scalar(value: &Value, keys: &[&str]) -> String {
    let Some(map) = value.as_object() else {
        return String::new();
    };
    for key in keys {
        if let Some(v) = map.get(*key) {
            match v {
                Value::Null => {}
                Value::String(s) if !s.is_empty() => return s.clone(),
                Value::Number(n) => return n.to_string(),
                Value::Bool(b) => return b.to_string(),
                _ => {}
            }
        }
    }
    String::new()
}

fn hash_str(s: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    s.hash(&mut hasher);
    hasher.finish()
}

fn file_stat_tuple(path: &Path) -> Option<(PathBuf, u64, u128)> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Some((path.to_path_buf(), meta.len(), mtime))
}

fn probe_events_marker(root: &Path) -> Vec<(PathBuf, u64, u128)> {
    let mut markers = Vec::new();
    let default_events = root.join(".ralph/events.jsonl");
    if let Some(stat) = file_stat_tuple(&default_events) {
        markers.push(stat);
    }

    let pointer = root.join(".ralph/current-events");
    if let Ok(raw) = std::fs::read_to_string(&pointer) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let p = Path::new(trimmed);
            let resolved = if p.is_absolute() {
                p.to_path_buf()
            } else {
                root.join(p)
            };
            if resolved != default_events
                && let Some(stat) = file_stat_tuple(&resolved)
            {
                markers.push(stat);
            }
        }
    }
    markers
}

fn probe_git_hash(root: &Path) -> Option<u64> {
    if !root.join(".git").exists() {
        return None;
    }

    let mut hasher = DefaultHasher::new();
    let head = Command::new("git")
        .args(["rev-parse", "--verify", "HEAD"])
        .current_dir(root)
        .output()
        .ok();
    if let Some(out) = head {
        out.status.success().hash(&mut hasher);
        out.stdout.hash(&mut hasher);
    }

    let status = Command::new("git")
        .args(["status", "--porcelain=v1", "--untracked-files=normal"])
        .current_dir(root)
        .output()
        .ok()?;
    status.status.success().hash(&mut hasher);
    status.stdout.hash(&mut hasher);

    // Also hash len+mtime for dirty files so editing an already-dirty file
    // changes the fingerprint even though `git status --porcelain` stays identical.
    let stdout = String::from_utf8_lossy(&status.stdout);
    for line in stdout.lines().take(MAX_DIRTY_FILES_TO_STAT) {
        if line.len() < 4 {
            continue;
        }
        let rel = line[3..].trim();
        let rel = rel.split_once(" -> ").map_or(rel, |(_, dst)| dst);
        let rel = rel.trim_matches('"');
        if let Some((_, len, mtime)) = file_stat_tuple(&root.join(rel)) {
            rel.hash(&mut hasher);
            len.hash(&mut hasher);
            mtime.hash(&mut hasher);
        }
    }

    Some(hasher.finish())
}

fn probe_workspace_fingerprint(root: &Path) -> WorkspaceFingerprint {
    WorkspaceFingerprint {
        events_marker: probe_events_marker(root),
        git_hash: probe_git_hash(root),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;
    use tempfile::TempDir;

    fn enabled_config() -> StallDetectionConfig {
        StallDetectionConfig {
            enabled: true,
            max_identical_reads: 2,
            max_no_progress_tool_calls: 8,
            no_progress_timeout_secs: 120,
            max_stalls: 2,
        }
    }

    #[test]
    fn catches_consecutive_identical_reads_across_backend_aliases() {
        let mut wd = ProgressWatchdog::new(enabled_config(), None);
        assert!(
            wd.on_tool_call(
                "Read",
                "1",
                &json!({"file_path": "src/main.rs", "offset": 1, "limit": 50})
            )
            .is_none()
        );
        let trigger = wd
            .on_tool_call(
                "read_file",
                "2",
                &json!({"Path": "src/main.rs", "StartLine": 1, "EndLine": 50}),
            )
            .expect("second identical read should trip");
        assert!(matches!(
            trigger,
            StallTrigger::IdenticalReadLoop { count: 2, .. }
        ));
    }

    #[test]
    fn catches_alternating_identical_reads_without_mutation() {
        let mut wd = ProgressWatchdog::new(enabled_config(), None);
        assert!(
            wd.on_tool_call("read_file", "1", &json!({"Path": "a.rs"}))
                .is_none()
        );
        assert!(
            wd.on_tool_call("read_file", "2", &json!({"Path": "b.rs"}))
                .is_none()
        );
        assert!(
            wd.on_tool_call("read_file", "3", &json!({"Path": "a.rs"}))
                .is_none()
        );
        assert!(
            wd.on_tool_call("read_file", "4", &json!({"Path": "b.rs"}))
                .is_none()
        );
        let trigger = wd
            .on_tool_call("read_file", "5", &json!({"Path": "a.rs"}))
            .expect("3rd total read of a.rs without mutation should trip");
        assert!(matches!(
            trigger,
            StallTrigger::IdenticalReadLoop { count: 3, .. }
        ));
    }

    #[test]
    fn allows_reading_many_distinct_files_to_orient() {
        let mut wd = ProgressWatchdog::new(enabled_config(), None);
        for i in 0..24 {
            let id = i.to_string();
            let path = format!("src/mod_{i}.rs");
            assert!(
                wd.on_tool_call("read_file", &id, &json!({"Path": path}))
                    .is_none(),
                "distinct file {i} must count as new evidence"
            );
            assert!(wd.on_tool_result(&id, "100 lines").is_none());
        }
    }

    #[test]
    fn mutation_resets_read_loop_state() {
        let mut wd = ProgressWatchdog::new(enabled_config(), None);
        assert!(
            wd.on_tool_call("read_file", "1", &json!({"Path": "a.rs"}))
                .is_none()
        );
        assert!(
            wd.on_tool_call("edit_file", "2", &json!({"Path": "a.rs"}))
                .is_none()
        );
        assert!(wd.on_tool_result("2", "ok").is_none());
        assert!(
            wd.on_tool_call("read_file", "3", &json!({"Path": "a.rs"}))
                .is_none(),
            "re-reading after edit must not trigger stall"
        );
    }

    #[test]
    fn identical_failing_bash_loop_trips_while_changing_output_resets() {
        let mut wd = ProgressWatchdog::new(enabled_config(), None);
        let cmd = json!({"command": "cargo test"});
        assert!(wd.on_tool_call("Bash", "0", &cmd).is_none());
        assert!(wd.on_tool_result("0", "error[E0308]: mismatch A").is_none());

        // New output hash resets progress.
        assert!(wd.on_tool_call("Bash", "1", &cmd).is_none());
        assert!(wd.on_tool_result("1", "error[E0308]: mismatch B").is_none());

        // Repeating the exact same failing output 8 times trips NoProgressToolCalls.
        let mut triggered = None;
        for i in 2..=12 {
            let id = i.to_string();
            assert!(wd.on_tool_call("Bash", &id, &cmd).is_none());
            if let Some(t) = wd.on_tool_result(&id, "error[E0308]: mismatch B") {
                triggered = Some((i, t));
                break;
            }
        }
        let (call_idx, trigger) = triggered.expect("identical failing bash loop must trip");
        assert_eq!(call_idx, 9);
        assert_eq!(
            trigger,
            StallTrigger::NoProgressToolCalls { calls: 8, limit: 8 }
        );
    }

    #[test]
    fn slow_single_command_never_trips_mid_run_and_resets_if_new_output() {
        let t0 = Instant::now();
        let mut wd = ProgressWatchdog::new_at(enabled_config(), None, t0);
        let cmd = json!({"CommandLine": "cargo test --workspace"});
        assert!(wd.on_tool_call_at("run_command", "1", &cmd, t0).is_none());

        // 300s later (> 120s timeout), the command finally completes with new output.
        let t1 = t0 + Duration::from_secs(300);
        assert!(
            wd.on_tool_result_at("1", "test result: ok. 3201 passed", t1)
                .is_none()
        );

        // Repeating the exact same command with identical output after 121s trips timeout.
        let t2 = t1 + Duration::from_secs(121);
        assert!(wd.on_tool_call_at("run_command", "2", &cmd, t1).is_none());
        let trigger = wd
            .on_tool_result_at("2", "test result: ok. 3201 passed", t2)
            .expect("repeat with identical output past timeout should trip");
        assert_eq!(
            trigger,
            StallTrigger::NoProgressTimeout {
                elapsed_secs: 121,
                limit_secs: 120
            }
        );
    }

    #[test]
    fn events_file_advance_resets_stall_state() {
        let dir = TempDir::new().unwrap();
        let ralph_dir = dir.path().join(".ralph");
        std::fs::create_dir_all(&ralph_dir).unwrap();
        let events_path = ralph_dir.join("events.jsonl");
        std::fs::write(&events_path, "").unwrap();

        let mut wd = ProgressWatchdog::new(enabled_config(), Some(dir.path().to_path_buf()));
        assert!(
            wd.on_tool_call("read_file", "1", &json!({"Path": "a.rs"}))
                .is_none()
        );
        std::fs::write(&events_path, "{\"topic\":\"plan.build\"}\n").unwrap();
        assert!(
            wd.on_tool_call("read_file", "2", &json!({"Path": "a.rs"}))
                .is_none(),
            "advancing .ralph/events.jsonl must reset stall state"
        );
    }

    #[test]
    fn text_activity_respects_workspace_progress_and_timeout() {
        let t0 = Instant::now();
        let mut wd = ProgressWatchdog::new_at(enabled_config(), None, t0);
        assert!(
            wd.on_text_activity_at(t0 + Duration::from_secs(60))
                .is_none()
        );
        let trigger = wd
            .on_text_activity_at(t0 + Duration::from_secs(125))
            .expect("sustained text output past timeout with no progress should trip");
        assert!(matches!(trigger, StallTrigger::NoProgressTimeout { .. }));
    }
}
