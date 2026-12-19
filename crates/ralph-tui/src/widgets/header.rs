use crate::state::{TuiState, UpdateStatus};
use ralph_core::truncate_with_ellipsis;
use ratatui::{
    style::Color,
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};
use unicode_width::UnicodeWidthStr;

// ============================================================================
// Width Breakpoints for Priority-Based Progressive Disclosure
// ============================================================================
// At narrower widths, lower-priority components are hidden or compressed.
//
// Priority levels (lower number = more important, always shown):
// - Priority 1: Iteration counter [iter N/M] - always shown (TUI pagination)
// - Priority 2: Mode indicator [LIVE]/[REVIEW] (▶/◀ compressed) - always shown
// - Priority 3: Hat display, Scroll indicator - compressed at 50
// - Priority 4: Iteration elapsed time MM:SS - hidden at 50
// - Priority 5: Idle countdown - hidden at 40
// - Priority 6: Help hint - hidden at 65
// ============================================================================

/// Width breakpoint constants
const WIDTH_FULL: u16 = 80; // Show everything including help hint
#[allow(dead_code)] // Kept for documentation of breakpoint tiers
const WIDTH_HIDE_HELP: u16 = 65; // Below this: help hint hidden
const WIDTH_SHOW_BRANCH: u16 = 65; // Below this: hide branch name
const WIDTH_COMPRESS: u16 = 50; // Compress mode/hat, hide time
const WIDTH_MINIMAL: u16 = 40; // Hide idle countdown

/// Renders the header widget with priority-based progressive disclosure.
///
/// At narrower terminal widths, lower-priority components are hidden or compressed
/// to ensure critical information (iteration, mode) remains visible.
pub fn render(state: &TuiState, width: u16) -> Paragraph<'static> {
    let mut left_spans = vec![];
    let wide = width > WIDTH_COMPRESS;

    // Priority 1: Iteration counter or status indicator - ALWAYS shown
    if state.wave_view_active {
        // Wave view: show [worker N/M] instead of [iter N/M]
        let total = state
            .wave_info_for_wave_view()
            .map(|w| w.total)
            .unwrap_or(0);
        let worker_display = format!("[worker {}/{}]", state.wave_view_index + 1, total);
        left_spans.push(Span::styled(worker_display, Color::Magenta));
    } else if state.subprocess_error.is_some() {
        left_spans.push(Span::styled("[ERROR]", Color::Red));
    } else if state.iterations.is_empty() && state.last_event.is_none() {
        // No events received yet — subprocess RPC connection not established
        left_spans.push(Span::styled("[connecting]", Color::DarkGray));
    } else {
        // Uses TUI pagination state (current_view/total_iterations) not Ralph loop iteration
        let current = state
            .current_iteration()
            .map(|buffer| buffer.number)
            .unwrap_or_else(|| (state.current_view + 1) as u32);
        let total_iterations = state.total_iterations() as u32;
        let total_display = state.max_iterations.unwrap_or(total_iterations);
        let iter_display = format!("[iter {}/{}]", current, total_display);
        left_spans.push(Span::raw(iter_display));
    }

    // Priority 4: Elapsed time (iteration or wave) - hidden at WIDTH_COMPRESS and below
    if wide {
        let elapsed = if let Some(ref wave) = state.wave_active {
            // Live wave timer replaces the iteration timer
            Some(wave.started_at.elapsed())
        } else {
            state.get_iteration_elapsed()
        };
        if let Some(elapsed) = elapsed {
            let total_secs = elapsed.as_secs();
            let mins = total_secs / 60;
            let secs = total_secs % 60;
            left_spans.push(Span::raw(format!(" {mins:02}:{secs:02}")));
        }
    }

    // Priority 3: Hat display - compressed at WIDTH_COMPRESS and below
    left_spans.push(Span::raw(" | "));
    let iteration_finished = state.current_iteration().and_then(|b| b.elapsed).is_some();
    let hat_display = if iteration_finished && state.pending_hat.is_some() {
        // Iteration done and next hat is known — show it instead of the stale frozen hat
        state.get_pending_hat_display()
    } else {
        // In-progress / no iteration / no pending hat — frozen hat, fall back to pending
        state
            .current_iteration_hat_display()
            .map(|d| d.to_string())
            .unwrap_or_else(|| state.get_pending_hat_display())
    };
    if !wide {
        let emoji = hat_display.chars().next().unwrap_or('?');
        left_spans.push(Span::raw(emoji.to_string()));
    } else if let Some(wave) = &state.wave_active {
        left_spans.push(Span::raw(format!("{} ", wave.hat_name)));
        left_spans.push(Span::styled(
            format!("[wave {}/{}]", wave.completed, wave.total),
            Color::Magenta,
        ));
    } else {
        let label = match state.current_iteration_backend() {
            Some(backend) => format!("{hat_display} @{backend}"),
            None => hat_display,
        };
        left_spans.push(Span::raw(label));
    }

    // Priority 5: Idle countdown - hidden at WIDTH_MINIMAL and below
    if let Some(idle) = state.idle_timeout_remaining
        && width > WIDTH_MINIMAL
    {
        left_spans.push(Span::raw(format!(" | idle: {}s", idle.as_secs())));
    }

    // Priority 2: Mode indicator - ALWAYS shown (compressed at WIDTH_COMPRESS and below)
    // Shows [WAVE] in wave view, [LIVE] when following latest, [REVIEW] when viewing history
    left_spans.push(Span::raw(" | "));
    let (label, icon, color) = if state.wave_view_active {
        ("[WAVE]", "W", Color::Magenta)
    } else if state.following_latest {
        ("[LIVE]", "▶", Color::Green)
    } else {
        ("[REVIEW]", "◀", Color::Yellow)
    };
    left_spans.push(Span::styled(if wide { label } else { icon }, color));
    if state.in_scroll_mode {
        let scroll = if wide { " [SCROLL]" } else { " [S]" };
        left_spans.push(Span::styled(scroll, Color::Cyan));
    }

    if let Some(branch) = state.current_branch()
        && width >= WIDTH_SHOW_BRANCH
    {
        let prefix = " | git:";
        let available_width = (width as usize).saturating_sub(spans_width(&left_spans));

        if available_width > prefix.len() + 3 {
            let branch = truncate_with_ellipsis(branch, available_width - prefix.len());
            left_spans.push(Span::styled(format!("{prefix}{branch}"), Color::Cyan));
        }
    }

    // Priority 6: Help hint - shown only at WIDTH_FULL (80+)
    let help_hint = " | ? help";
    if width >= WIDTH_FULL && spans_width(&left_spans) + help_hint.len() <= width as usize {
        left_spans.push(Span::styled(help_hint, Color::DarkGray));
    }

    let left_width = spans_width(&left_spans);
    if let Some(right_spans) = update_badge_spans(state, width, left_width) {
        let gap = width as usize - left_width - spans_width(&right_spans);
        left_spans.push(Span::raw(" ".repeat(gap)));
        left_spans.extend(right_spans);
    }

    let line = Line::from(left_spans);
    let block = Block::default().borders(Borders::BOTTOM);
    Paragraph::new(line).block(block)
}

fn spans_width(spans: &[Span<'_>]) -> usize {
    spans
        .iter()
        .map(|span| UnicodeWidthStr::width(span.content.as_ref()))
        .sum()
}

fn update_badge_spans(
    state: &TuiState,
    width: u16,
    left_width: usize,
) -> Option<Vec<Span<'static>>> {
    let update = match &state.update_status {
        UpdateStatus::Available { latest } => Some(latest),
        _ => None,
    };
    // A later major version is flagged apart from an update: it has breaking changes,
    // and updating does not install it.
    let major = state.new_major.as_ref().map(|release| &release.version);

    let tiers = [
        (
            width >= WIDTH_FULL,
            update.map(|latest| format!("[update {latest}]")),
            major.map(|version| format!("[{version} is out: breaking changes]")),
        ),
        (
            width >= WIDTH_HIDE_HELP,
            update.map(|latest| format!("[↑ {latest}]")),
            major.map(|version| format!("[{version}: breaking]")),
        ),
        (width > WIDTH_MINIMAL, update.map(|_| "↑".to_string()), None),
    ];
    let badges = |update: &Option<String>, major: &Option<String>| {
        let mut spans = Vec::new();
        if let Some(label) = update {
            spans.push(Span::styled(label.clone(), Color::Yellow));
        }
        if let Some(label) = major {
            if !spans.is_empty() {
                spans.push(Span::raw(" "));
            }
            spans.push(Span::styled(label.clone(), Color::Magenta));
        }
        spans
    };

    // Both badges where they fit, then the update alone.
    let allowed = || tiers.iter().filter(|(allowed, _, _)| *allowed);
    allowed()
        .map(|(_, update, major)| badges(update, major))
        .chain(allowed().map(|(_, update, _)| badges(update, &None)))
        .filter(|candidate| !candidate.is_empty())
        .find(|candidate| left_width + 1 + spans_width(candidate) <= width as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::tests::{assert_hides, assert_shows, render_bar};
    use ralph_proto::{Event, HatId};
    use std::time::{Duration, Instant};

    fn render_to_string(state: &TuiState) -> String {
        render_to_string_with_width(state, 80)
    }

    fn render_to_string_with_width(state: &TuiState, width: u16) -> String {
        render_bar(render(state, width), width)
    }

    #[test]
    fn header_shows_iteration_position() {
        // Now uses TUI pagination state (current_view/total_iterations)
        let mut state = TuiState::new();
        state.start_new_iteration();
        state.start_new_iteration();
        state.start_new_iteration();
        state.current_view = 2; // Viewing iteration 3

        let text = render_to_string(&state);
        assert_shows(&text, "[iter 3/3]");
    }

    #[test]
    fn header_shows_iteration_at_first() {
        // Viewing first of multiple iterations
        let mut state = TuiState::new();
        state.start_new_iteration();
        state.start_new_iteration();
        state.start_new_iteration();
        state.current_view = 0; // Viewing first iteration

        let text = render_to_string(&state);
        assert_shows(&text, "[iter 1/3]");
    }

    #[test]
    fn header_uses_max_iterations_when_available() {
        let mut state = TuiState::new();
        state.max_iterations = Some(50);
        state.start_new_iteration();

        let text = render_to_string(&state);
        assert_shows(&text, "[iter 1/50]");
    }

    #[test]
    fn header_shows_elapsed_time() {
        let mut state = TuiState::new();
        let event = Event::new("task.start", "");
        state.update(&event);

        // Simulate 4 minutes 32 seconds elapsed for current iteration
        state.iteration_started = Some(
            std::time::Instant::now()
                .checked_sub(Duration::from_secs(272))
                .unwrap(),
        );

        let text = render_to_string(&state);
        assert_shows(&text, "04:32");
    }

    #[test]
    fn header_shows_hat() {
        let mut state = TuiState::new();
        state.pending_hat = Some((HatId::new("builder"), "🔨Builder".to_string()));

        let text = render_to_string(&state);
        assert_shows(&text, "Builder");
    }

    #[test]
    fn header_uses_iteration_metadata_for_review() {
        let mut state = TuiState::new();
        state.start_new_iteration_with_metadata(
            Some("🔨 Builder".to_string()),
            Some("claude".to_string()),
        );
        if let Some(iteration) = state.iterations.get_mut(0) {
            iteration.elapsed = Some(Duration::from_secs(125));
        }
        state.start_new_iteration_with_metadata(
            Some("🧪 Reviewer".to_string()),
            Some("kiro".to_string()),
        );
        state.current_view = 0; // Review first iteration

        let text = render_to_string(&state);
        assert_shows(&text, "Builder");
        assert_shows(&text, "@claude");
        assert_shows(&text, "02:05");
    }

    #[test]
    fn header_uses_per_iteration_hat_from_events_when_reviewing() {
        use std::collections::HashMap;

        let mut hat_map = HashMap::new();
        hat_map.insert(
            "review.security".to_string(),
            (HatId::new("security_reviewer"), "🛡Security".to_string()),
        );
        hat_map.insert(
            "review.correctness".to_string(),
            (
                HatId::new("correctness_reviewer"),
                "🧪Correctness".to_string(),
            ),
        );

        let mut state = TuiState::with_hat_map(hat_map);

        state.update(&Event::new("review.security", "Check auth"));
        state.start_new_iteration();

        state.update(&Event::new("review.correctness", "Check logic"));
        state.start_new_iteration();

        state.current_view = 0;
        state.following_latest = false;

        let text = render_to_string(&state);
        assert_shows(&text, "Security");
        assert_hides(&text, "Correctness");
    }

    #[test]
    fn header_review_uses_frozen_elapsed_and_backend_from_events() {
        use std::collections::HashMap;

        let mut hat_map = HashMap::new();
        hat_map.insert(
            "build.done".to_string(),
            (HatId::new("planner"), "📋Planner".to_string()),
        );

        let mut state = TuiState::with_hat_map(hat_map);

        state.start_new_iteration_with_metadata(
            Some("🔨 Builder".to_string()),
            Some("claude".to_string()),
        );
        if let Some(iteration) = state.iterations.first_mut() {
            iteration.started_at = Some(
                Instant::now()
                    .checked_sub(Duration::from_secs(125))
                    .expect("instant should support backdating"),
            );
        }

        state.update(&Event::new("build.done", "Done"));
        let elapsed = state
            .iterations
            .first()
            .and_then(|iteration| iteration.elapsed)
            .expect("iteration elapsed should be frozen on build.done");

        state.start_new_iteration_with_metadata(
            Some("🧪 Reviewer".to_string()),
            Some("kiro".to_string()),
        );
        state.current_view = 0;
        state.following_latest = false;

        let total_secs = elapsed.as_secs();
        let mins = total_secs / 60;
        let secs = total_secs % 60;
        let expected_time = format!("{mins:02}:{secs:02}");

        let text = render_to_string(&state);
        assert_shows(&text, "@claude");
        assert_shows(&text, &expected_time);
        assert_hides(&text, "@kiro");
    }

    #[test]
    fn header_shows_idle_countdown_when_present() {
        let mut state = TuiState::new();
        state.idle_timeout_remaining = Some(Duration::from_secs(25));

        let text = render_to_string(&state);
        assert_shows(&text, "idle: 25s");
    }

    #[test]
    fn header_hides_idle_countdown_when_none() {
        let mut state = TuiState::new();
        state.idle_timeout_remaining = None;

        let text = render_to_string(&state);
        assert_hides(&text, "idle:");
    }

    #[test]
    fn header_shows_scroll_indicator() {
        let mut state = TuiState::new();
        state.in_scroll_mode = true;

        let text = render_to_string(&state);
        assert_shows(&text, "[SCROLL]");
    }

    #[test]
    fn header_full_format() {
        let mut state = TuiState::new();
        let event = Event::new("task.start", "");
        state.update(&event);

        // Set up TUI pagination state (10 iterations, viewing iteration 3)
        for _ in 0..10 {
            state.start_new_iteration();
        }
        state.current_view = 2; // Viewing iteration 3 of 10
        state.following_latest = true;

        if let Some(iteration) = state.iterations.get_mut(2) {
            iteration.elapsed = Some(Duration::from_secs(272));
            iteration.hat_display = Some("🔨Builder".to_string());
        }
        state.pending_hat = Some((HatId::new("builder"), "🔨Builder".to_string()));
        state.idle_timeout_remaining = Some(Duration::from_secs(25));
        state.in_scroll_mode = true;

        let text = render_to_string(&state);

        // Verify all components present
        assert_shows(&text, "[iter 3/10]");
        assert_shows(&text, "04:32");
        assert_shows(&text, "Builder");
        assert_shows(&text, "idle: 25s");
        assert_shows(&text, "[LIVE]");
        assert_shows(&text, "[SCROLL]");
        assert_shows(&text, "? help");
    }

    // =========================================================================
    // Priority-Based Progressive Disclosure Tests
    // =========================================================================

    fn create_full_state() -> TuiState {
        let mut state = TuiState::new();
        let event = Event::new("task.start", "");
        state.update(&event);

        // Set up TUI pagination state (10 iterations, viewing iteration 3)
        for _ in 0..10 {
            state.start_new_iteration();
        }
        state.current_view = 2; // Viewing iteration 3 of 10
        state.following_latest = true; // In LIVE mode

        if let Some(iteration) = state.iterations.get_mut(2) {
            iteration.elapsed = Some(Duration::from_secs(272));
            iteration.hat_display = Some("🔨Builder".to_string());
        }
        state.pending_hat = Some((HatId::new("builder"), "🔨Builder".to_string()));
        state.idle_timeout_remaining = Some(Duration::from_secs(25));
        state.in_scroll_mode = true;
        state
    }

    #[test]
    fn header_at_80_chars_shows_help_hint() {
        // At 80+ chars, help hint should be visible
        let state = create_full_state();
        let text = render_to_string_with_width(&state, 80);

        // Should contain help hint
        assert_shows(&text, "? help");

        // Should still show all other components
        assert_shows(&text, "[iter 3/10]");
        assert_shows(&text, "[LIVE]");
    }

    #[test]
    fn header_at_65_chars_hides_help() {
        // At 65 chars, help hint should be hidden but everything else visible
        let state = create_full_state();
        let text = render_to_string_with_width(&state, 65);

        // Should NOT contain help hint
        assert_hides(&text, "? help");

        // Should still show core components
        assert_shows(&text, "[iter 3/10]");
        assert_shows(&text, "[LIVE]");
    }

    #[test]
    fn header_at_50_chars_compresses_mode() {
        // At 50 chars, mode should be compressed to icon only
        let state = create_full_state();
        let text = render_to_string_with_width(&state, 50);

        // Mode should be compressed: "[LIVE]" -> "▶"
        // Should have the icon but not "[LIVE]"
        assert_shows(&text, "▶");
        assert_hides(&text, "[LIVE]");

        // Time should be hidden at 50 chars
        assert_hides(&text, "04:32");

        // Iteration should always be visible
        assert_shows(&text, "[iter 3/10]");
    }

    #[test]
    fn header_at_40_chars_minimal() {
        // At 40 chars, only critical components should be visible
        let state = create_full_state();
        let text = render_to_string_with_width(&state, 40);

        // Iteration (priority 1) always visible
        assert_shows(&text, "[iter");

        // Mode icon (priority 2) always visible
        assert_shows(&text, "▶");

        // Idle should be hidden (priority 5)
        assert_hides(&text, "idle");
    }

    #[test]
    fn header_at_30_chars_extreme() {
        // At 30 chars (extreme narrow), show only absolute minimum
        let state = create_full_state();
        let text = render_to_string_with_width(&state, 30);

        // Should at least show iteration
        assert_shows(&text, "[iter");

        // Mode icon should be visible (critical)
        assert_shows(&text, "▶");
    }

    #[test]
    fn header_shows_branch_on_wide_terminal() {
        let mut state = create_full_state();
        state.set_current_branch(Some("feature/show-branch".to_string()));

        let text = render_to_string_with_width(&state, 80);
        assert_shows(&text, "git:feature");
        assert_shows(&text, "...");
    }

    #[test]
    fn header_hides_branch_on_compact_terminal() {
        let mut state = create_full_state();
        state.set_current_branch(Some("main".to_string()));

        let text = render_to_string_with_width(&state, 50);
        assert_hides(&text, "git:main");
    }

    // =========================================================================
    // TUI Iteration Pagination Tests (Task 05)
    // =========================================================================

    #[test]
    fn header_shows_iteration_position_from_tui_state() {
        // Given current_view = 2 (0-indexed, displays as 3) and total_iterations = 5
        let mut state = TuiState::new();
        // Create 5 iterations
        for _ in 0..5 {
            state.start_new_iteration();
        }
        state.current_view = 2; // Viewing iteration 3

        let text = render_to_string(&state);
        assert_shows(&text, "[iter 3/5]");
    }

    #[test]
    fn header_shows_single_iteration() {
        // Given 1 iteration
        let mut state = TuiState::new();
        state.start_new_iteration();

        let text = render_to_string(&state);
        assert_shows(&text, "[iter 1/1]");
    }

    #[test]
    fn header_shows_live_mode_when_following_latest() {
        // Given following_latest = true
        let mut state = TuiState::new();
        state.start_new_iteration();
        state.following_latest = true;

        let text = render_to_string(&state);
        assert_shows(&text, "[LIVE]");
    }

    #[test]
    fn header_shows_review_mode_when_not_following_latest() {
        // Given following_latest = false
        let mut state = TuiState::new();
        state.start_new_iteration();
        state.start_new_iteration();
        state.current_view = 0;
        state.following_latest = false;

        let text = render_to_string(&state);
        assert_shows(&text, "[REVIEW]");
    }

    #[test]
    fn header_preserves_hat_display_with_new_format() {
        // Given hat = "Builder" with emoji "🔨"
        let mut state = TuiState::new();
        state.start_new_iteration();
        state.pending_hat = Some((HatId::new("builder"), "🔨Builder".to_string()));

        let text = render_to_string(&state);
        assert_shows(&text, "Builder");
    }

    #[test]
    fn header_preserves_elapsed_time_with_new_format() {
        // Given 5 minutes elapsed for current iteration
        let mut state = TuiState::new();
        state.start_new_iteration();
        let event = Event::new("task.start", "");
        state.update(&event);
        if let Some(iteration) = state.iterations.get_mut(0) {
            iteration.elapsed = Some(Duration::from_mins(5));
        }

        let text = render_to_string(&state);
        assert_shows(&text, "05:00");
    }

    #[test]
    fn header_handles_empty_iterations_no_events() {
        // Given no iterations and no events yet (subprocess hasn't connected)
        let state = TuiState::new();

        let text = render_to_string(&state);
        // Before any events arrive, shows connecting state
        assert_shows(&text, "[connecting]");
    }

    #[test]
    fn header_handles_empty_iterations_with_events() {
        // Given no iterations but events have been processed (event bus mode)
        let mut state = TuiState::new();
        state.last_event = Some("task.start".to_string());

        let text = render_to_string(&state);
        // With events but no iteration buffers, falls back to iter counter
        assert_shows(&text, "[iter 1/0]");
    }

    #[test]
    fn header_shows_error_when_subprocess_died() {
        // Given subprocess died before sending events
        let mut state = TuiState::new();
        state.subprocess_error = Some("Subprocess exited before starting".to_string());

        let text = render_to_string(&state);
        assert_shows(&text, "[ERROR]");
    }

    #[test]
    fn header_shows_full_update_badge_on_wide_terminal() {
        let mut state = TuiState::new();
        state.start_new_iteration();
        state.update_status = UpdateStatus::Available {
            latest: "2.8.0".to_string(),
        };

        let text = render_to_string_with_width(&state, 80);
        assert_shows(&text, "[update 2.8.0]");
    }

    fn later_major(version: &str) -> crate::state::MajorRelease {
        crate::state::MajorRelease {
            version: version.to_string(),
            title: format!("Version {version}"),
            url: format!("https://example.test/releases/v{version}"),
        }
    }

    #[test]
    fn header_flags_a_later_major_as_breaking_not_as_an_update() {
        let mut state = TuiState::new();
        state.start_new_iteration();
        state.update_status = UpdateStatus::UpToDate;
        state.new_major = Some(later_major("3.0.0"));

        let wide = render_to_string_with_width(&state, 120);
        assert_shows(&wide, "[3.0.0 is out: breaking changes]");
        assert_hides(&wide, "[update");

        let medium = render_to_string_with_width(&state, 70);
        assert_shows(&medium, "[3.0.0: breaking]");
    }

    #[test]
    fn header_shows_an_update_beside_a_later_major_and_keeps_the_update_when_tight() {
        let mut state = TuiState::new();
        state.start_new_iteration();
        state.update_status = UpdateStatus::Available {
            latest: "2.12.1".to_string(),
        };
        state.new_major = Some(later_major("3.0.0"));

        let wide = render_to_string_with_width(&state, 140);
        assert_shows(&wide, "[update 2.12.1] [3.0.0 is out: breaking changes]");

        let narrow = render_to_string_with_width(&state, 50);
        assert!(
            narrow.contains('↑') && !narrow.contains("breaking"),
            "should keep the update when only one fits, got: {}",
            narrow
        );
    }

    #[test]
    fn header_compresses_update_badge_on_medium_terminal() {
        let mut state = TuiState::new();
        state.start_new_iteration();
        state.update_status = UpdateStatus::Available {
            latest: "2.8.0".to_string(),
        };

        let text = render_to_string_with_width(&state, 65);
        assert_shows(&text, "[↑ 2.8.0]");
        assert_hides(&text, "[update 2.8.0]");
    }

    #[test]
    fn header_shows_update_icon_on_narrow_terminal() {
        let mut state = TuiState::new();
        state.start_new_iteration();
        state.update_status = UpdateStatus::Available {
            latest: "2.8.0".to_string(),
        };

        let text = render_to_string_with_width(&state, 45);
        assert_shows(&text, "↑");
        assert_hides(&text, "2.8.0");
    }

    #[test]
    fn header_hides_update_badge_when_too_narrow() {
        let mut state = TuiState::new();
        state.start_new_iteration();
        state.update_status = UpdateStatus::Available {
            latest: "2.8.0".to_string(),
        };

        let text = render_to_string_with_width(&state, 18);
        assert!(
            !text.contains('↑') && !text.contains("update"),
            "should hide update indicator when terminal is too narrow, got: {}",
            text
        );
    }

    /// Regression: when the current iteration is finished (elapsed set) and
    /// pending_hat has been updated, the header should show the NEW pending hat,
    /// not the stale frozen hat from the completed iteration.
    ///
    /// Before the fix, the header always preferred the frozen iteration hat_display
    /// over pending_hat, so during the gap between iterations the stale hat was shown.
    #[test]
    fn header_prefers_pending_hat_when_iteration_finished() {
        let mut state = TuiState::new();

        // Iteration 1: hat was "Planner" — now finished
        state.start_new_iteration_with_metadata(
            Some("📋 Planner".to_string()),
            Some("claude".to_string()),
        );
        // Mark iteration as finished (elapsed is set)
        if let Some(iteration) = state.iterations.first_mut() {
            iteration.elapsed = Some(Duration::from_mins(1));
        }
        // current_view = 0 (still viewing the finished iteration, following latest)
        state.current_view = 0;
        state.following_latest = true;

        // pending_hat updated to the NEXT hat (Builder) — this happens between
        // iterations when the event loop selects the next hat
        state.pending_hat = Some((HatId::new("builder"), "🔨 Builder".to_string()));

        let text = render_to_string(&state);

        // Should show the NEW pending hat, not the old frozen one
        assert_shows(&text, "Builder");
        assert_hides(&text, "Planner");
    }

    #[test]
    fn task_start_preserves_current_branch() {
        let mut state = TuiState::new();
        state.set_current_branch(Some("main".to_string()));

        state.update(&Event::new("task.start", ""));

        assert_eq!(state.current_branch(), Some("main"));
    }
}
