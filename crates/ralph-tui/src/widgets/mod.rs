pub mod content;
pub mod footer;
pub mod header;
pub mod help;

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend, widgets::Widget};

    // Both bars occupy one content row and one border row.
    pub(super) fn render_bar(widget: impl Widget, width: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, 2)).unwrap();
        terminal
            .draw(|frame| frame.render_widget(widget, frame.area()))
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    #[track_caller]
    pub(super) fn assert_shows(bar: &str, expected: &str) {
        assert!(bar.contains(expected), "missing {expected:?} in {bar:?}");
    }

    #[track_caller]
    pub(super) fn assert_hides(bar: &str, unexpected: &str) {
        assert!(
            !bar.contains(unexpected),
            "unexpected {unexpected:?} in {bar:?}"
        );
    }
}
