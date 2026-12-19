use anyhow::{Context, Result};
use std::fs;
use std::path::Path;

/// ANSI color codes for terminal output.
pub mod colors {
    pub const RESET: &str = "\x1b[0m";
    pub const BOLD: &str = "\x1b[1m";
    pub const BOLD_CYAN: &str = "\x1b[1m\x1b[36m";
    pub const DIM: &str = "\x1b[2m";
    pub const GREEN: &str = "\x1b[32m";
    pub const YELLOW: &str = "\x1b[33m";
    pub const RED: &str = "\x1b[31m";
    pub const CYAN: &str = "\x1b[36m";
    pub const BLUE: &str = "\x1b[34m";
    pub const MAGENTA: &str = "\x1b[35m";
}

/// Paint only the formatted value so alignment and precision ignore ANSI bytes.
pub struct Styled<T>(pub bool, pub &'static str, pub T);

impl<T: std::fmt::Display> std::fmt::Display for Styled<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if !self.0 {
            return self.2.fmt(f);
        }
        f.write_str(self.1)?;
        self.2.fmt(f)?;
        f.write_str(colors::RESET)
    }
}

/// Print a color-aware confirmation. Plain output omits the check mark.
pub fn print_success(use_colors: bool, message: impl std::fmt::Display) {
    if use_colors {
        println!("{} {message}", Styled(true, colors::GREEN, "✓"));
    } else {
        println!("{message}");
    }
}

/// Clean diagnostic logs from .ralph/diagnostics directory.
pub fn clean_diagnostics(workspace_root: &Path, use_colors: bool, dry_run: bool) -> Result<()> {
    let path = workspace_root.join(".ralph/diagnostics");
    clean_directory(&path, use_colors, dry_run, || {
        if let Ok(entries) = fs::read_dir(&path) {
            println!("  ({} session directories)", entries.count());
        }
        Ok(())
    })
}

/// Clean a workspace directory, running the command's preview only for a dry run.
pub fn clean_directory(
    path: &Path,
    use_colors: bool,
    dry_run: bool,
    preview: impl FnOnce() -> Result<()>,
) -> Result<()> {
    if !path.exists() {
        println!(
            "{} Directory '{}' does not exist",
            Styled(use_colors, colors::DIM, "Nothing to clean:"),
            path.display()
        );
        return Ok(());
    }
    if dry_run {
        println!(
            "{} Would delete directory and all contents:",
            Styled(use_colors, colors::CYAN, "Dry run mode:")
        );
        println!("  {}", path.display());
        return preview();
    }

    fs::remove_dir_all(path).with_context(|| {
        format!(
            "Failed to delete directory '{}'. Check permissions and try again.",
            path.display()
        )
    })?;
    print_success(
        use_colors,
        format_args!("Cleaned: Deleted '{}' and all contents", path.display()),
    );
    Ok(())
}

/// Collect event run-history artifacts under `.ralph/`: `events.jsonl`,
/// `events-*.jsonl`, and the `current-events` marker.
fn event_artifacts(workspace_root: &Path) -> Vec<std::path::PathBuf> {
    let ralph_dir = workspace_root.join(".ralph");
    let mut found = Vec::new();

    let marker = ralph_dir.join("current-events");
    if marker.exists() {
        found.push(marker);
    }

    if let Ok(entries) = fs::read_dir(&ralph_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.ends_with(".jsonl") && (name == "events.jsonl" || name.starts_with("events-")) {
                found.push(entry.path());
            }
        }
    }

    found.sort();
    found
}

/// Clean event run history (`events*.jsonl` + `current-events` marker) from `.ralph/`
pub fn clean_events(workspace_root: &Path, use_colors: bool, dry_run: bool) -> Result<()> {
    let targets = event_artifacts(workspace_root);

    if targets.is_empty() {
        println!(
            "{} No event files found in '{}'",
            Styled(use_colors, colors::DIM, "Nothing to clean:"),
            workspace_root.join(".ralph").display()
        );
        return Ok(());
    }

    if dry_run {
        println!(
            "{} Would delete event files:",
            Styled(use_colors, colors::CYAN, "Dry run mode:")
        );
    } else {
        for path in &targets {
            fs::remove_file(path).with_context(|| {
                format!(
                    "Failed to delete '{}'. Check permissions and try again.",
                    path.display()
                )
            })?;
        }
        print_success(
            use_colors,
            format_args!("Cleaned: Deleted {} event file(s)", targets.len()),
        );
    }
    for path in &targets {
        println!("  {}", path.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_diagnostics_no_dir_is_ok() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let result = clean_diagnostics(temp_dir.path(), false, false);
        assert!(result.is_ok());
        assert!(!temp_dir.path().join(".ralph/diagnostics").exists());
    }

    #[test]
    fn clean_diagnostics_dry_run_keeps_dir() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let diagnostics_dir = temp_dir.path().join(".ralph/diagnostics");
        std::fs::create_dir_all(&diagnostics_dir).expect("create diagnostics");
        std::fs::write(diagnostics_dir.join("session.log"), "data").expect("write log");

        clean_diagnostics(temp_dir.path(), false, true).expect("dry run");
        assert!(diagnostics_dir.exists());
    }

    #[test]
    fn clean_diagnostics_deletes_dir() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let diagnostics_dir = temp_dir.path().join(".ralph/diagnostics");
        std::fs::create_dir_all(&diagnostics_dir).expect("create diagnostics");
        std::fs::write(diagnostics_dir.join("session.log"), "data").expect("write log");

        clean_diagnostics(temp_dir.path(), false, false).expect("clean diagnostics");
        assert!(!diagnostics_dir.exists());
    }

    /// Creates a `.ralph/` with event artifacts plus non-event files that must survive.
    fn events_fixture() -> tempfile::TempDir {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let ralph_dir = temp_dir.path().join(".ralph");
        std::fs::create_dir_all(ralph_dir.join("specs")).expect("create .ralph");
        for name in [
            "events.jsonl",
            "events-20260101-000000.jsonl",
            "current-events",
            "loops.json",
            "merge-queue.jsonl",
            "events-notes.md",
        ] {
            std::fs::write(ralph_dir.join(name), "x").expect("write fixture");
        }
        std::fs::write(ralph_dir.join("specs/plan.md"), "x").expect("write spec");
        temp_dir
    }

    #[test]
    fn clean_events_no_files_is_ok() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        assert!(clean_events(temp_dir.path(), false, false).is_ok());
    }

    #[test]
    fn clean_events_dry_run_keeps_files() {
        let temp_dir = events_fixture();
        clean_events(temp_dir.path(), false, true).expect("dry run");
        assert!(temp_dir.path().join(".ralph/events.jsonl").exists());
        assert!(temp_dir.path().join(".ralph/current-events").exists());
    }

    #[test]
    fn clean_events_deletes_only_event_artifacts() {
        let temp_dir = events_fixture();
        clean_events(temp_dir.path(), false, false).expect("clean events");

        let ralph_dir = temp_dir.path().join(".ralph");
        for gone in [
            "events.jsonl",
            "events-20260101-000000.jsonl",
            "current-events",
        ] {
            assert!(!ralph_dir.join(gone).exists(), "{gone} should be deleted");
        }
        for kept in ["loops.json", "merge-queue.jsonl", "events-notes.md"] {
            assert!(ralph_dir.join(kept).exists(), "{kept} should survive");
        }
        assert!(ralph_dir.join("specs/plan.md").exists());
    }
}
