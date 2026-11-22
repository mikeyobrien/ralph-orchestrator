//! Backend detection and authentication checking.
//!
//! This module provides functionality to detect which AI backends are available
//! and whether they are properly authenticated.

use std::fmt;
use std::time::Duration;

/// Supported AI backends for E2E testing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Backend {
    /// Claude CLI backend
    Claude,
    /// Kiro CLI backend
    Kiro,
    /// Antigravity (agy) CLI backend
    Agy,
    /// OpenCode CLI backend
    OpenCode,
}

impl Backend {
    /// Returns the CLI command name for this backend.
    pub fn command(&self) -> &'static str {
        match self {
            Backend::Claude => "claude",
            Backend::Kiro => "kiro-cli",
            Backend::Agy => "agy",
            Backend::OpenCode => "opencode",
        }
    }

    /// Returns all available backends.
    pub fn all() -> &'static [Backend] {
        &[
            Backend::Claude,
            Backend::Kiro,
            Backend::Agy,
            Backend::OpenCode,
        ]
    }

    /// Returns the default timeout for this backend.
    pub fn default_timeout(&self) -> Duration {
        match self {
            Backend::Claude => Duration::from_mins(10), // 10 minutes - Claude iterations can take 60-120s each
            Backend::Kiro | Backend::Agy | Backend::OpenCode => Duration::from_mins(5), // 5 minutes
        }
    }

    /// Returns the default max iterations for this backend.
    pub fn default_max_iterations(&self) -> u32 {
        match self {
            Backend::Claude => 5, // Extra buffer for LLM non-determinism
            Backend::Kiro | Backend::Agy | Backend::OpenCode => 3,
        }
    }

    /// Returns the backend name in lowercase (for config files).
    pub fn as_config_str(&self) -> &'static str {
        match self {
            Backend::Claude => "claude",
            Backend::Kiro => "kiro",
            Backend::Agy => "agy",
            Backend::OpenCode => "opencode",
        }
    }
}

impl fmt::Display for Backend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Backend::Claude => write!(f, "Claude"),
            Backend::Kiro => write!(f, "Kiro"),
            Backend::Agy => write!(f, "Agy"),
            Backend::OpenCode => write!(f, "OpenCode"),
        }
    }
}
