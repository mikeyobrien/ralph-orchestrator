//! Help overlay widget.

use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Color, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
};

/// Renders help overlay centered on screen.
pub fn render(f: &mut Frame, area: Rect) {
    let block = Block::default()
        .title(" Help ")
        .borders(Borders::ALL)
        .style(Style::default().bg(Color::Black).fg(Color::White));

    let heading =
        |title: &'static str| Line::from(Span::styled(title, Style::default().fg(Color::Yellow)));
    let shortcut = |key: &'static str, label: &'static str| {
        Line::from(vec![
            Span::styled(key, Style::default().fg(Color::Cyan)),
            Span::raw(label),
        ])
    };
    let help_text = vec![
        heading("Navigation:"),
        shortcut("  h/←", "    Previous iteration"),
        shortcut("  l/→", "    Next iteration"),
        Line::from(""),
        heading("Scrolling:"),
        shortcut("  j/↓", "    Scroll down"),
        shortcut("  k/↑", "    Scroll up"),
        shortcut("  g", "      Scroll to top"),
        shortcut("  G", "      Scroll to bottom"),
        shortcut("  m", "      Toggle mouse mode (select/scroll)"),
        Line::from(""),
        heading("Search:"),
        shortcut("  /", "      Start search"),
        shortcut("  n/N", "    Next/prev match"),
        Line::from(""),
        heading("Export:"),
        shortcut("  e", "      Export current iteration"),
        shortcut("  E", "      Export all iterations"),
        Line::from(""),
        heading("Guidance:"),
        shortcut("  :", "      Send guidance (next prompt)"),
        shortcut("  !", "      Urgent steer (blocks handoff until seen)"),
        Line::from(""),
        heading("Wave Workers:"),
        shortcut("  w", "      Enter wave worker view"),
        shortcut("  h/l", "    Cycle through workers"),
        shortcut("  Esc", "    Exit wave view"),
        Line::from(""),
        heading("Other:"),
        shortcut("  q", "      Quit"),
        shortcut("  ?", "      Show this help"),
        shortcut("  Esc", "    Dismiss/cancel"),
        Line::from(""),
        Line::from(Span::styled(
            "Press Esc to dismiss",
            Style::default().fg(Color::DarkGray),
        )),
    ];

    let paragraph = Paragraph::new(help_text)
        .block(block)
        .alignment(Alignment::Left);

    let popup_area = centered_rect(50, 75, area);
    f.render_widget(Clear, popup_area);
    f.render_widget(paragraph, popup_area);
}

fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let popup_layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(r);

    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(popup_layout[1])[1]
}
