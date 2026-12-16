//! CLI backend definitions for different AI tools.

use ralph_core::{CliConfig, HatBackend};
use std::fmt;
use std::io::Write;
use tempfile::NamedTempFile;

/// Output format supported by a CLI backend.
///
/// This allows adapters to declare whether they emit structured JSON
/// for real-time streaming or plain text output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputFormat {
    /// Plain text output (default for most adapters)
    #[default]
    Text,
    /// Newline-delimited JSON stream (Claude with --output-format stream-json)
    StreamJson,
    /// JSONL stream from Copilot prompt mode (`--output-format json`)
    CopilotStreamJson,
    /// Newline-delimited JSON stream (Pi with --mode json)
    PiStreamJson,
    /// Newline-delimited JSON stream (OMP with --mode json). Shares the Pi-family
    /// stream processor; kept distinct from `PiStreamJson` so OMP keeps its own
    /// output identity (no Pi alias).
    OmpStreamJson,
    /// Newline-delimited JSON stream (Antigravity agy with --output-format stream-json)
    AgyStreamJson,
    /// Agent Client Protocol over stdio (Kiro v2)
    Acp,
}

/// Error constructing a [`CliBackend`] from configuration or a named selector.
///
/// Construction is fail-closed: an unrecognized backend name never silently
/// resolves to another backend (historically it fell open to Claude). The
/// actionable variant carries the valid selectable names so callers can render
/// a helpful message.
#[derive(Debug, Clone)]
pub enum BackendConstructError {
    /// The configured or selected backend name is not a known named backend.
    UnknownBackend {
        /// The unrecognized name.
        name: String,
        /// Valid selectable backend identifiers (catalogued names plus `custom`).
        valid_names: Vec<&'static str>,
    },
    /// A `custom` backend was requested without specifying a command.
    CustomBackendRequiresCommand,
}

impl fmt::Display for BackendConstructError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownBackend { name, valid_names } => write!(
                f,
                "Unknown backend: {}\n\nValid backends: {}",
                name,
                valid_names.join(", ")
            ),
            Self::CustomBackendRequiresCommand => {
                write!(f, "custom backend requires a command to be specified")
            }
        }
    }
}

impl std::error::Error for BackendConstructError {}

/// Builds an [`BackendConstructError::UnknownBackend`] with the current
/// selectable name set.
///
/// Selectable names are the catalogued backends plus the `custom` escape hatch.
/// `auto` is a detection selector, not a constructable backend, so it is absent.
fn unknown_backend(name: &str) -> BackendConstructError {
    let mut names = ralph_core::backend::valid_names();
    names.push("custom");
    BackendConstructError::UnknownBackend {
        name: name.to_string(),
        valid_names: names,
    }
}

/// How to pass prompts to the CLI tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptMode {
    /// Pass prompt as a command-line argument.
    Arg,
    /// Write prompt to stdin.
    Stdin,
    /// Do not pass a prompt to the command.
    NoPrompt,
}

/// A CLI backend configuration for executing prompts.
#[derive(Debug, Clone)]
pub struct CliBackend {
    /// The command to execute.
    pub command: String,
    /// Additional arguments before the prompt.
    pub args: Vec<String>,
    /// How to pass the prompt.
    pub prompt_mode: PromptMode,
    /// Argument flag for prompt (if prompt_mode is Arg).
    pub prompt_flag: Option<String>,
    /// Output format emitted by this backend.
    pub output_format: OutputFormat,
    /// Environment variables to set when spawning the process.
    pub env_vars: Vec<(String, String)>,
}

impl CliBackend {
    /// Creates a backend from configuration.
    ///
    /// # Errors
    /// Returns [`BackendConstructError::UnknownBackend`] for an unrecognized
    /// backend name, or [`BackendConstructError::CustomBackendRequiresCommand`]
    /// when `custom` is selected without a command. An unknown name never falls
    /// back to another backend.
    pub fn from_config(config: &CliConfig) -> Result<Self, BackendConstructError> {
        let mut backend = match config.backend.as_str() {
            "claude" => Self::claude(),
            "kiro" => Self::kiro(),
            "kiro-acp" => Self::kiro_acp(),
            "gemini" => Self::gemini(),
            "agy" | "antigravity" => Self::agy(),
            "codex" => Self::codex(),
            "forge" => Self::forge(),
            "amp" => Self::amp(),
            "copilot" => Self::copilot(),
            "opencode" => Self::opencode(),
            "pi" => Self::pi(),
            "roo" => Self::roo(),
            "omp" => Self::omp(),
            "custom" => return Self::custom(config),
            _ => return Err(unknown_backend(&config.backend)),
        };

        // Apply configured extra args for named backends too.
        // This keeps ralph.yml `cli.args` consistent with CLI `-- ...` extra args behavior.
        backend.args.extend(config.args.iter().cloned());
        if backend.command == "codex" {
            Self::reconcile_codex_args(&mut backend.args);
        }

        // Honor command override for named backends (e.g., custom binary path)
        if let Some(ref cmd) = config.command {
            backend.command = cmd.clone();
        }

        Ok(backend)
    }

    /// Creates the Claude backend.
    ///
    /// Uses `--print` for headless execution and sends the prompt over stdin.
    /// This avoids Claude's large-prompt `-p` behavior, which can stall before
    /// emitting any stream output when asked to read the real prompt from an
    /// intermediate temp-file instruction.
    ///
    /// Emits `--output-format stream-json` for NDJSON streaming output.
    /// Note: `--verbose` is required when using `--output-format stream-json`.
    pub fn claude() -> Self {
        Self {
            command: "claude".to_string(),
            args: vec![
                "--dangerously-skip-permissions".to_string(),
                "--verbose".to_string(),
                "--output-format".to_string(),
                "stream-json".to_string(),
                "--setting-sources".to_string(),
                "user,project,local".to_string(),
                "--print".to_string(),
                "--disallowedTools=TodoWrite,TaskCreate,TaskUpdate,TaskList,TaskGet".to_string(),
            ],
            prompt_mode: PromptMode::Stdin,
            prompt_flag: None,
            output_format: OutputFormat::StreamJson,
            env_vars: vec![],
        }
    }

    /// Creates the Claude backend for interactive prompt injection.
    ///
    /// Runs Claude without `-p` flag, passing prompt as a positional argument.
    /// Used by SOP runner for interactive command injection.
    ///
    /// Note: This is NOT for TUI mode - Ralph's TUI uses the standard `claude()`
    /// backend. This is for cases where Claude's interactive mode is needed.
    /// Uses `=` syntax for `--disallowedTools` to prevent variadic consumption
    /// of the positional prompt argument.
    pub fn claude_interactive() -> Self {
        Self {
            command: "claude".to_string(),
            args: vec![
                "--dangerously-skip-permissions".to_string(),
                "--setting-sources".to_string(),
                "user,project,local".to_string(),
                "--disallowedTools=TodoWrite,TaskCreate,TaskUpdate,TaskList,TaskGet".to_string(),
            ],
            prompt_mode: PromptMode::Arg,
            prompt_flag: None,
            output_format: OutputFormat::Text,
            env_vars: vec![],
        }
    }

    /// Creates the Kiro backend.
    ///
    /// Uses kiro-cli in headless mode with all tools trusted.
    pub fn kiro() -> Self {
        Self {
            command: "kiro-cli".to_string(),
            args: vec![
                "chat".to_string(),
                "--no-interactive".to_string(),
                "--trust-all-tools".to_string(),
            ],
            prompt_mode: PromptMode::Arg,
            prompt_flag: None,
            output_format: OutputFormat::Text,
            env_vars: vec![],
        }
    }

    /// Creates the Kiro backend with a specific agent and optional extra args.
    ///
    /// Uses kiro-cli with --agent flag to select a specific agent.
    pub fn kiro_with_agent(agent: String, extra_args: &[String]) -> Self {
        let mut backend = Self {
            command: "kiro-cli".to_string(),
            args: vec![
                "chat".to_string(),
                "--no-interactive".to_string(),
                "--trust-all-tools".to_string(),
                "--agent".to_string(),
                agent,
            ],
            prompt_mode: PromptMode::Arg,
            prompt_flag: None,
            output_format: OutputFormat::Text,
            env_vars: vec![],
        };
        backend.args.extend(extra_args.iter().cloned());
        backend
    }

    /// Creates the Kiro ACP backend.
    ///
    /// Uses kiro-cli with the ACP subcommand for structured JSON-RPC
    /// communication over stdio instead of PTY text scraping.
    pub fn kiro_acp() -> Self {
        Self::kiro_acp_with_options(None, None)
    }

    /// Creates the Kiro ACP backend with an optional agent and/or model.
    pub fn kiro_acp_with_options(agent: Option<&str>, model: Option<&str>) -> Self {
        let mut args = vec!["acp".to_string()];
        if let Some(name) = agent {
            args.push("--agent".to_string());
            args.push(name.to_string());
        }
        if let Some(m) = model {
            args.push("--model".to_string());
            args.push(m.to_string());
        }
        Self {
            command: "kiro-cli".to_string(),
            args,
            prompt_mode: PromptMode::Stdin,
            prompt_flag: None,
            output_format: OutputFormat::Acp,
            env_vars: vec![],
        }
    }

    /// Creates a backend from a named backend with additional args.
    ///
    /// # Errors
    /// Returns error if the backend name is invalid.
    pub fn from_name_with_args(
        name: &str,
        extra_args: &[String],
    ) -> Result<Self, BackendConstructError> {
        let mut backend = Self::from_name(name)?;
        backend.args.extend(extra_args.iter().cloned());
        if backend.command == "codex" {
            Self::reconcile_codex_args(&mut backend.args);
        }
        Ok(backend)
    }

    /// Creates a backend from a named backend string.
    ///
    /// # Errors
    /// Returns error if the backend name is invalid.
    pub fn from_name(name: &str) -> Result<Self, BackendConstructError> {
        match name {
            "claude" => Ok(Self::claude()),
            "kiro" => Ok(Self::kiro()),
            "kiro-acp" => Ok(Self::kiro_acp()),
            "gemini" => Ok(Self::gemini()),
            "agy" | "antigravity" => Ok(Self::agy()),
            "codex" => Ok(Self::codex()),
            "forge" => Ok(Self::forge()),
            "amp" => Ok(Self::amp()),
            "copilot" => Ok(Self::copilot()),
            "opencode" => Ok(Self::opencode()),
            "pi" => Ok(Self::pi()),
            "roo" => Ok(Self::roo()),
            "omp" => Ok(Self::omp()),
            _ => Err(unknown_backend(name)),
        }
    }

    /// Creates a backend from a HatBackend configuration.
    ///
    /// # Errors
    /// Returns error if the backend configuration is invalid.
    pub fn from_hat_backend(hat_backend: &HatBackend) -> Result<Self, BackendConstructError> {
        match hat_backend {
            HatBackend::Named(name) => Self::from_name(name),
            HatBackend::NamedWithArgs { backend_type, args } => {
                Self::from_name_with_args(backend_type, args)
            }
            HatBackend::KiroAgent {
                backend_type,
                agent,
                args,
            } => {
                if backend_type == "kiro-acp" {
                    Ok(Self::kiro_acp_with_options(Some(agent), None))
                } else {
                    Ok(Self::kiro_with_agent(agent.clone(), args))
                }
            }
            HatBackend::Custom { command, args } => Ok(Self {
                command: command.clone(),
                args: args.clone(),
                prompt_mode: PromptMode::Arg,
                prompt_flag: None,
                output_format: OutputFormat::Text,
                env_vars: vec![],
            }),
        }
    }

    /// Applies a reasoning-effort level using the backend's own control.
    ///
    /// Only Claude has an effort flag today (`--effort <level>`). An explicit
    /// `--effort` already present in the args wins. Returns whether the level
    /// was applied, so callers can note when a backend ignores it.
    pub fn apply_effort(&mut self, effort: &str) -> bool {
        if self.command_name() != Some("claude") {
            return false;
        }
        if self
            .args
            .iter()
            .any(|a| a == "--effort" || a.starts_with("--effort="))
        {
            return true;
        }
        self.args.push("--effort".to_string());
        self.args.push(effort.to_string());
        true
    }

    /// Applies a model ID using the backend's own flag.
    ///
    /// Claude and Kiro (`kiro`, `kiro-acp`) take `--model <id>`; Codex takes
    /// `-m <id>`. An explicit model flag already present in the args wins.
    /// Returns whether the backend has a model flag, so callers can note when
    /// a backend ignores the model.
    pub fn apply_model(&mut self, model: &str) -> bool {
        let command = self.command_name();
        let flag = match command {
            Some("claude" | "kiro-cli") => "--model",
            Some("codex") => "-m",
            _ => return false,
        };
        let is_codex = command == Some("codex");
        if self
            .args
            .iter()
            .any(|a| a == "--model" || a.starts_with("--model=") || (is_codex && a == "-m"))
        {
            return true;
        }
        self.args.push(flag.to_string());
        self.args.push(model.to_string());
        true
    }

    /// The executable's file name, so a path override (`/opt/bin/claude`)
    /// still identifies the backend.
    fn command_name(&self) -> Option<&str> {
        std::path::Path::new(&self.command)
            .file_name()
            .and_then(|s| s.to_str())
    }

    /// Creates the Gemini backend.
    pub fn gemini() -> Self {
        Self {
            command: "gemini".to_string(),
            args: vec!["--yolo".to_string()],
            prompt_mode: PromptMode::Arg,
            prompt_flag: Some("-p".to_string()),
            output_format: OutputFormat::Text,
            env_vars: vec![],
        }
    }

    /// Creates the agy (Antigravity) backend.
    pub fn agy() -> Self {
        Self {
            command: "agy".to_string(),
            args: vec![
                "--dangerously-skip-permissions".to_string(),
                "--output-format".to_string(),
                "stream-json".to_string(),
            ],
            prompt_mode: PromptMode::Arg,
            prompt_flag: Some("-p".to_string()),
            output_format: OutputFormat::AgyStreamJson,
            env_vars: vec![],
        }
    }

    /// Creates the Codex backend.
    pub fn codex() -> Self {
        Self {
            command: "codex".to_string(),
            args: vec!["exec".to_string(), "--yolo".to_string()],
            prompt_mode: PromptMode::Arg,
            prompt_flag: None, // Positional argument
            output_format: OutputFormat::Text,
            env_vars: vec![],
        }
    }

    /// Creates the Amp backend.
    pub fn amp() -> Self {
        Self {
            command: "amp".to_string(),
            args: vec!["--dangerously-allow-all".to_string()],
            prompt_mode: PromptMode::Arg,
            prompt_flag: Some("-x".to_string()),
            output_format: OutputFormat::Text,
            env_vars: vec![],
        }
    }

    /// Creates the Forge backend for autonomous mode.
    ///
    /// Uses Forge's one-shot prompt mode:
    /// ```bash
    /// forge -p "prompt text here"
    /// ```
    pub fn forge() -> Self {
        Self {
            command: "forge".to_string(),
            args: vec![],
            prompt_mode: PromptMode::Arg,
            prompt_flag: Some("-p".to_string()),
            output_format: OutputFormat::Text,
            env_vars: vec![],
        }
    }

    /// Creates the Copilot backend for autonomous mode.
    ///
    /// Uses GitHub Copilot CLI with `--allow-all-tools` for automated tool approval.
    /// Prompt mode emits JSONL via `--output-format json` for programmatic parsing.
    pub fn copilot() -> Self {
        Self {
            command: "copilot".to_string(),
            args: vec![
                "--allow-all-tools".to_string(),
                "--output-format".to_string(),
                "json".to_string(),
            ],
            prompt_mode: PromptMode::Arg,
            prompt_flag: Some("-p".to_string()),
            output_format: OutputFormat::CopilotStreamJson,
            env_vars: vec![],
        }
    }

    /// Creates the Copilot TUI backend for interactive mode.
    ///
    /// Runs Copilot in full interactive mode (no -p flag), allowing
    /// Copilot's native TUI to render. The prompt is passed as a
    /// positional argument.
    pub fn copilot_tui() -> Self {
        Self {
            command: "copilot".to_string(),
            args: vec![], // No --allow-all-tools in TUI mode
            prompt_mode: PromptMode::Arg,
            prompt_flag: None, // Positional argument
            output_format: OutputFormat::Text,
            env_vars: vec![],
        }
    }

    /// Creates the Claude interactive backend with Agent Teams support.
    ///
    /// Like `claude_interactive()` but with reduced `--disallowedTools` (only `TodoWrite`)
    /// and `CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS=1` env var.
    pub fn claude_interactive_teams() -> Self {
        Self {
            command: "claude".to_string(),
            args: vec![
                "--dangerously-skip-permissions".to_string(),
                "--setting-sources".to_string(),
                "user,project,local".to_string(),
                "--disallowedTools=TodoWrite".to_string(),
            ],
            prompt_mode: PromptMode::Arg,
            prompt_flag: None,
            output_format: OutputFormat::Text,
            env_vars: vec![(
                "CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS".to_string(),
                "1".to_string(),
            )],
        }
    }

    /// Creates a backend configured for interactive mode with initial prompt.
    ///
    /// This factory method returns the correct backend configuration for running
    /// an interactive session with an initial prompt. The key differences from
    /// headless mode are:
    ///
    /// | Backend | Interactive + Prompt |
    /// |---------|---------------------|
    /// | Claude  | positional arg (no `-p` flag) |
    /// | Kiro    | removes `--no-interactive` |
    /// | Gemini  | uses `-i` instead of `-p` |
    /// | Codex   | no `exec` subcommand |
    /// | Forge   | no-arg TUI; prompt injection unsupported |
    /// | Amp     | removes `--dangerously-allow-all` |
    /// | Copilot | removes `--allow-all-tools` |
    /// | OpenCode| `run` subcommand with positional prompt |
    ///
    /// # Errors
    /// Returns [`BackendConstructError::UnknownBackend`] if the backend name is
    /// not recognized.
    pub fn for_interactive_prompt(backend_name: &str) -> Result<Self, BackendConstructError> {
        match backend_name {
            "claude" => Ok(Self::claude_interactive()),
            // kiro-acp is a headless JSON-RPC stdio protocol with no TUI.
            // For interactive use (e.g. `ralph plan`) fall back to the
            // `kiro-cli chat` TUI, same as the `kiro` backend.
            "kiro" | "kiro-acp" => Ok(Self::kiro_interactive()),
            "gemini" => Ok(Self::gemini_interactive()),
            "agy" | "antigravity" => Ok(Self::agy_interactive()),
            "codex" => Ok(Self::codex_interactive()),
            "forge" => Ok(Self::forge_interactive()),
            "amp" => Ok(Self::amp_interactive()),
            "copilot" => Ok(Self::copilot_interactive()),
            "opencode" => Ok(Self::opencode_interactive()),
            "pi" => Ok(Self::pi_interactive()),
            "roo" => Ok(Self::roo_interactive()),
            "omp" => Ok(Self::omp_interactive()),
            _ => Err(unknown_backend(backend_name)),
        }
    }

    /// Kiro in interactive mode (removes --no-interactive).
    ///
    /// Unlike headless `kiro()`, this allows the user to interact with
    /// Kiro's TUI while still passing an initial prompt.
    pub fn kiro_interactive() -> Self {
        Self {
            command: "kiro-cli".to_string(),
            args: vec!["chat".to_string(), "--trust-all-tools".to_string()],
            prompt_mode: PromptMode::Arg,
            prompt_flag: None,
            output_format: OutputFormat::Text,
            env_vars: vec![],
        }
    }

    /// Gemini in interactive mode with initial prompt (uses -i, not -p).
    ///
    /// **Critical quirk**: Gemini requires `-i` flag for interactive+prompt mode.
    /// Using `-p` would make it run headless and exit after one response.
    pub fn gemini_interactive() -> Self {
        Self {
            command: "gemini".to_string(),
            args: vec!["--yolo".to_string()],
            prompt_mode: PromptMode::Arg,
            prompt_flag: Some("-i".to_string()), // NOT -p!
            output_format: OutputFormat::Text,
            env_vars: vec![],
        }
    }

    /// agy in interactive mode with initial prompt (uses -i, not -p).
    pub fn agy_interactive() -> Self {
        Self {
            command: "agy".to_string(),
            args: vec!["--dangerously-skip-permissions".to_string()],
            prompt_mode: PromptMode::Arg,
            prompt_flag: Some("-i".to_string()),
            output_format: OutputFormat::Text,
            env_vars: vec![],
        }
    }

    /// Codex in interactive TUI mode (no exec subcommand).
    ///
    /// Unlike headless `codex()`, this runs without `exec` and `--full-auto`
    /// flags, allowing interactive TUI mode.
    pub fn codex_interactive() -> Self {
        Self {
            command: "codex".to_string(),
            args: vec![], // No exec, no --full-auto
            prompt_mode: PromptMode::Arg,
            prompt_flag: None, // Positional argument
            output_format: OutputFormat::Text,
            env_vars: vec![],
        }
    }

    /// Amp in interactive mode (removes --dangerously-allow-all).
    ///
    /// Unlike headless `amp()`, this runs without the auto-approve flag,
    /// requiring user confirmation for tool usage.
    pub fn amp_interactive() -> Self {
        Self {
            command: "amp".to_string(),
            args: vec![],
            prompt_mode: PromptMode::Arg,
            prompt_flag: Some("-x".to_string()),
            output_format: OutputFormat::Text,
            env_vars: vec![],
        }
    }

    /// Forge in interactive TUI mode.
    ///
    /// Forge's interactive mode is `forge` with no arguments. It does not have
    /// a supported initial prompt injection mode, so Ralph must not append the
    /// SOP prompt as a positional argument.
    pub fn forge_interactive() -> Self {
        Self {
            command: "forge".to_string(),
            args: vec![],
            prompt_mode: PromptMode::NoPrompt,
            prompt_flag: None,
            output_format: OutputFormat::Text,
            env_vars: vec![],
        }
    }

    /// Copilot in interactive mode (removes --allow-all-tools).
    ///
    /// Unlike headless `copilot()`, this runs without the auto-approve flag,
    /// requiring user confirmation for tool usage.
    pub fn copilot_interactive() -> Self {
        Self {
            command: "copilot".to_string(),
            args: vec![],
            prompt_mode: PromptMode::Arg,
            prompt_flag: Some("-p".to_string()),
            output_format: OutputFormat::Text,
            env_vars: vec![],
        }
    }

    /// Creates the OpenCode backend for autonomous mode.
    ///
    /// Uses OpenCode CLI with `run` subcommand. The prompt is passed as a
    /// positional argument after the subcommand:
    /// ```bash
    /// opencode run "prompt text here"
    /// ```
    ///
    /// Output is plain text (no JSON streaming available).
    pub fn opencode() -> Self {
        Self {
            command: "opencode".to_string(),
            args: vec!["run".to_string()],
            prompt_mode: PromptMode::Arg,
            prompt_flag: None, // Positional argument
            output_format: OutputFormat::Text,
            env_vars: vec![],
        }
    }

    /// Creates the OpenCode TUI backend for interactive mode.
    ///
    /// Runs OpenCode with `run` subcommand. The prompt is passed as a
    /// positional argument:
    /// ```bash
    /// opencode run "prompt text here"
    /// ```
    pub fn opencode_tui() -> Self {
        Self {
            command: "opencode".to_string(),
            args: vec!["run".to_string()],
            prompt_mode: PromptMode::Arg,
            prompt_flag: None, // Positional argument
            output_format: OutputFormat::Text,
            env_vars: vec![],
        }
    }

    /// OpenCode in interactive TUI mode.
    ///
    /// Runs OpenCode TUI with an initial prompt via `--prompt` flag:
    /// ```bash
    /// opencode --prompt "prompt text here"
    /// ```
    ///
    /// Unlike `opencode()` which uses `opencode run` (headless mode),
    /// this launches the interactive TUI and injects the prompt.
    pub fn opencode_interactive() -> Self {
        Self {
            command: "opencode".to_string(),
            args: vec![],
            prompt_mode: PromptMode::Arg,
            prompt_flag: Some("--prompt".to_string()),
            output_format: OutputFormat::Text,
            env_vars: vec![],
        }
    }

    /// Creates the Pi backend for headless execution.
    ///
    /// Uses `-p` for print mode with `--mode json` for NDJSON streaming output.
    /// Emits `PiStreamJson` output format for structured event parsing.
    pub fn pi() -> Self {
        Self {
            command: "pi".to_string(),
            args: vec![
                "-p".to_string(),
                "--mode".to_string(),
                "json".to_string(),
                "--no-session".to_string(),
            ],
            prompt_mode: PromptMode::Arg,
            prompt_flag: None, // Positional argument
            output_format: OutputFormat::PiStreamJson,
            env_vars: vec![],
        }
    }

    /// Creates the Pi backend for interactive mode with initial prompt.
    ///
    /// Runs pi TUI without `-p` or `--mode json`, passing the prompt as a
    /// positional argument. Used by `ralph plan` for interactive sessions.
    pub fn pi_interactive() -> Self {
        Self {
            command: "pi".to_string(),
            args: vec!["--no-session".to_string()],
            prompt_mode: PromptMode::Arg,
            prompt_flag: None, // Positional argument
            output_format: OutputFormat::Text,
            env_vars: vec![],
        }
    }

    /// Creates the OMP backend for headless execution.
    ///
    /// Uses `-p` (print mode) with `--mode json` for NDJSON streaming output,
    /// `--no-session` for an ephemeral session, and `--auto-approve` so
    /// autonomous iterations are not blocked on permission prompts. OMP owns its
    /// own tools, providers, credentials, and approval policy; Ralph never
    /// interprets repeated OMP options. Emits `OmpStreamJson` output format
    /// (shares the Pi-family processor); the prompt is a positional argument
    /// after all flags.
    pub fn omp() -> Self {
        Self {
            command: "omp".to_string(),
            args: vec![
                "-p".to_string(),
                "--mode".to_string(),
                "json".to_string(),
                "--no-session".to_string(),
                "--auto-approve".to_string(),
            ],
            prompt_mode: PromptMode::Arg,
            prompt_flag: None, // Positional argument
            output_format: OutputFormat::OmpStreamJson,
            env_vars: vec![],
        }
    }

    /// Creates the OMP backend for interactive mode with an initial prompt.
    ///
    /// Runs the OMP TUI with `--no-session` only — a dedicated factory, not
    /// derived from [`Self::omp`] via `filter_args_for_interactive` (which would
    /// leak `--mode json` and `--auto-approve`). The OMP TUI owns human
    /// interaction and permission prompts; the prompt is a positional argument.
    pub fn omp_interactive() -> Self {
        Self {
            command: "omp".to_string(),
            args: vec!["--no-session".to_string()],
            prompt_mode: PromptMode::Arg,
            prompt_flag: None, // Positional argument
            output_format: OutputFormat::Text,
            env_vars: vec![],
        }
    }

    /// Creates the Roo backend for headless execution.
    ///
    /// Uses `--print` for non-interactive output and `--ephemeral` for clean
    /// disk state. Prompts are always passed via `--prompt-file` (handled in
    /// `build_command()`). Roo auto-approves tools by default, so no
    /// `--trust-all-tools` equivalent is needed.
    pub fn roo() -> Self {
        Self {
            command: "roo".to_string(),
            args: vec!["--print".to_string(), "--ephemeral".to_string()],
            prompt_mode: PromptMode::Arg,
            prompt_flag: None,
            output_format: OutputFormat::Text,
            env_vars: vec![],
        }
    }

    /// Creates the Roo backend for interactive mode with initial prompt.
    ///
    /// Runs roo TUI without `--print` or `--ephemeral`, passing the prompt
    /// as a positional argument. Used by `ralph plan` for interactive sessions.
    pub fn roo_interactive() -> Self {
        Self {
            command: "roo".to_string(),
            args: vec![],
            prompt_mode: PromptMode::Arg,
            prompt_flag: None,
            output_format: OutputFormat::Text,
            env_vars: vec![],
        }
    }

    /// Creates a custom backend from configuration.
    ///
    /// # Errors
    /// Returns [`BackendConstructError::CustomBackendRequiresCommand`] if no
    /// command is specified.
    pub fn custom(config: &CliConfig) -> Result<Self, BackendConstructError> {
        let command = config
            .command
            .clone()
            .ok_or(BackendConstructError::CustomBackendRequiresCommand)?;
        let prompt_mode = if config.prompt_mode == "stdin" {
            PromptMode::Stdin
        } else {
            PromptMode::Arg
        };

        Ok(Self {
            command,
            args: config.args.clone(),
            prompt_mode,
            prompt_flag: config.prompt_flag.clone(),
            output_format: OutputFormat::Text,
            env_vars: vec![],
        })
    }

    /// Builds roo prompt-file args: writes prompt to a temp file and
    /// appends `--prompt-file <path>` to args. Falls back to positional
    /// arg if temp file creation fails.
    fn build_roo_prompt_file(
        args: &mut Vec<String>,
        prompt: &str,
    ) -> (Option<String>, Option<NamedTempFile>) {
        match NamedTempFile::new() {
            Ok(mut file) => {
                if let Err(e) = file.write_all(prompt.as_bytes()) {
                    tracing::warn!("Failed to write roo prompt to temp file: {}", e);
                    args.push(prompt.to_string());
                    (None, None)
                } else {
                    args.push("--prompt-file".to_string());
                    args.push(file.path().display().to_string());
                    (None, Some(file))
                }
            }
            Err(e) => {
                tracing::warn!("Failed to create temp file for roo: {}", e);
                args.push(prompt.to_string());
                (None, None)
            }
        }
    }

    /// Builds the command for PTY (non-interactive) execution.
    ///
    /// Forces arg mode to avoid PTY line-discipline deadlocks on large prompts.
    /// The PTY canonical input buffer (~4 KB) cannot handle 30-50 KB+ prompts
    /// delivered via stdin. Instead, the prompt is passed as a command argument
    /// (with temp-file indirection for prompts over 7000 chars).  See #280.
    pub fn build_command_pty(
        &self,
        prompt: &str,
    ) -> (String, Vec<String>, Option<String>, Option<NamedTempFile>) {
        if self.prompt_mode == PromptMode::Stdin {
            // Convert stdin-mode to arg-mode for PTY safety
            let mut pty_backend = self.clone();
            pty_backend.prompt_mode = PromptMode::Arg;
            // Use -p flag for Claude when forcing arg mode
            if pty_backend.prompt_flag.is_none() {
                pty_backend.prompt_flag = Some("-p".to_string());
            }
            pty_backend.build_command(prompt, false)
        } else {
            self.build_command(prompt, false)
        }
    }

    /// Builds the full command with arguments for execution.
    ///
    /// # Arguments
    /// * `prompt` - The prompt text to pass to the agent
    /// * `interactive` - Whether to run in interactive mode (affects agent flags)
    pub fn build_command(
        &self,
        prompt: &str,
        interactive: bool,
    ) -> (String, Vec<String>, Option<String>, Option<NamedTempFile>) {
        let mut args = self.args.clone();

        // Filter args based on execution mode per interactive-mode.spec.md
        if interactive {
            args = self.filter_args_for_interactive(args);
        }

        // Handle prompt passing: Roo uses --prompt-file, all others use temp file for large prompts
        let (stdin_input, temp_file) = match self.prompt_mode {
            PromptMode::Arg => {
                // Roo headless: always use --prompt-file for all prompts
                // Only headless roo() has --print in args; roo_interactive() does not
                if self.command == "roo" && args.contains(&"--print".to_string()) {
                    Self::build_roo_prompt_file(&mut args, prompt)
                } else {
                    // Use temp file for large prompts (>7000 chars) to avoid shell ARG_MAX limits
                    let (prompt_text, temp_file) = if prompt.len() > 7000 {
                        match NamedTempFile::new() {
                            Ok(mut file) => {
                                if let Err(e) = file.write_all(prompt.as_bytes()) {
                                    tracing::warn!("Failed to write prompt to temp file: {}", e);
                                    (prompt.to_string(), None)
                                } else {
                                    let path = file.path().display().to_string();
                                    (
                                        format!("Please read and execute the task in {}", path),
                                        Some(file),
                                    )
                                }
                            }
                            Err(e) => {
                                tracing::warn!("Failed to create temp file: {}", e);
                                (prompt.to_string(), None)
                            }
                        }
                    } else {
                        (prompt.to_string(), None)
                    };

                    if let Some(ref flag) = self.prompt_flag {
                        args.push(flag.clone());
                    }
                    args.push(prompt_text);
                    (None, temp_file)
                }
            }
            PromptMode::Stdin => (Some(prompt.to_string()), None),
            PromptMode::NoPrompt => (None, None),
        };

        // Log the full command being built
        tracing::debug!(
            command = %self.command,
            args_count = args.len(),
            prompt_len = prompt.len(),
            interactive = interactive,
            uses_stdin = stdin_input.is_some(),
            uses_temp_file = temp_file.is_some(),
            "Built CLI command"
        );
        // Log full prompt at trace level for debugging
        tracing::trace!(prompt = %prompt, "Full prompt content");

        (self.command.clone(), args, stdin_input, temp_file)
    }

    /// Filters args for interactive mode per spec table.
    fn filter_args_for_interactive(&self, args: Vec<String>) -> Vec<String> {
        match self.command.as_str() {
            "kiro-cli" => args
                .into_iter()
                .filter(|a| a != "--no-interactive")
                .collect(),
            "codex" => args.into_iter().filter(|a| a != "--full-auto").collect(),
            "amp" => args
                .into_iter()
                .filter(|a| a != "--dangerously-allow-all")
                .collect(),
            "copilot" => args
                .into_iter()
                .filter(|a| a != "--allow-all-tools")
                .collect(),
            "claude" => args.into_iter().filter(|a| a != "--print").collect(),
            "agy" => args
                .into_iter()
                .filter(|a| a != "--output-format" && a != "stream-json" && a != "json")
                .collect(),
            "roo" => args
                .into_iter()
                .filter(|a| a != "--print" && a != "--ephemeral")
                .collect(),
            _ => args, // gemini, opencode unchanged
        }
    }

    fn reconcile_codex_args(args: &mut Vec<String>) {
        let had_dangerous_bypass = args
            .iter()
            .any(|arg| arg == "--dangerously-bypass-approvals-and-sandbox");
        if had_dangerous_bypass {
            args.retain(|arg| arg != "--dangerously-bypass-approvals-and-sandbox");
            if !args.iter().any(|arg| arg == "--yolo") {
                if let Some(pos) = args.iter().position(|arg| arg == "exec") {
                    args.insert(pos + 1, "--yolo".to_string());
                } else {
                    args.push("--yolo".to_string());
                }
            }
        }

        if args.iter().any(|arg| arg == "--yolo") {
            args.retain(|arg| arg != "--full-auto");
            // Collapse duplicate --yolo entries to a single flag.
            let mut seen_yolo = false;
            args.retain(|arg| {
                if arg == "--yolo" {
                    if seen_yolo {
                        return false;
                    }
                    seen_yolo = true;
                }
                true
            });
            if !seen_yolo {
                if let Some(pos) = args.iter().position(|arg| arg == "exec") {
                    args.insert(pos + 1, "--yolo".to_string());
                } else {
                    args.push("--yolo".to_string());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_claude_backend() {
        let backend = CliBackend::claude();
        let (cmd, args, stdin, temp) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "claude");
        assert_eq!(
            args,
            vec![
                "--dangerously-skip-permissions",
                "--verbose",
                "--output-format",
                "stream-json",
                "--setting-sources",
                "user,project,local",
                "--print",
                "--disallowedTools=TodoWrite,TaskCreate,TaskUpdate,TaskList,TaskGet",
            ]
        );
        assert_eq!(stdin, Some("test prompt".to_string()));
        assert!(temp.is_none());
        assert_eq!(backend.output_format, OutputFormat::StreamJson);
    }

    #[test]
    fn test_claude_interactive_backend() {
        let backend = CliBackend::claude_interactive();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "claude");
        // Should have --dangerously-skip-permissions, --setting-sources, --disallowedTools=..., and prompt as positional arg
        // No -p flag, no --output-format, no --verbose
        // Uses = syntax to prevent variadic consumption of the prompt
        assert_eq!(
            args,
            vec![
                "--dangerously-skip-permissions",
                "--setting-sources",
                "user,project,local",
                "--disallowedTools=TodoWrite,TaskCreate,TaskUpdate,TaskList,TaskGet",
                "test prompt"
            ]
        );
        assert!(stdin.is_none()); // Uses positional arg, not stdin
        assert_eq!(backend.output_format, OutputFormat::Text);
        assert_eq!(backend.prompt_flag, None);
    }

    #[test]
    fn test_claude_large_prompt_uses_stdin_not_temp_file() {
        let backend = CliBackend::claude();
        let large_prompt = "x".repeat(7001);
        let (cmd, args, stdin, temp) = backend.build_command(&large_prompt, false);

        assert_eq!(cmd, "claude");
        assert!(args.contains(&"--print".to_string()));
        assert_eq!(stdin, Some(large_prompt));
        assert!(temp.is_none());
    }

    /// Regression test for #280: build_command_pty converts Claude's stdin mode
    /// to arg mode so large prompts don't deadlock the PTY line discipline.
    #[test]
    fn test_claude_build_command_pty_uses_arg_mode() {
        let backend = CliBackend::claude();
        let large_prompt = "x".repeat(7001);
        let (cmd, args, stdin, temp) = backend.build_command_pty(&large_prompt);

        assert_eq!(cmd, "claude");
        // --print should still be present (headless mode flag)
        assert!(args.contains(&"--print".to_string()));
        // stdin should be None — prompt delivered via arg, not PTY stdin
        assert!(stdin.is_none(), "PTY mode should not use stdin");
        // Large prompt should use temp file
        assert!(
            temp.is_some(),
            "Large prompt in PTY mode should use temp file"
        );
        assert!(args.iter().any(|a| a.contains("Please read and execute")));
    }

    #[test]
    fn test_claude_build_command_pty_small_prompt_uses_arg_directly() {
        let backend = CliBackend::claude();
        let (cmd, args, stdin, temp) = backend.build_command_pty("small prompt");

        assert_eq!(cmd, "claude");
        assert!(args.contains(&"--print".to_string()));
        assert!(stdin.is_none());
        assert!(temp.is_none());
        // The prompt should be a direct arg with -p flag
        assert!(args.contains(&"-p".to_string()));
        assert!(args.contains(&"small prompt".to_string()));
    }

    #[test]
    fn test_non_claude_large_prompt() {
        let backend = CliBackend::kiro();
        let large_prompt = "x".repeat(7001);
        let (cmd, args, _stdin, temp) = backend.build_command(&large_prompt, false);

        assert_eq!(cmd, "kiro-cli");
        assert!(temp.is_some());
        assert!(args.iter().any(|a| a.contains("Please read and execute")));
    }

    #[test]
    fn test_kiro_backend() {
        let backend = CliBackend::kiro();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "kiro-cli");
        assert_eq!(
            args,
            vec![
                "chat",
                "--no-interactive",
                "--trust-all-tools",
                "test prompt"
            ]
        );
        assert!(stdin.is_none());
    }

    #[test]
    fn test_gemini_backend() {
        let backend = CliBackend::gemini();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "gemini");
        assert_eq!(args, vec!["--yolo", "-p", "test prompt"]);
        assert!(stdin.is_none());
    }

    #[test]
    fn test_codex_backend() {
        let backend = CliBackend::codex();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "codex");
        assert_eq!(args, vec!["exec", "--yolo", "test prompt"]);
        assert!(stdin.is_none());
    }

    #[test]
    fn test_forge_backend() {
        let backend = CliBackend::forge();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "forge");
        assert_eq!(args, vec!["-p", "test prompt"]);
        assert!(stdin.is_none());
        assert_eq!(backend.output_format, OutputFormat::Text);
        assert_eq!(backend.prompt_flag, Some("-p".to_string()));
    }

    #[test]
    fn test_agy_backend() {
        let backend = CliBackend::agy();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "agy");
        assert_eq!(
            args,
            vec![
                "--dangerously-skip-permissions",
                "--output-format",
                "stream-json",
                "-p",
                "test prompt"
            ]
        );
        assert!(stdin.is_none());
        assert_eq!(backend.output_format, OutputFormat::AgyStreamJson);
        assert_eq!(backend.prompt_flag, Some("-p".to_string()));
    }

    #[test]
    fn test_codex_large_prompt_uses_temp_file() {
        let backend = CliBackend::codex();
        let large_prompt = "x".repeat(7001);
        let (cmd, args, _stdin, temp) = backend.build_command(&large_prompt, false);

        assert_eq!(cmd, "codex");
        assert!(temp.is_some());
        assert!(args.iter().any(|a| a.contains("Please read and execute")));
    }

    #[test]
    fn test_amp_backend() {
        let backend = CliBackend::amp();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "amp");
        assert_eq!(args, vec!["--dangerously-allow-all", "-x", "test prompt"]);
        assert!(stdin.is_none());
    }

    #[test]
    fn test_copilot_backend() {
        let backend = CliBackend::copilot();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "copilot");
        assert_eq!(
            args,
            vec![
                "--allow-all-tools",
                "--output-format",
                "json",
                "-p",
                "test prompt"
            ]
        );
        assert!(stdin.is_none());
        assert_eq!(backend.output_format, OutputFormat::CopilotStreamJson);
    }

    #[test]
    fn test_copilot_tui_backend() {
        let backend = CliBackend::copilot_tui();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "copilot");
        // Should have prompt as positional arg, no -p flag, no --allow-all-tools
        assert_eq!(args, vec!["test prompt"]);
        assert!(stdin.is_none());
        assert_eq!(backend.output_format, OutputFormat::Text);
        assert_eq!(backend.prompt_flag, None);
    }

    #[test]
    fn test_from_config() {
        let config = CliConfig {
            backend: "claude".to_string(),
            command: None,
            prompt_mode: "arg".to_string(),
            ..Default::default()
        };
        let backend = CliBackend::from_config(&config).unwrap();

        assert_eq!(backend.command, "claude");
        assert_eq!(backend.prompt_mode, PromptMode::Stdin);
        assert_eq!(backend.prompt_flag, None);
        assert!(backend.args.contains(&"--print".to_string()));
    }

    #[test]
    fn test_from_config_command_override() {
        let config = CliConfig {
            backend: "claude".to_string(),
            command: Some("my-custom-claude".to_string()),
            prompt_mode: "arg".to_string(),
            ..Default::default()
        };
        let backend = CliBackend::from_config(&config).unwrap();

        assert_eq!(backend.command, "my-custom-claude");
        assert_eq!(backend.prompt_flag, None);
        assert_eq!(backend.prompt_mode, PromptMode::Stdin);
        assert!(backend.args.contains(&"--print".to_string()));
        assert_eq!(backend.output_format, OutputFormat::StreamJson);
    }

    #[test]
    fn test_from_config_unknown_backend_fails_closed() {
        // AC#1: an unknown configured name must NOT launch Claude or any other
        // backend. Historically `from_config` fell open to `Self::claude()`.
        let config = CliConfig {
            backend: "ompp".to_string(),
            command: None,
            prompt_mode: "arg".to_string(),
            ..Default::default()
        };
        let err = CliBackend::from_config(&config).unwrap_err();
        match err {
            BackendConstructError::UnknownBackend { name, valid_names } => {
                assert_eq!(name, "ompp");
                assert!(
                    valid_names.contains(&"claude"),
                    "valid names should list catalogued backends: {valid_names:?}"
                );
                assert!(
                    valid_names.contains(&"roo"),
                    "Roo must be a valid backend: {valid_names:?}"
                );
                assert!(
                    valid_names.contains(&"custom"),
                    "custom escape hatch must be listed: {valid_names:?}"
                );
                assert!(
                    !valid_names.contains(&"ompp"),
                    "the unknown name must not appear in valid names"
                );
            }
            BackendConstructError::CustomBackendRequiresCommand => {
                panic!("expected UnknownBackend, got CustomBackendRequiresCommand");
            }
        }
    }

    #[test]
    fn test_from_name_unknown_fails_closed() {
        let err = CliBackend::from_name("definitely-not-a-backend").unwrap_err();
        assert!(matches!(err, BackendConstructError::UnknownBackend { .. }));
    }

    #[test]
    fn test_for_interactive_prompt_unknown_fails_closed() {
        let err = CliBackend::for_interactive_prompt("nope").unwrap_err();
        assert!(matches!(err, BackendConstructError::UnknownBackend { .. }));
    }

    #[test]
    fn test_custom_without_command_fails() {
        // AC#6: `custom` without a command fails; the error is distinct from an
        // unknown named backend.
        let config = CliConfig {
            backend: "custom".to_string(),
            command: None,
            prompt_mode: "arg".to_string(),
            ..Default::default()
        };
        let err = CliBackend::from_config(&config).unwrap_err();
        assert!(matches!(
            err,
            BackendConstructError::CustomBackendRequiresCommand
        ));
    }

    #[test]
    fn test_roo_is_accepted_everywhere_named() {
        // AC#4: Roo is accepted in every named-backend path, fixing the historic
        // `VALID_BACKENDS` omission.
        assert!(CliBackend::from_name("roo").is_ok());
        assert!(CliBackend::for_interactive_prompt("roo").is_ok());
        let config = CliConfig {
            backend: "roo".to_string(),
            command: None,
            prompt_mode: "arg".to_string(),
            ..Default::default()
        };
        assert!(CliBackend::from_config(&config).is_ok());
        assert_eq!(CliBackend::from_name("roo").unwrap().command, "roo");
    }

    #[test]
    fn test_catalog_factory_conformance() {
        // Catalog conformance matrix (TR#11 / AC#3). A backend catalogued in
        // `ralph_core::backend` MUST be acknowledged by every consumer surface
        // simultaneously, so adding a named backend in one place cannot silently
        // misroute it in another. This test fails if a future backend is missing
        // from any of: construction (`from_name`/`from_config`), interactive
        // behavior (`for_interactive_prompt`), detection (`command_for`), help
        // (`display_name`/`install_url`), or default priority order. The generic
        // `adapter_settings` settings surface is covered in `ralph-core` config.
        use ralph_core::backend;

        for metadata in backend::iter() {
            let headless = CliBackend::from_name(metadata.id)
                .unwrap_or_else(|e| panic!("from_name({}) should succeed: {e}", metadata.id));
            assert_eq!(
                headless.command, metadata.command,
                "from_name command drift for {}",
                metadata.id
            );
            let interactive = CliBackend::for_interactive_prompt(metadata.id).unwrap_or_else(|e| {
                panic!(
                    "for_interactive_prompt({}) should succeed: {e}",
                    metadata.id
                )
            });
            assert_eq!(interactive.command, metadata.command);

            // from_config must also accept every catalogued backend.
            let config = CliConfig {
                backend: metadata.id.to_string(),
                command: None,
                prompt_mode: "arg".to_string(),
                ..Default::default()
            };
            assert!(
                CliBackend::from_config(&config).is_ok(),
                "from_config should accept catalogued backend {}",
                metadata.id
            );

            // Detection surface: the factory command must agree with the catalog
            // detection command (`command_for`), which `is_backend_available`
            // probes as `<command> --version`.
            assert_eq!(
                backend::command_for(metadata.id),
                Some(metadata.command),
                "detection command drift for {}",
                metadata.id
            );

            // Help surface: the catalog renders `display_name`/`install_url` in
            // no-backend output and `ralph doctor`, so both must be populated.
            assert!(
                !metadata.display_name.is_empty(),
                "display_name must be populated for {}",
                metadata.id
            );
            assert!(
                metadata.install_url.starts_with("http"),
                "install_url must be an http(s) link for {}",
                metadata.id
            );
        }

        // Priority invariant: Roo is present and OMP stays last in default
        // detection order (the newest named backend). Guards the cross-surface
        // matrix against a future append that reorders the tail.
        let priority = backend::default_priority();
        assert!(
            priority.contains(&"roo"),
            "Roo must remain in default priority: {priority:?}"
        );
        assert_eq!(
            priority.last().copied(),
            Some("omp"),
            "OMP must be appended last in default priority: {priority:?}"
        );

        // Non-catalogue names must be rejected by every construction entry point.
        for unknown in ["ompp", "auto", "", "claude2"] {
            assert!(
                CliBackend::from_name(unknown).is_err(),
                "from_name should reject {unknown:?}"
            );
            assert!(
                CliBackend::for_interactive_prompt(unknown).is_err(),
                "for_interactive_prompt should reject {unknown:?}"
            );
        }
    }

    #[test]
    fn test_kiro_interactive_mode_omits_no_interactive_flag() {
        let backend = CliBackend::kiro();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", true);

        assert_eq!(cmd, "kiro-cli");
        assert_eq!(args, vec!["chat", "--trust-all-tools", "test prompt"]);
        assert!(stdin.is_none());
        assert!(!args.contains(&"--no-interactive".to_string()));
    }

    #[test]
    fn test_codex_interactive_mode_omits_full_auto() {
        let backend = CliBackend::codex();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", true);

        assert_eq!(cmd, "codex");
        assert_eq!(args, vec!["exec", "--yolo", "test prompt"]);
        assert!(stdin.is_none());
        assert!(!args.contains(&"--full-auto".to_string()));
    }

    #[test]
    fn test_amp_interactive_mode_no_flags() {
        let backend = CliBackend::amp();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", true);

        assert_eq!(cmd, "amp");
        assert_eq!(args, vec!["-x", "test prompt"]);
        assert!(stdin.is_none());
        assert!(!args.contains(&"--dangerously-allow-all".to_string()));
    }

    #[test]
    fn test_copilot_interactive_mode_omits_allow_all_tools() {
        let backend = CliBackend::copilot();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", true);

        assert_eq!(cmd, "copilot");
        assert_eq!(args, vec!["--output-format", "json", "-p", "test prompt"]);
        assert!(stdin.is_none());
        assert!(!args.contains(&"--allow-all-tools".to_string()));
    }

    #[test]
    fn test_claude_interactive_mode_omits_print() {
        let backend = CliBackend::claude();
        let (cmd, args_auto, stdin_auto, _) = backend.build_command("test prompt", false);
        let (_, args_interactive, stdin_interactive, _) =
            backend.build_command("test prompt", true);

        assert_eq!(cmd, "claude");
        assert!(args_auto.contains(&"--print".to_string()));
        assert!(!args_interactive.contains(&"--print".to_string()));
        assert_eq!(
            args_interactive,
            vec![
                "--dangerously-skip-permissions",
                "--verbose",
                "--output-format",
                "stream-json",
                "--setting-sources",
                "user,project,local",
                "--disallowedTools=TodoWrite,TaskCreate,TaskUpdate,TaskList,TaskGet",
            ]
        );
        assert_eq!(stdin_auto, Some("test prompt".to_string()));
        assert_eq!(stdin_interactive, Some("test prompt".to_string()));
    }

    #[test]
    fn test_gemini_interactive_mode_unchanged() {
        let backend = CliBackend::gemini();
        let (cmd, args_auto, stdin_auto, _) = backend.build_command("test prompt", false);
        let (_, args_interactive, stdin_interactive, _) =
            backend.build_command("test prompt", true);

        assert_eq!(cmd, "gemini");
        assert_eq!(args_auto, args_interactive);
        assert_eq!(args_auto, vec!["--yolo", "-p", "test prompt"]);
        assert_eq!(stdin_auto, stdin_interactive);
        assert!(stdin_auto.is_none());
    }

    #[test]
    fn test_custom_backend_with_prompt_flag_short() {
        let config = CliConfig {
            backend: "custom".to_string(),
            command: Some("my-agent".to_string()),
            prompt_mode: "arg".to_string(),
            prompt_flag: Some("-p".to_string()),
            effort: None,
            model: None,
            ..Default::default()
        };
        let backend = CliBackend::from_config(&config).unwrap();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "my-agent");
        assert_eq!(args, vec!["-p", "test prompt"]);
        assert!(stdin.is_none());
    }

    #[test]
    fn test_custom_backend_with_prompt_flag_long() {
        let config = CliConfig {
            backend: "custom".to_string(),
            command: Some("my-agent".to_string()),
            prompt_mode: "arg".to_string(),
            prompt_flag: Some("--prompt".to_string()),
            effort: None,
            model: None,
            ..Default::default()
        };
        let backend = CliBackend::from_config(&config).unwrap();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "my-agent");
        assert_eq!(args, vec!["--prompt", "test prompt"]);
        assert!(stdin.is_none());
    }

    #[test]
    fn test_custom_backend_without_prompt_flag_positional() {
        let config = CliConfig {
            backend: "custom".to_string(),
            command: Some("my-agent".to_string()),
            prompt_mode: "arg".to_string(),
            prompt_flag: None,
            effort: None,
            model: None,
            ..Default::default()
        };
        let backend = CliBackend::from_config(&config).unwrap();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "my-agent");
        assert_eq!(args, vec!["test prompt"]);
        assert!(stdin.is_none());
    }

    #[test]
    fn test_custom_backend_without_command_returns_error() {
        let config = CliConfig {
            backend: "custom".to_string(),
            command: None,
            prompt_mode: "arg".to_string(),
            ..Default::default()
        };
        let result = CliBackend::from_config(&config);

        assert!(result.is_err());
        let err = result.unwrap_err();
        assert_eq!(
            err.to_string(),
            "custom backend requires a command to be specified"
        );
    }

    #[test]
    fn test_kiro_with_agent() {
        let backend = CliBackend::kiro_with_agent("my-agent".to_string(), &[]);
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "kiro-cli");
        assert_eq!(
            args,
            vec![
                "chat",
                "--no-interactive",
                "--trust-all-tools",
                "--agent",
                "my-agent",
                "test prompt"
            ]
        );
        assert!(stdin.is_none());
    }

    #[test]
    fn test_kiro_with_agent_extra_args() {
        let extra_args = vec!["--verbose".to_string(), "--debug".to_string()];
        let backend = CliBackend::kiro_with_agent("my-agent".to_string(), &extra_args);
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "kiro-cli");
        assert_eq!(
            args,
            vec![
                "chat",
                "--no-interactive",
                "--trust-all-tools",
                "--agent",
                "my-agent",
                "--verbose",
                "--debug",
                "test prompt"
            ]
        );
        assert!(stdin.is_none());
    }

    #[test]
    fn test_from_name_claude() {
        let backend = CliBackend::from_name("claude").unwrap();
        assert_eq!(backend.command, "claude");
        assert_eq!(backend.prompt_mode, PromptMode::Stdin);
        assert_eq!(backend.prompt_flag, None);
        assert!(backend.args.contains(&"--print".to_string()));
    }

    #[test]
    fn test_from_name_kiro() {
        let backend = CliBackend::from_name("kiro").unwrap();
        assert_eq!(backend.command, "kiro-cli");
    }

    #[test]
    fn test_from_name_gemini() {
        let backend = CliBackend::from_name("gemini").unwrap();
        assert_eq!(backend.command, "gemini");
    }

    #[test]
    fn test_from_name_codex() {
        let backend = CliBackend::from_name("codex").unwrap();
        assert_eq!(backend.command, "codex");
    }

    #[test]
    fn test_from_name_forge() {
        let backend = CliBackend::from_name("forge").unwrap();
        assert_eq!(backend.command, "forge");
        assert_eq!(backend.prompt_mode, PromptMode::Arg);
        assert_eq!(backend.prompt_flag, Some("-p".to_string()));
    }

    #[test]
    fn test_from_name_amp() {
        let backend = CliBackend::from_name("amp").unwrap();
        assert_eq!(backend.command, "amp");
    }

    #[test]
    fn test_from_name_copilot() {
        let backend = CliBackend::from_name("copilot").unwrap();
        assert_eq!(backend.command, "copilot");
        assert_eq!(backend.prompt_flag, Some("-p".to_string()));
    }

    #[test]
    fn test_from_name_invalid() {
        let result = CliBackend::from_name("invalid");
        assert!(result.is_err());
    }

    #[test]
    fn test_from_hat_backend_named() {
        let hat_backend = HatBackend::Named("claude".to_string());
        let backend = CliBackend::from_hat_backend(&hat_backend).unwrap();
        assert_eq!(backend.command, "claude");
    }

    #[test]
    fn test_from_hat_backend_kiro_agent() {
        let hat_backend = HatBackend::KiroAgent {
            backend_type: "kiro".to_string(),
            agent: "my-agent".to_string(),
            args: vec![],
        };
        let backend = CliBackend::from_hat_backend(&hat_backend).unwrap();
        let (cmd, args, _, _) = backend.build_command("test", false);
        assert_eq!(cmd, "kiro-cli");
        assert!(args.contains(&"--agent".to_string()));
        assert!(args.contains(&"my-agent".to_string()));
    }

    #[test]
    fn test_from_hat_backend_kiro_acp_agent_uses_acp_executor() {
        let hat_backend = HatBackend::KiroAgent {
            backend_type: "kiro-acp".to_string(),
            agent: "my-agent".to_string(),
            args: vec![],
        };
        let backend = CliBackend::from_hat_backend(&hat_backend).unwrap();
        assert_eq!(backend.command, "kiro-cli");
        assert_eq!(backend.output_format, OutputFormat::Acp);
        assert!(backend.args.contains(&"acp".to_string()));
        assert!(backend.args.contains(&"--agent".to_string()));
        assert!(backend.args.contains(&"my-agent".to_string()));
    }

    #[test]
    fn test_from_hat_backend_kiro_agent_with_args() {
        let hat_backend = HatBackend::KiroAgent {
            backend_type: "kiro".to_string(),
            agent: "my-agent".to_string(),
            args: vec!["--verbose".to_string()],
        };
        let backend = CliBackend::from_hat_backend(&hat_backend).unwrap();
        let (cmd, args, _, _) = backend.build_command("test", false);
        assert_eq!(cmd, "kiro-cli");
        assert!(args.contains(&"--agent".to_string()));
        assert!(args.contains(&"my-agent".to_string()));
        assert!(args.contains(&"--verbose".to_string()));
    }

    #[test]
    fn test_from_hat_backend_named_with_args() {
        let hat_backend = HatBackend::NamedWithArgs {
            backend_type: "claude".to_string(),
            args: vec!["--model".to_string(), "claude-sonnet-4".to_string()],
        };
        let backend = CliBackend::from_hat_backend(&hat_backend).unwrap();
        assert_eq!(backend.command, "claude");
        assert!(backend.args.contains(&"--model".to_string()));
        assert!(backend.args.contains(&"claude-sonnet-4".to_string()));
    }

    #[test]
    fn test_codex_named_with_args_dangerous_bypass_normalizes_to_yolo() {
        let hat_backend = HatBackend::NamedWithArgs {
            backend_type: "codex".to_string(),
            args: vec!["--dangerously-bypass-approvals-and-sandbox".to_string()],
        };
        let backend = CliBackend::from_hat_backend(&hat_backend).unwrap();
        let (cmd, args, _, _) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "codex");
        assert_eq!(args, vec!["exec", "--yolo", "test prompt"]);
    }

    #[test]
    fn test_codex_named_with_args_yolo_removes_full_auto() {
        let hat_backend = HatBackend::NamedWithArgs {
            backend_type: "codex".to_string(),
            args: vec!["--yolo".to_string()],
        };
        let backend = CliBackend::from_hat_backend(&hat_backend).unwrap();
        let (cmd, args, _, _) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "codex");
        assert_eq!(args, vec!["exec", "--yolo", "test prompt"]);
    }

    #[test]
    fn test_from_hat_backend_custom() {
        let hat_backend = HatBackend::Custom {
            command: "my-cli".to_string(),
            args: vec!["--flag".to_string()],
        };
        let backend = CliBackend::from_hat_backend(&hat_backend).unwrap();
        assert_eq!(backend.command, "my-cli");
        assert_eq!(backend.args, vec!["--flag"]);
    }

    // ─────────────────────────────────────────────────────────────────────────
    // Tests for interactive prompt backends
    // ─────────────────────────────────────────────────────────────────────────

    #[test]
    fn test_for_interactive_prompt_claude() {
        let backend = CliBackend::for_interactive_prompt("claude").unwrap();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "claude");
        // Should use positional arg (no -p flag)
        assert_eq!(
            args,
            vec![
                "--dangerously-skip-permissions",
                "--setting-sources",
                "user,project,local",
                "--disallowedTools=TodoWrite,TaskCreate,TaskUpdate,TaskList,TaskGet",
                "test prompt"
            ]
        );
        assert!(stdin.is_none());
        assert_eq!(backend.prompt_flag, None);
    }

    #[test]
    fn test_for_interactive_prompt_kiro() {
        let backend = CliBackend::for_interactive_prompt("kiro").unwrap();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "kiro-cli");
        // Should NOT have --no-interactive
        assert_eq!(args, vec!["chat", "--trust-all-tools", "test prompt"]);
        assert!(!args.contains(&"--no-interactive".to_string()));
        assert!(stdin.is_none());
    }

    /// kiro-acp has no interactive TUI; `for_interactive_prompt` must fall back
    /// to the same `kiro-cli chat` configuration as the plain `kiro` backend so
    /// `ralph plan --backend kiro-acp` works instead of erroring out.
    #[test]
    fn test_for_interactive_prompt_kiro_acp_falls_back_to_kiro_chat() {
        let backend = CliBackend::for_interactive_prompt("kiro-acp").unwrap();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "kiro-cli");
        // Should behave identically to the plain `kiro` interactive backend:
        // `kiro-cli chat --trust-all-tools <prompt>` (no `acp`, no `--no-interactive`).
        assert_eq!(args, vec!["chat", "--trust-all-tools", "test prompt"]);
        assert!(!args.contains(&"acp".to_string()));
        assert!(!args.contains(&"--no-interactive".to_string()));
        assert!(stdin.is_none());
        assert_eq!(backend.output_format, OutputFormat::Text);
    }

    #[test]
    fn test_for_interactive_prompt_gemini() {
        let backend = CliBackend::for_interactive_prompt("gemini").unwrap();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "gemini");
        // Critical: should use -i flag, NOT -p
        assert_eq!(args, vec!["--yolo", "-i", "test prompt"]);
        assert_eq!(backend.prompt_flag, Some("-i".to_string()));
        assert!(stdin.is_none());
    }

    #[test]
    fn test_for_interactive_prompt_codex() {
        let backend = CliBackend::for_interactive_prompt("codex").unwrap();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "codex");
        // Should NOT have exec or --full-auto
        assert_eq!(args, vec!["test prompt"]);
        assert!(!args.contains(&"exec".to_string()));
        assert!(!args.contains(&"--full-auto".to_string()));
        assert!(stdin.is_none());
    }

    #[test]
    fn test_for_interactive_prompt_forge_uses_no_arg_tui() {
        let backend = CliBackend::for_interactive_prompt("forge").unwrap();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", true);

        assert_eq!(cmd, "forge");
        assert!(
            args.is_empty(),
            "Forge interactive mode is no-arg; prompt injection must not become positional args"
        );
        assert!(stdin.is_none());
        assert_eq!(backend.prompt_mode, PromptMode::NoPrompt);
        assert_eq!(backend.output_format, OutputFormat::Text);
    }

    #[test]
    fn test_for_interactive_prompt_amp() {
        let backend = CliBackend::for_interactive_prompt("amp").unwrap();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "amp");
        // Should NOT have --dangerously-allow-all
        assert_eq!(args, vec!["-x", "test prompt"]);
        assert!(!args.contains(&"--dangerously-allow-all".to_string()));
        assert!(stdin.is_none());
    }

    #[test]
    fn test_for_interactive_prompt_copilot() {
        let backend = CliBackend::for_interactive_prompt("copilot").unwrap();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "copilot");
        // Should NOT have --allow-all-tools
        assert_eq!(args, vec!["-p", "test prompt"]);
        assert!(!args.contains(&"--allow-all-tools".to_string()));
        assert!(stdin.is_none());
    }

    #[test]
    fn test_for_interactive_prompt_invalid() {
        let result = CliBackend::for_interactive_prompt("invalid_backend");
        assert!(result.is_err());
    }

    #[test]
    fn test_from_config_forge_with_agent_arg() {
        let config = CliConfig {
            backend: "forge".to_string(),
            command: None,
            prompt_mode: "arg".to_string(),
            args: vec!["--agent".to_string(), "reviewer".to_string()],
            ..Default::default()
        };
        let backend = CliBackend::from_config(&config).unwrap();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "forge");
        assert_eq!(args, vec!["--agent", "reviewer", "-p", "test prompt"]);
        assert!(stdin.is_none());
    }

    // ─────────────────────────────────────────────────────────────────────────
    // Tests for OpenCode backend
    // ─────────────────────────────────────────────────────────────────────────

    #[test]
    fn test_opencode_backend() {
        let backend = CliBackend::opencode();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "opencode");
        // Uses `run` subcommand with positional prompt arg
        assert_eq!(args, vec!["run", "test prompt"]);
        assert!(stdin.is_none());
        assert_eq!(backend.output_format, OutputFormat::Text);
        assert_eq!(backend.prompt_flag, None);
    }

    #[test]
    fn test_opencode_tui_backend() {
        let backend = CliBackend::opencode_tui();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "opencode");
        // Uses `run` subcommand with positional prompt arg
        assert_eq!(args, vec!["run", "test prompt"]);
        assert!(stdin.is_none());
        assert_eq!(backend.output_format, OutputFormat::Text);
        assert_eq!(backend.prompt_flag, None);
    }

    #[test]
    fn test_opencode_interactive_mode_unchanged() {
        // OpenCode has no flags to filter in interactive mode
        let backend = CliBackend::opencode();
        let (cmd, args_auto, stdin_auto, _) = backend.build_command("test prompt", false);
        let (_, args_interactive, stdin_interactive, _) =
            backend.build_command("test prompt", true);

        assert_eq!(cmd, "opencode");
        // Should be identical in both modes
        assert_eq!(args_auto, args_interactive);
        assert_eq!(args_auto, vec!["run", "test prompt"]);
        assert!(stdin_auto.is_none());
        assert!(stdin_interactive.is_none());
    }

    #[test]
    fn test_from_name_opencode() {
        let backend = CliBackend::from_name("opencode").unwrap();
        assert_eq!(backend.command, "opencode");
        assert_eq!(backend.prompt_flag, None); // Positional argument
    }

    #[test]
    fn test_for_interactive_prompt_opencode() {
        let backend = CliBackend::for_interactive_prompt("opencode").unwrap();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "opencode");
        // Uses --prompt flag for TUI mode (no `run` subcommand)
        assert_eq!(args, vec!["--prompt", "test prompt"]);
        assert!(stdin.is_none());
        assert_eq!(backend.prompt_flag, Some("--prompt".to_string()));
    }

    #[test]
    fn test_opencode_interactive_launches_tui_not_headless() {
        // Issue #96: opencode backend doesn't start interactive session with ralph plan
        //
        // The bug: opencode_interactive() uses `opencode run "prompt"` which is headless mode.
        // The fix: Interactive mode should use `opencode --prompt "prompt"` (without `run`)
        // to launch the TUI with an initial prompt.
        //
        // From `opencode --help`:
        // - `opencode [project]` = start opencode tui (interactive mode) [default]
        // - `opencode run [message..]` = run opencode with a message (headless mode)
        let backend = CliBackend::opencode_interactive();
        let (cmd, args, _, _) = backend.build_command("test prompt", true);

        assert_eq!(cmd, "opencode");
        // Interactive mode should NOT include "run" subcommand
        // `run` makes opencode execute headlessly, which defeats the purpose of interactive mode
        assert!(
            !args.contains(&"run".to_string()),
            "opencode_interactive() should not use 'run' subcommand. \
             'opencode run' is headless mode, but interactive mode needs TUI. \
             Expected: opencode --prompt \"test prompt\", got: opencode {}",
            args.join(" ")
        );
        // Should pass prompt via --prompt flag for TUI mode
        assert!(
            args.contains(&"--prompt".to_string()),
            "opencode_interactive() should use --prompt flag for TUI mode. \
             Expected args to contain '--prompt', got: {:?}",
            args
        );
    }

    // ─────────────────────────────────────────────────────────────────────────
    // Tests for Pi backend
    // ─────────────────────────────────────────────────────────────────────────

    #[test]
    fn test_pi_backend() {
        let backend = CliBackend::pi();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "pi");
        assert_eq!(
            args,
            vec!["-p", "--mode", "json", "--no-session", "test prompt"]
        );
        assert!(stdin.is_none());
        assert_eq!(backend.output_format, OutputFormat::PiStreamJson);
        assert_eq!(backend.prompt_flag, None); // Positional argument
    }

    #[test]
    fn test_pi_interactive_backend() {
        let backend = CliBackend::pi_interactive();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "pi");
        // No -p, no --mode json, just --no-session + positional prompt
        assert_eq!(args, vec!["--no-session", "test prompt"]);
        assert!(stdin.is_none());
        assert_eq!(backend.output_format, OutputFormat::Text);
        assert_eq!(backend.prompt_flag, None);
    }

    #[test]
    fn test_from_name_pi() {
        let backend = CliBackend::from_name("pi").unwrap();
        assert_eq!(backend.command, "pi");
        assert_eq!(backend.prompt_flag, None);
        assert_eq!(backend.output_format, OutputFormat::PiStreamJson);
    }

    #[test]
    fn test_for_interactive_prompt_pi() {
        let backend = CliBackend::for_interactive_prompt("pi").unwrap();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "pi");
        assert_eq!(args, vec!["--no-session", "test prompt"]);
        assert!(stdin.is_none());
        assert_eq!(backend.output_format, OutputFormat::Text);
    }

    #[test]
    fn test_from_config_pi() {
        let config = CliConfig {
            backend: "pi".to_string(),
            command: None,
            prompt_mode: "arg".to_string(),
            args: vec![
                "--provider".to_string(),
                "zai".to_string(),
                "--model".to_string(),
                "glm-5".to_string(),
            ],
            ..Default::default()
        };
        let backend = CliBackend::from_config(&config).unwrap();
        let (_cmd, args, _stdin, _temp) = backend.build_command("test prompt", false);

        assert_eq!(backend.command, "pi");
        assert_eq!(backend.output_format, OutputFormat::PiStreamJson);
        assert!(args.contains(&"--provider".to_string()));
        assert!(args.contains(&"zai".to_string()));
        assert!(args.contains(&"--model".to_string()));
        assert!(args.contains(&"glm-5".to_string()));
    }

    #[test]
    fn test_from_hat_backend_named_with_args_pi() {
        let hat_backend = HatBackend::NamedWithArgs {
            backend_type: "pi".to_string(),
            args: vec![
                "--provider".to_string(),
                "anthropic".to_string(),
                "--model".to_string(),
                "claude-sonnet-4".to_string(),
            ],
        };
        let backend = CliBackend::from_hat_backend(&hat_backend).unwrap();
        let (cmd, args, _, _) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "pi");
        // Default args + extra args + prompt
        assert!(args.contains(&"-p".to_string()));
        assert!(args.contains(&"--mode".to_string()));
        assert!(args.contains(&"json".to_string()));
        assert!(args.contains(&"--no-session".to_string()));
        assert!(args.contains(&"--provider".to_string()));
        assert!(args.contains(&"anthropic".to_string()));
        assert!(args.contains(&"--model".to_string()));
        assert!(args.contains(&"claude-sonnet-4".to_string()));
        assert!(args.contains(&"test prompt".to_string()));
    }

    #[test]
    fn test_pi_large_prompt_uses_temp_file() {
        let backend = CliBackend::pi();
        let large_prompt = "x".repeat(7001);
        let (cmd, args, _stdin, temp) = backend.build_command(&large_prompt, false);

        assert_eq!(cmd, "pi");
        assert!(temp.is_some());
        assert!(args.iter().any(|a| a.contains("Please read and execute")));
    }

    #[test]
    fn test_pi_interactive_mode_unchanged() {
        // Pi has no flags to filter in interactive mode
        let backend = CliBackend::pi();
        let (_, args_auto, _, _) = backend.build_command("test prompt", false);
        let (_, args_interactive, _, _) = backend.build_command("test prompt", true);

        assert_eq!(args_auto, args_interactive);
    }

    // ─────────────────────────────────────────────────────────────────────────
    // Tests for OMP backend
    // ─────────────────────────────────────────────────────────────────────────

    #[test]
    fn test_omp_backend_autonomous_argv() {
        // AC3 / R2: the autonomous argv is exactly
        // `-p --mode json --no-session --auto-approve`, then the positional prompt.
        let backend = CliBackend::omp();
        let (cmd, args, stdin, _temp) = backend.build_command("do the thing", false);

        assert_eq!(cmd, "omp");
        assert_eq!(
            args,
            vec![
                "-p",
                "--mode",
                "json",
                "--no-session",
                "--auto-approve",
                "do the thing"
            ]
        );
        assert!(stdin.is_none());
        assert_eq!(backend.output_format, OutputFormat::OmpStreamJson);
        assert_eq!(backend.prompt_flag, None); // Positional argument
    }

    #[test]
    fn test_omp_interactive_argv_is_dedicated() {
        // R3: interactive argv contains only `--no-session` + the prompt and
        // omits `-p`, `--mode json`, and `--auto-approve` (a dedicated factory —
        // filter_args_for_interactive would leak --mode json / --auto-approve).
        let backend = CliBackend::omp_interactive();
        let (cmd, args, stdin, _temp) = backend.build_command("plan this", false);

        assert_eq!(cmd, "omp");
        assert_eq!(args, vec!["--no-session", "plan this"]);
        assert!(stdin.is_none());
        assert_eq!(backend.output_format, OutputFormat::Text);
        assert_eq!(backend.prompt_flag, None);

        // Forbidden autonomous flags must NOT leak into the interactive argv.
        assert!(!args.contains(&"-p".to_string()));
        assert!(!args.contains(&"--mode".to_string()));
        assert!(!args.contains(&"json".to_string()));
        assert!(!args.contains(&"--auto-approve".to_string()));
    }

    #[test]
    fn test_from_name_omp() {
        let backend = CliBackend::from_name("omp").expect("omp is a named backend");
        assert_eq!(backend.command, "omp");
        assert_eq!(backend.prompt_flag, None);
        assert_eq!(backend.output_format, OutputFormat::OmpStreamJson);
    }

    #[test]
    fn test_for_interactive_prompt_omp() {
        let backend = CliBackend::for_interactive_prompt("omp").expect("omp interactive");
        let (cmd, args, stdin, _temp) = backend.build_command("hi", false);

        assert_eq!(cmd, "omp");
        assert_eq!(args, vec!["--no-session", "hi"]);
        assert!(stdin.is_none());
        assert_eq!(backend.output_format, OutputFormat::Text);
    }

    #[test]
    fn test_from_config_omp_threads_args_and_override() {
        // Configured extra args appear exactly once (after the autonomous flags,
        // before the positional prompt). Command override retains OMP identity.
        let config = CliConfig {
            backend: "omp".to_string(),
            command: None,
            prompt_mode: "arg".to_string(),
            args: vec!["--model".to_string(), "claude-sonnet-4-5".to_string()],
            ..Default::default()
        };
        let backend = CliBackend::from_config(&config).unwrap();
        let (_cmd, args, _stdin, _temp) = backend.build_command("prompt", false);

        assert_eq!(backend.command, "omp");
        assert_eq!(backend.output_format, OutputFormat::OmpStreamJson);
        // Autonomous prefix is intact and in order.
        assert_eq!(
            &args[..5],
            &["-p", "--mode", "json", "--no-session", "--auto-approve"]
        );
        // Configured args appear exactly once.
        assert_eq!(
            args.iter().filter(|a| *a == "--model").count(),
            1,
            "--model must appear exactly once"
        );
        assert!(args.contains(&"claude-sonnet-4-5".to_string()));
        // Positional prompt is last.
        assert_eq!(args.last(), Some(&"prompt".to_string()));
    }

    #[test]
    fn test_from_config_omp_command_override_keeps_omp_identity() {
        // A custom binary path must not change the output format (OMP stays
        // OmpStreamJson and routes through the Pi-family processor).
        let config = CliConfig {
            backend: "omp".to_string(),
            command: Some("/usr/local/bin/omp-nightly".to_string()),
            ..Default::default()
        };
        let backend = CliBackend::from_config(&config).unwrap();
        assert_eq!(backend.command, "/usr/local/bin/omp-nightly");
        assert_eq!(backend.output_format, OutputFormat::OmpStreamJson);
    }

    #[test]
    fn test_omp_large_prompt_uses_temp_file_indirection() {
        // OMP inherits the >7000-char temp-file prompt indirection unchanged.
        let backend = CliBackend::omp();
        let large_prompt = "x".repeat(7001);
        let (cmd, args, _stdin, temp) = backend.build_command(&large_prompt, false);

        assert_eq!(cmd, "omp");
        assert!(temp.is_some());
        assert!(args.iter().any(|a| a.contains("Please read and execute")));
        // Autonomous flags remain before the temp-file instruction.
        assert_eq!(
            &args[..5],
            &["-p", "--mode", "json", "--no-session", "--auto-approve"]
        );
    }

    #[test]
    fn test_omp_interactive_mode_is_not_filtered_from_autonomous() {
        // `omp()` has no flags that `filter_args_for_interactive` strips, but the
        // dedicated `omp_interactive()` factory is the source of truth: building
        // `omp()` in interactive mode must never drop `--auto-approve`/`--mode json`
        // (they are autonomous-only and stay when present).
        let backend = CliBackend::omp();
        let (_, args_interactive, _, _) = backend.build_command("test prompt", true);
        assert!(
            args_interactive.contains(&"--auto-approve".to_string()),
            "autonomous omp flags must survive interactive build_command: {args_interactive:?}"
        );
        assert!(args_interactive.contains(&"--mode".to_string()));
    }

    #[test]
    fn test_custom_args_can_be_appended() {
        // Verify that custom args can be appended to backend args
        // This is used for `ralph run -b opencode -- --model="some-model"`
        let mut backend = CliBackend::opencode();

        // Append custom args
        let custom_args = vec!["--model=gpt-4".to_string(), "--temperature=0.7".to_string()];
        backend.args.extend(custom_args.clone());

        // Build command and verify custom args are included
        let (cmd, args, _, _) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "opencode");
        // Should have: original args + custom args + prompt
        assert!(args.contains(&"run".to_string())); // Original arg
        assert!(args.contains(&"--model=gpt-4".to_string())); // Custom arg
        assert!(args.contains(&"--temperature=0.7".to_string())); // Custom arg
        assert!(args.contains(&"test prompt".to_string())); // Prompt

        // Verify order: original args come before custom args
        let run_idx = args.iter().position(|a| a == "run").unwrap();
        let model_idx = args.iter().position(|a| a == "--model=gpt-4").unwrap();
        assert!(
            run_idx < model_idx,
            "Original args should come before custom args"
        );
    }

    // ─────────────────────────────────────────────────────────────────────────
    // Tests for Agent Teams backends
    // ─────────────────────────────────────────────────────────────────────────

    #[test]
    fn test_claude_interactive_teams_backend() {
        let backend = CliBackend::claude_interactive_teams();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "claude");
        assert_eq!(
            args,
            vec![
                "--dangerously-skip-permissions",
                "--setting-sources",
                "user,project,local",
                "--disallowedTools=TodoWrite",
                "test prompt"
            ]
        );
        assert!(stdin.is_none());
        assert_eq!(backend.output_format, OutputFormat::Text);
        assert_eq!(backend.prompt_flag, None);
        assert_eq!(
            backend.env_vars,
            vec![(
                "CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS".to_string(),
                "1".to_string()
            )]
        );
    }

    #[test]
    fn test_env_vars_default_empty() {
        // All non-teams constructors should have empty env_vars
        assert_eq!(CliBackend::claude().env_vars, [] as [(String, String); 0]);
        assert_eq!(
            CliBackend::claude_interactive().env_vars,
            [] as [(String, String); 0]
        );
        assert_eq!(CliBackend::kiro().env_vars, [] as [(String, String); 0]);
        assert_eq!(CliBackend::gemini().env_vars, [] as [(String, String); 0]);
        assert_eq!(CliBackend::codex().env_vars, [] as [(String, String); 0]);
        assert_eq!(CliBackend::forge().env_vars, [] as [(String, String); 0]);
        assert_eq!(CliBackend::amp().env_vars, [] as [(String, String); 0]);
        assert_eq!(CliBackend::copilot().env_vars, [] as [(String, String); 0]);
        assert_eq!(CliBackend::opencode().env_vars, [] as [(String, String); 0]);
        assert_eq!(CliBackend::pi().env_vars, [] as [(String, String); 0]);
        assert_eq!(CliBackend::roo().env_vars, [] as [(String, String); 0]);
        assert_eq!(CliBackend::omp().env_vars, [] as [(String, String); 0]);
    }

    #[test]
    fn test_all_claude_constructors_isolate_user_settings() {
        let claude = CliBackend::claude();
        let claude_interactive = CliBackend::claude_interactive();
        let claude_interactive_teams = CliBackend::claude_interactive_teams();
        let interactive_prompt = CliBackend::for_interactive_prompt("claude").unwrap();

        for backend in [
            &claude,
            &claude_interactive,
            &claude_interactive_teams,
            &interactive_prompt,
        ] {
            let mut setting_sources = backend
                .args
                .windows(2)
                .filter(|window| window[0] == "--setting-sources")
                .map(|window| window[1].as_str());

            assert_eq!(setting_sources.next(), Some("user,project,local"));
            assert_eq!(setting_sources.next(), None);
        }
    }

    // ─────────────────────────────────────────────────────────────────────────
    // Tests for Roo backend
    // ─────────────────────────────────────────────────────────────────────────

    #[test]
    fn test_roo_backend() {
        let backend = CliBackend::roo();
        let (cmd, args, stdin, temp) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "roo");
        // Should use --prompt-file with temp file, not positional arg
        assert!(
            temp.is_some(),
            "roo should always use temp file for prompts"
        );
        assert!(
            args.contains(&"--print".to_string()),
            "roo headless should have --print"
        );
        assert!(
            args.contains(&"--ephemeral".to_string()),
            "roo headless should have --ephemeral"
        );
        assert!(
            args.contains(&"--prompt-file".to_string()),
            "roo should use --prompt-file"
        );
        assert!(stdin.is_none());
        assert_eq!(backend.output_format, OutputFormat::Text);
    }

    #[test]
    fn test_roo_interactive() {
        let backend = CliBackend::roo_interactive();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "roo");
        // Interactive mode: no --print, no --ephemeral, positional prompt
        assert_eq!(args, vec!["test prompt"]);
        assert!(stdin.is_none());
        assert_eq!(backend.output_format, OutputFormat::Text);
        assert_eq!(backend.prompt_flag, None);
    }

    #[test]
    fn test_from_name_roo() {
        let backend = CliBackend::from_name("roo").unwrap();
        assert_eq!(backend.command, "roo");
        assert_eq!(backend.prompt_flag, None);
        assert_eq!(backend.output_format, OutputFormat::Text);
    }

    #[test]
    fn test_from_config_roo() {
        let config = CliConfig {
            backend: "roo".to_string(),
            command: None,
            prompt_mode: "arg".to_string(),
            ..Default::default()
        };
        let backend = CliBackend::from_config(&config).unwrap();

        assert_eq!(backend.command, "roo");
        assert_eq!(backend.output_format, OutputFormat::Text);
        assert!(backend.args.contains(&"--print".to_string()));
        assert!(backend.args.contains(&"--ephemeral".to_string()));
    }

    #[test]
    fn test_from_config_roo_with_args() {
        let config = CliConfig {
            backend: "roo".to_string(),
            command: None,
            prompt_mode: "arg".to_string(),
            args: vec![
                "--provider".to_string(),
                "bedrock".to_string(),
                "--model".to_string(),
                "anthropic.claude-sonnet-4-6".to_string(),
            ],
            ..Default::default()
        };
        let backend = CliBackend::from_config(&config).unwrap();
        let (_cmd, args, _stdin, _temp) = backend.build_command("test prompt", false);

        assert_eq!(backend.command, "roo");
        // Should have default args + extra args + --prompt-file
        assert!(args.contains(&"--print".to_string()));
        assert!(args.contains(&"--ephemeral".to_string()));
        assert!(args.contains(&"--provider".to_string()));
        assert!(args.contains(&"bedrock".to_string()));
        assert!(args.contains(&"--model".to_string()));
        assert!(args.contains(&"anthropic.claude-sonnet-4-6".to_string()));
        assert!(args.contains(&"--prompt-file".to_string()));
    }

    #[test]
    fn test_for_interactive_prompt_roo() {
        let backend = CliBackend::for_interactive_prompt("roo").unwrap();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", false);

        assert_eq!(cmd, "roo");
        // Interactive: no --print, no --ephemeral, positional prompt
        assert_eq!(args, vec!["test prompt"]);
        assert!(stdin.is_none());
        assert_eq!(backend.output_format, OutputFormat::Text);
    }

    #[test]
    fn test_roo_interactive_mode_removes_print() {
        let backend = CliBackend::roo();
        let (cmd, args, stdin, _temp) = backend.build_command("test prompt", true);

        assert_eq!(cmd, "roo");
        // In interactive mode, --print and --ephemeral should be removed
        assert!(
            !args.contains(&"--print".to_string()),
            "interactive mode should remove --print"
        );
        assert!(
            !args.contains(&"--ephemeral".to_string()),
            "interactive mode should remove --ephemeral"
        );
        assert!(stdin.is_none());
    }

    #[test]
    fn test_roo_uses_prompt_file() {
        let backend = CliBackend::roo();
        // Test with small prompt
        let (_, args_small, _, temp_small) = backend.build_command("small prompt", false);
        assert!(
            temp_small.is_some(),
            "even small prompts should use temp file"
        );
        assert!(
            args_small.contains(&"--prompt-file".to_string()),
            "should use --prompt-file"
        );

        // Test with large prompt
        let large_prompt = "x".repeat(10000);
        let (_, args_large, _, temp_large) = backend.build_command(&large_prompt, false);
        assert!(temp_large.is_some(), "large prompts should use temp file");
        assert!(
            args_large.contains(&"--prompt-file".to_string()),
            "should use --prompt-file for large prompts"
        );
    }

    #[test]
    fn test_roo_prompt_file_content() {
        use std::io::{Read, Seek};
        let backend = CliBackend::roo();
        let prompt = "This is a test prompt for roo";
        let (_, _, _, temp) = backend.build_command(prompt, false);

        let mut temp_file = temp.expect("should have temp file");
        let mut content = String::new();
        temp_file
            .as_file_mut()
            .seek(std::io::SeekFrom::Start(0))
            .unwrap();
        temp_file
            .as_file_mut()
            .read_to_string(&mut content)
            .unwrap();
        assert_eq!(content, prompt);
    }

    /// The value following `flag` in `args`, if present.
    fn flag_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .map(String::as_str)
    }

    #[test]
    fn test_apply_model_uses_each_backends_flag() {
        for (name, flag) in [
            ("claude", "--model"),
            ("codex", "-m"),
            ("kiro", "--model"),
            ("kiro-acp", "--model"),
        ] {
            let mut backend = CliBackend::from_name(name).unwrap();
            assert!(backend.apply_model("claude-fable-5-2"), "{name}");
            assert_eq!(
                flag_value(&backend.args, flag),
                Some("claude-fable-5-2"),
                "{name}: {:?}",
                backend.args
            );
            // The model is passed once, through that one flag.
            assert_eq!(
                backend
                    .args
                    .iter()
                    .filter(|a| *a == "claude-fable-5-2")
                    .count(),
                1,
                "{name}: {:?}",
                backend.args
            );
            let (_, built, _, _) = backend.build_command("prompt", false);
            assert_eq!(flag_value(&built, flag), Some("claude-fable-5-2"), "{name}");
        }
    }

    #[test]
    fn test_apply_model_honors_command_path_override() {
        let config = CliConfig {
            backend: "claude".to_string(),
            command: Some("/opt/tools/claude".to_string()),
            ..CliConfig::default()
        };
        let mut backend = CliBackend::from_config(&config).unwrap();
        assert!(backend.apply_model("claude-opus-5-5"));
        assert_eq!(
            flag_value(&backend.args, "--model"),
            Some("claude-opus-5-5")
        );
    }

    #[test]
    fn test_apply_model_explicit_flag_in_args_wins() {
        for (name, explicit) in [
            ("claude", vec!["--model", "X"]),
            ("claude", vec!["--model=X"]),
            ("codex", vec!["-m", "X"]),
            ("codex", vec!["--model", "X"]),
            ("kiro", vec!["--model", "X"]),
        ] {
            let explicit: Vec<String> = explicit.into_iter().map(String::from).collect();
            let mut backend = CliBackend::from_name_with_args(name, &explicit).unwrap();
            let before = backend.args.clone();
            assert!(backend.apply_model("Y"), "{name} {explicit:?}");
            assert_eq!(backend.args, before, "{name} {explicit:?}");
            assert!(!backend.args.iter().any(|a| a.contains('Y')));
        }
    }

    #[test]
    fn test_apply_model_ignored_by_backends_without_model_flag() {
        for name in [
            "gemini", "amp", "copilot", "opencode", "pi", "roo", "omp", "forge",
        ] {
            let mut backend = CliBackend::from_name(name).unwrap();
            let before = backend.args.clone();
            assert!(!backend.apply_model("claude-fable-5-2"), "{name}");
            assert_eq!(backend.args, before, "{name}");
        }
        let mut custom = CliBackend::from_hat_backend(&HatBackend::Custom {
            command: "my-agent".to_string(),
            args: vec!["--fast".to_string()],
        })
        .unwrap();
        assert!(!custom.apply_model("claude-fable-5-2"));
        assert_eq!(custom.args, vec!["--fast".to_string()]);
    }
}
