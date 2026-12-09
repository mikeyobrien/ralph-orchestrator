//! Shared child-process environment setup for all backend executors.
//!
//! Every executor (`CliExecutor`, `PtyExecutor`, `AcpExecutor`, and ACP
//! terminals) must give child processes the same Ralph runtime environment so
//! `ralph emit` and backend-specific env overrides behave identically regardless
//! of execution mode.

use std::env;
use std::ffi::{OsStr, OsString};
use std::path::Path;

pub(crate) trait EnvTarget {
    fn set_env(&mut self, key: &OsStr, value: &OsStr);
}

impl EnvTarget for tokio::process::Command {
    fn set_env(&mut self, key: &OsStr, value: &OsStr) {
        self.env(key, value);
    }
}

impl EnvTarget for portable_pty::CommandBuilder {
    fn set_env(&mut self, key: &OsStr, value: &OsStr) {
        self.env(key, value);
    }
}

/// Computes the Ralph runtime environment variables for a child process
/// executing in `workspace_root`.
pub(crate) fn ralph_runtime_env(workspace_root: &Path) -> Vec<(OsString, OsString)> {
    let mut vars = Vec::new();

    if let Ok(current_exe) = env::current_exe() {
        if let Some(bin_dir) = current_exe.parent() {
            let mut path_entries = vec![bin_dir.to_path_buf()];
            if let Some(existing_path) = env::var_os("PATH") {
                path_entries.extend(env::split_paths(&existing_path));
            }
            if let Ok(joined_path) = env::join_paths(path_entries) {
                vars.push((OsString::from("PATH"), joined_path));
            }
        }
        vars.push((OsString::from("RALPH_BIN"), current_exe.into_os_string()));
    }

    vars.push((
        OsString::from("RALPH_WORKSPACE_ROOT"),
        workspace_root.as_os_str().to_os_string(),
    ));

    let marker = workspace_root.join(".ralph/current-events");
    if let Ok(relative) = std::fs::read_to_string(&marker) {
        let trimmed = relative.trim();
        if !trimmed.is_empty() {
            let abs = workspace_root.join(trimmed);
            vars.push((OsString::from("RALPH_EVENTS_FILE"), abs.into_os_string()));
        }
    }

    if Path::new("/var/tmp").is_dir() {
        let var_tmp = OsString::from("/var/tmp");
        vars.push((OsString::from("TMPDIR"), var_tmp.clone()));
        vars.push((OsString::from("TMP"), var_tmp.clone()));
        vars.push((OsString::from("TEMP"), var_tmp));
    }

    vars
}

/// Applies the shared Ralph runtime environment followed by any
/// backend-specific `env_vars` to `target`.
pub(crate) fn apply_child_env<T: EnvTarget>(
    target: &mut T,
    workspace_root: &Path,
    backend_env: &[(String, String)],
) {
    for (key, value) in ralph_runtime_env(workspace_root) {
        target.set_env(&key, &value);
    }
    for (key, value) in backend_env {
        target.set_env(OsStr::new(key), OsStr::new(value));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use tempfile::TempDir;

    fn env_map(workspace: &Path) -> HashMap<OsString, OsString> {
        ralph_runtime_env(workspace).into_iter().collect()
    }

    #[test]
    fn resolves_events_file_from_current_events_marker() {
        let dir = TempDir::new().unwrap();
        let ralph_dir = dir.path().join(".ralph");
        std::fs::create_dir_all(&ralph_dir).unwrap();
        std::fs::write(
            ralph_dir.join("current-events"),
            " .ralph/events-20260430.jsonl \n",
        )
        .unwrap();

        let vars = env_map(dir.path());
        assert_eq!(
            vars.get(OsStr::new("RALPH_WORKSPACE_ROOT")),
            Some(&dir.path().as_os_str().to_os_string())
        );
        assert_eq!(
            vars.get(OsStr::new("RALPH_EVENTS_FILE")),
            Some(
                &dir.path()
                    .join(".ralph/events-20260430.jsonl")
                    .into_os_string()
            )
        );
        assert!(vars.contains_key(OsStr::new("RALPH_BIN")));
    }

    #[test]
    fn skips_events_file_when_marker_is_empty_or_whitespace() {
        let dir = TempDir::new().unwrap();
        let ralph_dir = dir.path().join(".ralph");
        std::fs::create_dir_all(&ralph_dir).unwrap();
        std::fs::write(ralph_dir.join("current-events"), "   \n").unwrap();

        let vars = env_map(dir.path());
        assert!(
            !vars.contains_key(OsStr::new("RALPH_EVENTS_FILE")),
            "empty current-events marker must not set RALPH_EVENTS_FILE to workspace root"
        );
    }

    #[test]
    fn backend_env_overrides_runtime_env_in_apply_child_env() {
        struct Capture(Vec<(OsString, OsString)>);
        impl EnvTarget for Capture {
            fn set_env(&mut self, key: &OsStr, value: &OsStr) {
                self.0.push((key.to_os_string(), value.to_os_string()));
            }
        }

        let dir = TempDir::new().unwrap();
        let mut capture = Capture(Vec::new());
        let backend_env = vec![("CUSTOM_BACKEND_VAR".to_string(), "enabled".to_string())];
        apply_child_env(&mut capture, dir.path(), &backend_env);

        assert!(
            capture
                .0
                .iter()
                .any(|(k, v)| k == OsStr::new("CUSTOM_BACKEND_VAR") && v == OsStr::new("enabled"))
        );
    }
}
