//! Text-to-lines rendering for TUI display.
//!
//! This module provides functions to convert text (markdown/ANSI) into
//! styled ratatui `Line` objects. It handles both plain markdown and
//! text that already contains ANSI escape sequences.
//!
//! Both in-process handlers and subprocess RPC clients use this renderer.

use crate::tool_preview::format_tool_result;
use ratatui::style::{Color, Style};
use std::borrow::Cow;

use ansi_to_tui::IntoText;
use ratatui::text::{Line, Span};
use termimad::MadSkin;

/// Converts text to styled ratatui Lines, handling both ANSI and markdown.
///
/// When text contains ANSI escape sequences (e.g., from CLI tools like Kiro),
/// uses `ansi_to_tui` to preserve colors and formatting. Otherwise, uses
/// `termimad` to parse markdown (matching non-TUI mode behavior), then
/// converts the ANSI output via `ansi_to_tui`.
///
/// Using `termimad` ensures parity between TUI and non-TUI modes, as both
/// use the same markdown processing engine with the same line-breaking rules.
pub fn text_to_lines(text: &str) -> Vec<Line<'static>> {
    if text.is_empty() {
        return Vec::new();
    }

    // Ratatui content must not contain control characters like carriage returns.
    let text = sanitize_tui_block_text(text);
    let text = text.as_ref();
    if text.is_empty() {
        return Vec::new();
    }

    // Convert text to ANSI-styled string
    // - If already contains ANSI: use as-is
    // - If plain/markdown: process through termimad (matches non-TUI behavior)
    let ansi_text = if contains_ansi(text) {
        text.to_string()
    } else {
        // Use termimad to process markdown
        let skin = MadSkin::default();
        skin.term_text(text).to_string()
    };

    // Parse ANSI codes to ratatui Text
    match ansi_text.as_str().into_text() {
        Ok(parsed_text) => {
            // Convert Text to owned Lines
            parsed_text
                .lines
                .into_iter()
                .map(|line| {
                    let owned_spans: Vec<Span<'static>> = line
                        .spans
                        .into_iter()
                        .map(|span| Span::styled(span.content.into_owned(), span.style))
                        .collect();
                    Line::from(owned_spans)
                })
                .collect()
        }
        Err(_) => {
            // Fallback: split on newlines and treat as plain text
            text.split('\n')
                .map(|line| Line::from(line.to_string()))
                .collect()
        }
    }
}

/// Detects if text contains ANSI escape sequences.
///
/// Checks for the common ANSI escape sequence prefix `\x1b[` (ESC + `[`)
/// which is used for colors, formatting, and cursor control.
#[inline]
pub fn contains_ansi(text: &str) -> bool {
    text.contains("\x1b[")
}

/// Normalizes terminal control characters that commonly break ratatui rendering.
///
/// In particular:
/// - `\r` (carriage return) is used by many CLIs (git, cargo, etc.) to render
///   progress updates on a single line. When embedded in ratatui content it can
///   move the cursor and corrupt layout.
/// - Some other C0 controls (bell, backspace, vertical tab, form feed) can also
///   cause display corruption or odd glyphs.
///
/// We keep `\n` and `\t` intact.
pub fn sanitize_tui_block_text(text: &str) -> Cow<'_, str> {
    let has_cr = text.contains('\r');
    let has_other_ctrl = text
        .chars()
        .any(|c| matches!(c, '\u{0007}' | '\u{0008}' | '\u{000b}' | '\u{000c}'));

    if !has_cr && !has_other_ctrl {
        return Cow::Borrowed(text);
    }

    let mut s = if has_cr {
        // Normalize CRLF and bare CR to LF.
        text.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        text.to_string()
    };

    if has_other_ctrl {
        s.retain(|c| !matches!(c, '\u{0007}' | '\u{0008}' | '\u{000b}' | '\u{000c}'));
    }

    Cow::Owned(s)
}

/// Truncates a string to approximately `max_len` characters, appending `"..."`.
///
/// Works on Unicode code-point boundaries, not bytes, so multi-byte characters
/// are counted correctly.
pub fn truncate(s: &str, max_len: usize) -> String {
    crate::tool_preview::truncate_preview(s, max_len)
}

/// Sanitizes text that must stay on a *single* TUI line (tool summaries, errors).
/// Removes embedded newlines and carriage returns entirely.
pub fn sanitize_tui_inline_text(text: &str) -> String {
    let mut s = text.replace("\r\n", " ").replace(['\r', '\n'], " ");

    // Drop other control characters that can corrupt the terminal.
    s.retain(|c| !matches!(c, '\u{0007}' | '\u{0008}' | '\u{000b}' | '\u{000c}'));

    s
}

/// Keeps streaming markdown together until a tool or diagnostic interrupts it.
/// Rendering against the current terminal width also reflows earlier blocks.
#[derive(Default)]
pub struct TextAccumulator {
    blocks: Vec<ContentBlock>,
    current: String,
}

enum ContentBlock {
    Text(String),
    Line(Line<'static>),
}

impl TextAccumulator {
    pub fn push_text(&mut self, delta: &str) -> Vec<Line<'static>> {
        self.current.push_str(delta);
        self.render()
    }

    pub fn push_line(&mut self, line: Line<'static>) -> Vec<Line<'static>> {
        if !self.current.is_empty() {
            self.blocks
                .push(ContentBlock::Text(std::mem::take(&mut self.current)));
        }
        self.blocks.push(ContentBlock::Line(line));
        self.render()
    }

    pub fn render(&self) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        for block in &self.blocks {
            match block {
                ContentBlock::Text(text) => lines.extend(text_to_lines(text)),
                ContentBlock::Line(line) => lines.push(line.clone()),
            }
        }
        lines.extend(text_to_lines(&self.current));
        lines
    }
}

pub fn tool_call_line(name: &str, summary: Option<String>) -> Line<'static> {
    let mut spans = vec![Span::styled(
        format!("\u{2699} [{name}]"),
        Style::default().fg(Color::Blue),
    )];
    if let Some(summary) = summary {
        spans.push(Span::styled(
            format!(" {}", sanitize_tui_inline_text(&summary)),
            Style::default().fg(Color::DarkGray),
        ));
    }
    Line::from(spans)
}

pub fn tool_result_line(output: &str, is_error: bool) -> Option<Line<'static>> {
    let display = format_tool_result(output);
    if display.is_empty() {
        return None;
    }
    let text = truncate(&sanitize_tui_inline_text(&display), 200);
    let (mark, mark_color, text_color) = if is_error {
        ("✗ ", Color::Red, Color::Red)
    } else {
        ("✓ ", Color::Green, Color::DarkGray)
    };
    Some(Line::from(vec![
        Span::styled("  ↳ ", Style::default().fg(Color::DarkGray)),
        Span::styled(mark, Style::default().fg(mark_color)),
        Span::styled(text, Style::default().fg(text_color)),
    ]))
}

pub fn format_error_line(code: &str, message: &str) -> Line<'static> {
    let clean = sanitize_tui_inline_text(message);
    if code == "EXECUTION_ERROR" {
        Line::from(vec![
            Span::styled("  ↳ ", Style::default().fg(Color::DarkGray)),
            Span::styled(
                format!("\u{2717} Error: {}", clean),
                Style::default().fg(Color::Red),
            ),
        ])
    } else {
        Line::from(vec![
            Span::styled(
                format!("\u{26A0} [{code}] "),
                Style::default().fg(Color::Yellow),
            ),
            Span::raw(clean),
        ])
    }
}
