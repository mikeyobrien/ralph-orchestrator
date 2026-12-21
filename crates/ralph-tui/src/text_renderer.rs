//! Shared rendering for the in-process and RPC terminal interfaces.
pub use ralph_adapters::text_renderer::{
    contains_ansi, sanitize_tui_block_text, sanitize_tui_inline_text, text_to_lines, truncate,
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::borrow::Cow;

    #[test]
    fn test_text_to_lines_empty() {
        assert_eq!(text_to_lines(""), [] as [ratatui::prelude::Line<'_>; 0]);
    }

    #[test]
    fn test_text_to_lines_plain() {
        let lines = text_to_lines("hello world");
        assert_ne!(lines, [] as [ratatui::prelude::Line<'_>; 0]);
    }

    #[test]
    fn test_text_to_lines_multiline() {
        let lines = text_to_lines("line1\nline2\nline3");
        assert!(lines.len() >= 3);
    }

    #[test]
    fn test_text_to_lines_ansi() {
        // ANSI red text
        let ansi_text = "\x1b[31mred text\x1b[0m";
        let lines = text_to_lines(ansi_text);
        assert_ne!(lines, [] as [ratatui::prelude::Line<'_>; 0]);
    }

    #[test]
    fn test_contains_ansi() {
        assert!(!contains_ansi("plain text"));
        assert!(contains_ansi("\x1b[31mred\x1b[0m"));
    }

    #[test]
    fn test_sanitize_block_text_no_changes() {
        let text = "normal text\nwith newlines";
        let result = sanitize_tui_block_text(text);
        assert_eq!(result, text);
        assert!(matches!(result, Cow::Borrowed(_)));
    }

    #[test]
    fn test_sanitize_block_text_cr() {
        let text = "line1\r\nline2\rline3";
        let result = sanitize_tui_block_text(text);
        assert_eq!(result, "line1\nline2\nline3");
    }

    #[test]
    fn test_sanitize_block_text_bell() {
        let text = "text\u{0007}with bell";
        let result = sanitize_tui_block_text(text);
        assert_eq!(result, "textwith bell");
    }

    #[test]
    fn test_sanitize_inline_text() {
        let text = "line1\nline2\rline3";
        let result = sanitize_tui_inline_text(text);
        assert_eq!(result, "line1 line2 line3");
    }
}
