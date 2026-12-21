use crate::state::{ExportOutcome, GuidanceMode, GuidanceResult, TuiState};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::Color,
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph, Widget},
};

/// Footer widget that adapts to terminal width.
pub struct Footer<'a> {
    state: &'a TuiState,
}

impl<'a> Footer<'a> {
    pub fn new(state: &'a TuiState) -> Self {
        Self { state }
    }

    /// Guidance takes priority over export feedback, then search and the default status.
    fn overlay(&self) -> Option<Line<'_>> {
        fn message<'a>(text: impl Into<std::borrow::Cow<'a, str>>, color: Color) -> Line<'a> {
            Line::from(vec![Span::raw(" "), Span::styled(text, color)])
        }

        // Guidance input mode takes priority
        if let Some(mode) = self.state.guidance_mode {
            let label = match mode {
                GuidanceMode::Next => "guidance (next)",
                GuidanceMode::Now => "guidance (now!)",
            };
            let line = Line::from(vec![
                Span::raw(" "),
                Span::styled(format!("{}: ", label), Color::Yellow),
                Span::raw(&self.state.guidance_input),
                Span::styled("\u{2588}", Color::Yellow), // block cursor
            ]);
            return Some(line);
        }

        // Guidance flash (brief after attempting send)
        if let Some((mode, result)) = self.state.active_guidance_flash() {
            let (msg, color) = match (mode, result) {
                (GuidanceMode::Next, GuidanceResult::Queued) => {
                    ("\u{2713} guidance queued (next)", Color::Green)
                }
                (GuidanceMode::Now, GuidanceResult::Sent) => {
                    ("\u{2713} guidance sent (now!)", Color::Green)
                }
                // A failed send or unexpected mode/result combination.
                _ => ("\u{2717} failed to send guidance", Color::Red),
            };

            return Some(message(msg, color));
        }

        // Export flash (brief after writing iteration buffers)
        if let Some(flash) = self.state.active_export_flash() {
            let (msg, color) = match &flash.outcome {
                ExportOutcome::Success { path } => (
                    format!(
                        "\u{2713} exported {}: {}",
                        flash.scope.label(),
                        self.state.display_export_path(path)
                    ),
                    Color::Green,
                ),
                ExportOutcome::Failed { message } => (
                    format!("\u{2717} export {} failed: {message}", flash.scope.label()),
                    Color::Red,
                ),
            };

            return Some(message(msg, color));
        }

        // If search state has an active query, render search display
        if let Some(query) = &self.state.search_state.query {
            let matches = self.state.search_state.matches.len();
            let match_info = if query.is_empty() {
                // Still typing the query; no count to show yet.
                String::new()
            } else if matches == 0 {
                "no matches".to_string()
            } else {
                format!("{}/{}", self.state.search_state.current_match + 1, matches)
            };

            let line = Line::from(vec![
                Span::raw(" "),
                Span::styled(format!("Search: {} ", query), Color::Yellow),
                Span::styled(match_info, Color::Cyan),
            ]);

            return Some(line);
        }

        if !self.state.search_query.is_empty() {
            let prompt = if self.state.search_forward { "/" } else { "?" };
            let line = message(
                format!("{prompt}{}", self.state.search_query),
                Color::Yellow,
            );
            return Some(line);
        }
        None
    }
}

impl Widget for Footer<'_> {
    fn render(self, area: Rect, buf: &mut ratatui::buffer::Buffer) {
        // Render block with top border as separator
        let block = Block::default().borders(Borders::TOP);
        let inner_area = block.inner(area);
        block.render(area, buf);

        if let Some(line) = self.overlay() {
            Paragraph::new(line).render(inner_area, buf);
            return;
        }

        // Default footer with flexible layout
        // Build left content: optional alert + elapsed time
        let mut left_spans = vec![Span::raw(" ")];

        // Show new iteration alert when viewing history and a new iteration arrived
        if let Some(iter_num) = self.state.new_iteration_alert
            && !self.state.following_latest
        {
            left_spans.push(Span::styled(
                format!("▶ New: iter {} ", iter_num),
                Color::Green,
            ));
            left_spans.push(Span::raw("│ "));
        }

        let seconds = self.state.get_loop_elapsed().unwrap_or_default().as_secs();
        left_spans.push(Span::raw(format!(
            "Total Time Elapsed: {:02}:{:02}",
            seconds / 60,
            seconds % 60
        )));
        for (visible, text) in [
            (inner_area.width >= 58, "e export E all"),
            (self.state.mouse_capture_enabled, "Mouse: scroll (m)"),
        ] {
            if visible {
                left_spans.push(Span::raw(" │ "));
                left_spans.push(Span::styled(text, Color::DarkGray));
            }
        }
        let (indicator_text, indicator_style) = if self.state.loop_completed {
            ("■ DONE", Color::Blue)
        } else {
            ("◉ ACTIVE", Color::Green)
        };

        // Calculate left content width for layout
        let left_content_width: usize = left_spans.iter().map(|s| s.width()).sum();

        // Use horizontal layout: left content | flexible spacer | right indicator
        let chunks = Layout::horizontal([
            Constraint::Length(left_content_width as u16), // Alert, time and shortcuts
            Constraint::Fill(1),                           // Flexible spacer
            Constraint::Length((indicator_text.len() + 2) as u16), // "indicator "
        ])
        .split(inner_area);

        // Render the status and right-aligned indicator.
        let left = Line::from(left_spans);
        Paragraph::new(left).render(chunks[0], buf);

        // Render right side (indicator)
        let right = Line::from(vec![
            Span::styled(indicator_text, indicator_style),
            Span::raw(" "),
        ]);
        Paragraph::new(right).render(chunks[2], buf);
    }
}

/// Convenience function for rendering the footer.
pub fn render(state: &TuiState) -> Footer<'_> {
    Footer::new(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::tests::{assert_hides, assert_shows, render_bar};

    fn render_to_string(state: &TuiState) -> String {
        render_to_string_with_width(state, 80)
    }

    fn render_to_string_with_width(state: &TuiState, width: u16) -> String {
        render_bar(render(state), width)
    }

    // =========================================================================
    // Acceptance Criteria Tests (Task 06)
    // =========================================================================

    #[test]
    fn footer_shows_new_iteration_alert() {
        // Given new_iteration_alert = Some(5) and following_latest = false
        let mut state = TuiState::new();
        state.new_iteration_alert = Some(5);
        state.following_latest = false;

        // When footer renders
        let text = render_to_string(&state);

        // Then output contains "▶ New: iter 5"
        assert_shows(&text, "▶ New: iter 5");
    }

    #[test]
    fn footer_no_alert_when_following() {
        // Given following_latest = true (even if new_iteration_alert has a value)
        let mut state = TuiState::new();
        state.new_iteration_alert = Some(5);
        state.following_latest = true;

        // When footer renders
        let text = render_to_string(&state);

        // Then no alert is shown
        assert_hides(&text, "▶ New:");
    }

    #[test]
    fn footer_shows_elapsed_time() {
        // Given loop_started is set (simulating 2 minutes 30 seconds elapsed)
        let mut state = TuiState::new();
        state.loop_started = Some(
            std::time::Instant::now()
                .checked_sub(std::time::Duration::from_secs(150))
                .unwrap(),
        );

        // When footer renders
        let text = render_to_string(&state);

        // Then output contains "Total Time Elapsed: MM:SS" format
        assert_shows(&text, "Total Time Elapsed: 02:30");
    }

    #[test]
    fn footer_shows_active_indicator() {
        // Given pending_hat is set (task in progress)
        let mut state = TuiState::new();
        state.pending_hat = Some((ralph_proto::HatId::new("builder"), "🔨Builder".to_string()));

        // When footer renders
        let text = render_to_string(&state);

        // Then output contains ◉ ACTIVE
        assert!(
            text.contains('◉') && text.contains("ACTIVE"),
            "should show ACTIVE indicator, got: {}",
            text
        );
    }

    #[test]
    fn guidance_temporarily_replaces_search_and_reports_delivery() {
        use crate::{dispatch_action, input::Action};
        let mut state = TuiState::new();
        state.search_query = "needle".into();
        state.search_forward = false;
        for (action, label, success, message) in [
            (Action::GuidanceNext, "next", true, "guidance queued (next)"),
            (
                Action::GuidanceNow,
                "now!",
                false,
                "failed to send guidance",
            ),
        ] {
            dispatch_action(action, &mut state, 10);
            state.guidance_input = "verify".into();
            let input = render_to_string(&state);
            assert!(input.contains(&format!("guidance ({label}): verify")));
            assert!(!input.contains("needle"));
            assert_eq!(state.send_guidance(), success);
            assert!(render_to_string(&state).contains(message));
            state.guidance_flash = None;
            assert!(render_to_string(&state).contains("?needle"));
        }
    }

    #[test]
    fn footer_shows_search_query() {
        // Given search_state has an active query
        let mut state = TuiState::new();
        state.search_state.query = Some("test".to_string());
        state.search_state.matches = vec![(0, 0), (1, 0)]; // 2 matches

        // When footer renders
        let text = render_to_string(&state);

        // Then output contains "Search: test 1/2"
        assert_shows(&text, "Search: test");
        assert_shows(&text, "1/2");
    }

    #[test]
    fn footer_shows_no_matches_when_empty() {
        // Given search with no matches
        let mut state = TuiState::new();
        state.search_state.query = Some("notfound".to_string());
        state.search_state.matches = vec![];

        // When footer renders
        let text = render_to_string(&state);

        // Then output contains "no matches"
        assert_shows(&text, "no matches");
    }

    #[test]
    fn footer_shows_done_indicator_when_complete() {
        // Given loop_completed = true (task complete after loop.terminate)
        let mut state = TuiState::new();
        state.loop_completed = true;

        // When footer renders
        let text = render_to_string(&state);

        // Then output contains ■ DONE
        assert!(
            text.contains('■') && text.contains("DONE"),
            "should show DONE indicator, got: {}",
            text
        );
    }

    #[test]
    fn footer_shows_active_at_startup() {
        // Given fresh state (loop not yet completed)
        let state = TuiState::new();

        // When footer renders
        let text = render_to_string(&state);

        // Then output contains ◉ ACTIVE (not DONE)
        assert!(
            text.contains('◉') && text.contains("ACTIVE"),
            "should show ACTIVE indicator at startup, got: {}",
            text
        );
    }

    #[test]
    fn footer_shows_mouse_mode() {
        let mut state = TuiState::new();
        let select_text = render_to_string(&state);
        assert_hides(&select_text, "Mouse:");

        state.mouse_capture_enabled = true;
        let scroll_text = render_to_string(&state);
        assert_shows(&scroll_text, "Mouse: scroll (m)");
    }

    #[test]
    fn footer_shows_export_key_hint() {
        let state = TuiState::new();
        let text = render_to_string(&state);

        assert_shows(&text, "e export E all");
    }

    #[test]
    fn footer_shows_export_success_flash() {
        let mut state = TuiState::new();
        state.set_export_workspace_root("/tmp/workspace");
        state.export_flash = Some(crate::state::ExportFlash {
            scope: crate::export::ExportScope::Current,
            outcome: ExportOutcome::Success {
                path: "/tmp/workspace/.ralph/tui-exports/ralph-tui-current.txt".into(),
            },
            when: std::time::Instant::now(),
        });

        let text = render_to_string(&state);

        assert_shows(&text, "exported current iteration");
        assert_shows(&text, ".ralph/tui-exports/ralph-tui-current.txt");
    }

    #[test]
    fn footer_shows_export_failure_flash() {
        let mut state = TuiState::new();
        state.export_flash = Some(crate::state::ExportFlash {
            scope: crate::export::ExportScope::All,
            outcome: ExportOutcome::Failed {
                message: "permission denied".to_string(),
            },
            when: std::time::Instant::now(),
        });

        let text = render_to_string(&state);

        assert_shows(&text, "export all iterations failed: permission denied");
    }
}
