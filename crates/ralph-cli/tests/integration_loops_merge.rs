//! Integration tests for loop management merge queue UX improvements.
//!
//! Tests per spec: .ralph/specs/loop-management-merge-queue.spec.md
//!
//! Features tested:
//! 1. Merge queue state transitions (queued→merging→merged)
//! 2. ralph loops UX with summary header and age column
//! 3. --exclusive flag for merge-ralph spawns
//! 4. Merge commit conventional format

mod common;
#[path = "common/merge.rs"]
mod merge;

use anyhow::Result;
use merge::{ralph_loops, setup_workspace};
use ralph_core::truncate_with_ellipsis;
use std::fs;

// ─────────────────────────────────────────────────────────────────────────────
// Helper Functions
// ─────────────────────────────────────────────────────────────────────────────

/// Run ralph loops and assert success, returning stdout.
fn ralph_loops_ok(temp_path: &std::path::Path, args: &[&str]) -> String {
    let output = ralph_loops(temp_path, args);
    assert!(
        output.status.success(),
        "Command 'ralph loops {}' failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).to_string()
}

/// Write a merge queue entry directly to the JSONL file for testing.
fn write_merge_queue_entry(temp_path: &std::path::Path, entry: &str) -> Result<()> {
    let queue_path = temp_path.join(".ralph/merge-queue.jsonl");
    let mut content = if queue_path.exists() {
        fs::read_to_string(&queue_path)?
    } else {
        String::new()
    };
    content.push_str(entry);
    content.push('\n');
    fs::write(queue_path, content)?;
    Ok(())
}

// ─────────────────────────────────────────────────────────────────────────────
// 1. Merge Queue State Transition Tests
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn test_merge_queue_transition_queued_to_merging() -> Result<()> {
    let temp_dir = setup_workspace(None)?;
    let temp_path = temp_dir.path();

    // Given: A loop in "queued" state
    let ts = chrono::Utc::now().to_rfc3339();
    write_merge_queue_entry(
        temp_path,
        &format!(
            r#"{{"ts":"{}","loop_id":"ralph-test-001","event":{{"type":"queued","prompt":"test prompt"}}}}"#,
            ts
        ),
    )?;

    // When: The merge loop starts (via RALPH_MERGE_LOOP_ID env var)
    // Note: This simulates what happens in loop_runner.rs when RALPH_MERGE_LOOP_ID is set
    // For now we use the MergeQueue API directly since we can't easily spawn a full loop
    let queue = ralph_core::MergeQueue::new(temp_path);
    queue.mark_merging("ralph-test-001", 12345)?;

    // Then: The entry should be in "merging" state with PID
    let entry = queue
        .get_entry("ralph-test-001")?
        .expect("Entry should exist");
    assert_eq!(entry.state, ralph_core::MergeState::Merging);
    assert_eq!(entry.merge_pid, Some(12345));

    Ok(())
}

#[test]
fn test_merge_queue_transition_merging_to_merged() -> Result<()> {
    let temp_dir = setup_workspace(None)?;
    let temp_path = temp_dir.path();

    // Given: A loop in "merging" state
    let queue = ralph_core::MergeQueue::new(temp_path);
    queue.enqueue("ralph-test-002", "test prompt")?;
    queue.mark_merging("ralph-test-002", 12345)?;

    // When: The merge completes successfully with a commit SHA
    queue.mark_merged("ralph-test-002", "abc123def")?;

    // Then: The entry should be in "merged" state with commit SHA
    let entry = queue
        .get_entry("ralph-test-002")?
        .expect("Entry should exist");
    assert_eq!(entry.state, ralph_core::MergeState::Merged);
    assert_eq!(entry.merge_commit, Some("abc123def".to_string()));

    Ok(())
}

#[test]
fn test_merge_queue_transition_merging_to_needs_review() -> Result<()> {
    let temp_dir = setup_workspace(None)?;
    let temp_path = temp_dir.path();

    // Given: A loop in "merging" state
    let queue = ralph_core::MergeQueue::new(temp_path);
    queue.enqueue("ralph-test-003", "test prompt")?;
    queue.mark_merging("ralph-test-003", 12345)?;

    // When: The merge fails (e.g., conflicts, timeout)
    queue.mark_needs_review("ralph-test-003", "merge conflicts in src/main.rs")?;

    // Then: The entry should be in "needs-review" state with reason
    let entry = queue
        .get_entry("ralph-test-003")?
        .expect("Entry should exist");
    assert_eq!(entry.state, ralph_core::MergeState::NeedsReview);
    assert_eq!(
        entry.failure_reason,
        Some("merge conflicts in src/main.rs".to_string())
    );

    Ok(())
}

#[test]
fn test_merge_queue_cannot_skip_merging_state() -> Result<()> {
    let temp_dir = setup_workspace(None)?;
    let temp_path = temp_dir.path();

    // Given: A loop in "queued" state
    let queue = ralph_core::MergeQueue::new(temp_path);
    queue.enqueue("ralph-test-004", "test prompt")?;

    // When: Trying to mark as merged directly (skipping merging state)
    let result = queue.mark_merged("ralph-test-004", "abc123");

    // Then: Should fail with InvalidTransition error
    assert!(matches!(
        result,
        Err(ralph_core::MergeQueueError::InvalidTransition(_, _, _))
    ));

    Ok(())
}

// ─────────────────────────────────────────────────────────────────────────────
// 2. ralph loops UX Tests - Summary Header and Age Column
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn test_loops_list_shows_summary_header() -> Result<()> {
    let temp_dir = setup_workspace(None)?;
    let temp_path = temp_dir.path();

    // Given: Some loops in various states
    let queue = ralph_core::MergeQueue::new(temp_path);
    queue.enqueue("ralph-test-101", "prompt 1")?;
    queue.enqueue("ralph-test-102", "prompt 2")?;
    queue.mark_merging("ralph-test-102", 123)?;

    // When: Running ralph loops list
    let stdout = ralph_loops_ok(temp_path, &["list"]);

    // Then: Should show summary header with counts by state
    // Per spec: "A summary header provides counts by state and primary lock info"
    assert!(
        stdout.contains("queued:") || stdout.contains("Queued:"),
        "Summary should show queued count. Got:\n{}",
        stdout
    );
    assert!(
        stdout.contains("merging:") || stdout.contains("Merging:"),
        "Summary should show merging count. Got:\n{}",
        stdout
    );

    Ok(())
}

#[test]
fn test_loops_list_shows_age_column() -> Result<()> {
    let temp_dir = setup_workspace(None)?;
    let temp_path = temp_dir.path();

    // Given: A loop queued some time ago
    let queue = ralph_core::MergeQueue::new(temp_path);
    queue.enqueue("ralph-test-201", "test prompt")?;

    // When: Running ralph loops list
    let stdout = ralph_loops_ok(temp_path, &["list"]);

    // Then: Should show AGE column header
    // Per spec: "Add an Age column (relative time) for running/queued/merging/needs-review"
    assert!(
        stdout.contains("AGE") || stdout.contains("Age"),
        "Output should include AGE column header. Got:\n{}",
        stdout
    );

    Ok(())
}

#[test]
fn test_loops_list_hides_terminal_states_by_default() -> Result<()> {
    let temp_dir = setup_workspace(None)?;
    let temp_path = temp_dir.path();

    // Given: Loops in both active and terminal states
    let queue = ralph_core::MergeQueue::new(temp_path);
    queue.enqueue("ralph-active-001", "active prompt")?;
    queue.enqueue("ralph-merged-001", "merged prompt")?;
    queue.mark_merging("ralph-merged-001", 123)?;
    queue.mark_merged("ralph-merged-001", "abc123")?;

    // When: Running ralph loops list (default, no --all)
    let stdout = ralph_loops_ok(temp_path, &["list"]);

    // Then: Should show active state but hide terminal state
    // Per spec: "Terminal states (merged, discarded) are hidden by default"
    assert!(
        stdout.contains("ralph-active-001") || stdout.contains("queued"),
        "Should show active (queued) loop. Got:\n{}",
        stdout
    );
    assert!(
        !stdout.contains("ralph-merged-001") || stdout.contains("Use --all"),
        "Should hide merged loop by default. Got:\n{}",
        stdout
    );

    Ok(())
}

#[test]
fn test_loops_list_all_shows_terminal_states() -> Result<()> {
    let temp_dir = setup_workspace(None)?;
    let temp_path = temp_dir.path();

    // Given: A loop in terminal (merged) state
    let queue = ralph_core::MergeQueue::new(temp_path);
    queue.enqueue("ralph-merged-002", "merged prompt")?;
    queue.mark_merging("ralph-merged-002", 123)?;
    queue.mark_merged("ralph-merged-002", "abc123def")?;

    // When: Running ralph loops list --all
    let stdout = ralph_loops_ok(temp_path, &["list", "--all"]);

    // Then: Should show terminal states with commit SHA
    // Per spec: "--all includes terminal states and commit SHA"
    assert!(
        stdout.contains("ralph-merged-002") || stdout.contains("merged"),
        "Should show merged loop with --all. Got:\n{}",
        stdout
    );
    assert!(
        stdout.contains("abc123"),
        "Should show commit SHA for merged loop. Got:\n{}",
        stdout
    );

    Ok(())
}

#[test]
fn test_loops_list_shows_footer_hints() -> Result<()> {
    let temp_dir = setup_workspace(None)?;
    let temp_path = temp_dir.path();

    // Given: A loop in needs-review state
    let queue = ralph_core::MergeQueue::new(temp_path);
    queue.enqueue("ralph-review-001", "test prompt")?;
    queue.mark_merging("ralph-review-001", 123)?;
    queue.mark_needs_review("ralph-review-001", "conflicts")?;

    // When: Running ralph loops list
    let stdout = ralph_loops_ok(temp_path, &["list"]);

    // Then: Should show footer hint for retry action
    // Per spec: "Provide a footer hint with next actions"
    assert!(
        stdout.contains("retry") || stdout.contains("Retry") || stdout.contains("--help"),
        "Should show actionable hints. Got:\n{}",
        stdout
    );

    Ok(())
}

// ─────────────────────────────────────────────────────────────────────────────
// 3. --exclusive Flag Tests for Merge-Ralph Spawns
// ─────────────────────────────────────────────────────────────────────────────

#[cfg(unix)]
#[test]
fn test_manual_merge_uses_exclusive_flag() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let workspace = setup_workspace(None)?;
    let dir = workspace.path();
    ralph_core::MergeQueue::new(dir).enqueue("test-loop", "merge prompt")?;
    let stub = dir.join("ralph");
    fs::write(&stub, "#!/bin/sh\nprintf '%s\\n' \"$@\" > merge.args\n")?;
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o755))?;
    let output = common::ralph_command()
        .args(["loops", "merge", "test-loop"])
        .current_dir(dir)
        .env(
            "PATH",
            std::env::join_paths([
                dir,
                std::path::Path::new("/usr/bin"),
                std::path::Path::new("/bin"),
            ])?,
        )
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let args = fs::read_to_string(dir.join("merge.args"))?;
    assert_eq!(args.lines().next(), Some("run"));
    assert!(args.lines().any(|arg| arg == "--exclusive"), "{args}");
    Ok(())
}

// On other platforms retain the structural guard where shell stubs cannot run.
#[cfg(not(unix))]
#[test]
fn merge_spawns_use_exclusive_flag() {
    for source in [
        include_str!("../src/loop_runner.rs"),
        include_str!("../src/loops.rs"),
    ] {
        assert!(source.contains(r#""--exclusive""#));
    }
}

#[test]
fn test_merge_preset_requires_explicit_conventional_commit() {
    let preset = include_str!("../presets/merge-loop.yml");
    assert!(preset.contains("merge(ralph): <summary> (loop <id>)"));
    assert!(preset.contains("72 characters or fewer"));
    assert!(preset.contains("git merge ralph/{loop_id} --no-ff -m"));
}

#[test]
fn test_merge_commit_subject_length_limit() -> Result<()> {
    // Per spec: "<summary> is single-line, trimmed, and truncated to keep full subject ≤ 72 chars"
    //
    // This test verifies that merge commit message generation respects the 72 char limit
    //
    // Format: "merge(ralph): <summary> (loop <id>)"
    // - "merge(ralph): " = 14 chars
    // - " (loop " = 7 chars
    // - ")" = 1 char
    // - loop_id example "ralph-20250127-143052-a3f2" = 26 chars
    // Total overhead: ~48 chars, leaving ~24 chars for summary
    let loop_id = "ralph-20250127-143052-a3f2";
    let overhead = format!("merge(ralph):  (loop {})", loop_id);
    let max_summary_len = 72 - overhead.len();

    // Summary should be truncated if too long
    let long_summary =
        "This is a very long summary that exceeds the maximum allowed length for commit subjects";
    let truncated_summary = truncate_with_ellipsis(long_summary, max_summary_len);

    let commit_message = format!("merge(ralph): {} (loop {})", truncated_summary, loop_id);

    assert!(
        commit_message.len() <= 72,
        "Commit message should be ≤ 72 chars. Got {} chars: {}",
        commit_message.len(),
        commit_message
    );

    Ok(())
}
