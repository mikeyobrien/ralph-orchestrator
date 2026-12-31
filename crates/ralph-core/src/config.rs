//! Configuration types for the Ralph Orchestrator.
//!
//! This module supports both v1.x flat configuration format and v2.0 nested format.
//! Users can switch from Python v1.x to Rust v2.0 with zero config changes.

pub use crate::prompt_fragments::FragmentConfig;
use crate::prompt_fragments::{ArgsModel, COORDINATOR_FRAGMENT_TARGET, model_in_args};
use ralph_proto::Topic;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tracing::debug;

/// Scratchpad configuration with enabled flag and path.
///
/// Supports both plain string (legacy) and structured object in YAML:
/// ```yaml
/// # Legacy (plain string) — treated as { enabled: true, path: "..." }
/// core:
///   scratchpad: ".ralph/agent/scratchpad.md"
///
/// # Structured object
/// core:
///   scratchpad:
///     enabled: true
///     path: .ralph/agent/scratchpad.md
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScratchpadConfig {
    pub enabled: bool,

    pub path: String,
}

impl Default for ScratchpadConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            path: ".ralph/agent/scratchpad.md".to_string(),
        }
    }
}

impl ScratchpadConfig {
    /// Resolves the effective scratchpad config for a hat run.
    ///
    /// Resolution order: hat override → global core config → defaults.
    pub fn resolve(
        hat_config: Option<&ScratchpadConfig>,
        global: &ScratchpadConfig,
    ) -> ScratchpadConfig {
        hat_config.unwrap_or(global).clone()
    }
}

/// Custom deserializer that accepts both a plain string and a structured object.
///
/// - Plain string → `ScratchpadConfig { enabled: true, path: <string> }`
/// - Map → normal `ScratchpadConfig` deserialization
fn deserialize_scratchpad_config<'de, D>(deserializer: D) -> Result<ScratchpadConfig, D::Error>
where
    D: Deserializer<'de>,
{
    use serde::de;

    struct ScratchpadConfigVisitor;

    impl<'de> de::Visitor<'de> for ScratchpadConfigVisitor {
        type Value = ScratchpadConfig;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("a string or a scratchpad config object")
        }

        fn visit_str<E: de::Error>(self, value: &str) -> Result<ScratchpadConfig, E> {
            Ok(ScratchpadConfig {
                enabled: true,
                path: value.to_string(),
            })
        }

        fn visit_map<M: de::MapAccess<'de>>(self, map: M) -> Result<ScratchpadConfig, M::Error> {
            Deserialize::deserialize(de::value::MapAccessDeserializer::new(map))
        }
    }

    deserializer.deserialize_any(ScratchpadConfigVisitor)
}

/// Custom deserializer for optional scratchpad config on hats.
///
/// Handles: absent (None), plain string, or structured object.
fn deserialize_optional_scratchpad_config<'de, D>(
    deserializer: D,
) -> Result<Option<ScratchpadConfig>, D::Error>
where
    D: Deserializer<'de>,
{
    use serde::de;

    struct OptionalScratchpadConfigVisitor;

    impl<'de> de::Visitor<'de> for OptionalScratchpadConfigVisitor {
        type Value = Option<ScratchpadConfig>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("null, a string, or a scratchpad config object")
        }

        fn visit_none<E: de::Error>(self) -> Result<Option<ScratchpadConfig>, E> {
            Ok(None)
        }

        fn visit_unit<E: de::Error>(self) -> Result<Option<ScratchpadConfig>, E> {
            Ok(None)
        }

        fn visit_str<E: de::Error>(self, value: &str) -> Result<Option<ScratchpadConfig>, E> {
            Ok(Some(ScratchpadConfig {
                enabled: true,
                path: value.to_string(),
            }))
        }

        fn visit_map<M: de::MapAccess<'de>>(
            self,
            map: M,
        ) -> Result<Option<ScratchpadConfig>, M::Error> {
            let config: ScratchpadConfig =
                Deserialize::deserialize(de::value::MapAccessDeserializer::new(map))?;
            Ok(Some(config))
        }
    }

    deserializer.deserialize_any(OptionalScratchpadConfigVisitor)
}

/// Top-level configuration for Ralph Orchestrator.
///
/// Supports both v1.x flat format and v2.0 nested format:
/// - v1: `agent: claude`, `max_iterations: 100`
/// - v2: `cli: { backend: claude }`, `event_loop: { max_iterations: 100 }`
#[derive(Debug, Clone, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)] // Configuration struct with multiple feature flags
#[serde(default)]
pub struct RalphConfig {
    /// Event loop configuration (v2 nested style).
    pub event_loop: EventLoopConfig,

    /// CLI backend configuration (v2 nested style).
    pub cli: CliConfig,

    /// Core paths and settings shared across all hats.
    pub core: CoreConfig,

    /// Custom hat definitions (optional).
    /// If empty, default planner and builder hats are used.
    pub hats: HashMap<String, HatConfig>,

    /// Event metadata definitions (optional).
    /// Defines what each event topic means, enabling auto-derived instructions.
    /// If a hat uses custom events, define them here for proper behavior injection.
    pub events: HashMap<String, EventMetadata>,

    /// High-level `factory:` sugar expanded deterministically into `event_loop`,
    /// `core`, `hooks`, `gates`, and `hats`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub factory: Option<crate::factory_sugar::FactorySugarConfig>,

    /// Set once `factory:` sugar has been expanded so re-loading a serialized
    /// config does not reapply defaults or duplicate guardrails.
    #[serde(
        default,
        rename = "_factory_applied",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub factory_applied: bool,

    /// Event gates: evidence an event must carry before it is routed.
    pub gates: Vec<GateConfig>,

    /// Model-specific instruction fragments, appended to the instructions of
    /// each targeted hat whose effective model matches (see [`FragmentConfig`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fragments: Vec<FragmentConfig>,

    /// Set by `normalize()` once fragment text is in the hats' instructions.
    /// Serialized so a resolved config written out and loaded again (the bot
    /// daemon does this) does not append the fragments a second time.
    #[serde(
        default,
        rename = "_fragments_applied",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub fragments_applied: bool,

    // ─────────────────────────────────────────────────────────────────────────
    // V1 COMPATIBILITY FIELDS (flat format)
    // These map to nested v2 fields for backwards compatibility.
    // ─────────────────────────────────────────────────────────────────────────
    /// V1 field: Backend CLI (maps to cli.backend).
    /// Values include "auto", "claude", "kiro", "kiro-acp", "gemini",
    /// "codex", "forge", "amp", "copilot", "opencode", "pi", "roo", or "custom".
    pub agent: Option<String>,

    /// V1 field: Fallback order for auto-detection.
    pub agent_priority: Vec<String>,

    /// V1 field: Path to prompt file (maps to `event_loop.prompt_file`).
    pub prompt_file: Option<String>,

    /// V1 field: Completion detection string (maps to event_loop.completion_promise).
    pub completion_promise: Option<String>,

    /// V1 field: Maximum loop iterations (maps to event_loop.max_iterations).
    pub max_iterations: Option<u32>,

    /// V1 field: Maximum runtime in seconds (maps to event_loop.max_runtime_seconds).
    pub max_runtime: Option<u64>,

    /// V1 field: Maximum cost in USD (maps to event_loop.max_cost_usd).
    pub max_cost: Option<f64>,

    // ─────────────────────────────────────────────────────────────────────────
    // FEATURE FLAGS
    // ─────────────────────────────────────────────────────────────────────────
    /// Enable verbose output.
    pub verbose: bool,

    /// Archive prompts after completion (DEFERRED: warn if enabled).
    pub archive_prompts: bool,

    /// Enable metrics collection (DEFERRED: warn if enabled).
    pub enable_metrics: bool,

    // ─────────────────────────────────────────────────────────────────────────
    // DROPPED FIELDS (accepted but ignored with warning)
    // ─────────────────────────────────────────────────────────────────────────
    /// V1 field: Token limits (DROPPED: controlled by CLI tool).
    pub max_tokens: Option<u32>,

    /// V1 field: Retry delay (DROPPED: handled differently in v2).
    pub retry_delay: Option<u32>,

    /// V1 adapter settings (partially supported).
    pub adapters: AdaptersConfig,

    // ─────────────────────────────────────────────────────────────────────────
    // WARNING CONTROL
    // ─────────────────────────────────────────────────────────────────────────
    /// Suppress all warnings (for CI environments).
    #[serde(rename = "_suppress_warnings")]
    pub suppress_warnings: bool,

    /// TUI configuration.
    pub tui: TuiConfig,

    /// Memories configuration for persistent learning across sessions.
    pub memories: MemoriesConfig,

    /// Tasks configuration for runtime work tracking.
    pub tasks: TasksConfig,

    /// Lifecycle hooks configuration.
    pub hooks: HooksConfig,

    /// Skills configuration for the skill discovery and injection system.
    pub skills: SkillsConfig,

    /// Feature flags for optional capabilities.
    pub features: FeaturesConfig,

    /// Git behavior on successful loop completion.
    pub landing: LandingSettings,

    /// RObot (Ralph-Orchestrator bot) configuration for Telegram-based interaction.
    #[serde(rename = "RObot")]
    pub robot: RobotConfig,
}

#[allow(clippy::derivable_impls)] // Cannot derive due to serde default functions
impl Default for RalphConfig {
    fn default() -> Self {
        Self {
            event_loop: EventLoopConfig::default(),
            cli: CliConfig::default(),
            core: CoreConfig::default(),
            hats: HashMap::new(),
            events: HashMap::new(),
            factory: None,
            factory_applied: false,
            gates: Vec::new(),
            fragments: Vec::new(),
            fragments_applied: false,
            // V1 compatibility fields
            agent: None,
            agent_priority: vec![],
            prompt_file: None,
            completion_promise: None,
            max_iterations: None,
            max_runtime: None,
            max_cost: None,
            // Feature flags
            verbose: false,
            archive_prompts: false,
            enable_metrics: false,
            // Dropped fields
            max_tokens: None,
            retry_delay: None,
            adapters: AdaptersConfig::default(),
            // Warning control
            suppress_warnings: false,
            // TUI
            tui: TuiConfig::default(),
            // Memories
            memories: MemoriesConfig::default(),
            // Tasks
            tasks: TasksConfig::default(),
            // Hooks
            hooks: HooksConfig::default(),
            // Skills
            skills: SkillsConfig::default(),
            // Features
            features: FeaturesConfig::default(),
            landing: LandingSettings::default(),
            // RObot (Ralph-Orchestrator bot)
            robot: RobotConfig::default(),
        }
    }
}

/// User-configurable behavior for loop landing.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LandingSettings {
    /// Stage and commit changes when the loop completes.
    pub auto_commit: bool,
}

impl Default for LandingSettings {
    fn default() -> Self {
        Self { auto_commit: true }
    }
}

/// Per-backend adapter settings: a shared default plus named overrides.
///
/// Replaces the historic typed vendor fields (`claude`/`gemini`/`kiro`/…), which
/// silently dropped settings for any backend without a field — Pi, Roo, Copilot,
/// and OpenCode inherited `claude` via a catch-all — and could not accommodate a
/// new backend without a schema change. The flattened `overrides` map keeps the
/// natural YAML shape (`adapters.claude: …`, `adapters.pi: …`) while accepting
/// every catalogued backend name. Validation rejects override keys that are
/// neither a catalogued backend nor the `custom` selector.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AdaptersConfig {
    /// Settings applied to every backend without an explicit override.
    #[serde(default)]
    pub default: AdapterSettings,

    /// Per-backend overrides keyed by backend selector (e.g. `claude`, `pi`).
    #[serde(flatten)]
    pub overrides: HashMap<String, AdapterSettings>,
}

/// Per-adapter settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AdapterSettings {
    /// CLI execution inactivity timeout in seconds.
    pub timeout: u64,

    /// Include in auto-detection.
    pub enabled: bool,

    /// Tool permissions (DROPPED: CLI tool manages its own permissions).
    pub tool_permissions: Option<Vec<String>>,
}

impl Default for AdapterSettings {
    fn default() -> Self {
        Self {
            timeout: 300, // 5 minutes
            enabled: true,
            tool_permissions: None,
        }
    }
}

impl RalphConfig {
    /// Loads configuration from a YAML file.
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let path_ref = path.as_ref();
        debug!(path = %path_ref.display(), "Loading configuration from file");
        let content = std::fs::read_to_string(path_ref)?;
        Self::parse_yaml(&content)
    }

    /// Parses configuration from a YAML string.
    pub fn parse_yaml(content: &str) -> Result<Self, ConfigError> {
        // Pre-flight check for deprecated/invalid keys to improve UX.
        let mut value: serde_yaml::Value = serde_yaml::from_str(content)?;
        if let Some(map) = value.as_mapping()
            && map.contains_key(serde_yaml::Value::String("project".to_string()))
        {
            return Err(ConfigError::DeprecatedProjectKey);
        }

        validate_hooks_phase_event_keys(&value)?;
        crate::factory_sugar::expand_factory_yaml_value(&mut value)?;

        let config: Self = serde_yaml::from_value(value)?;
        debug!(
            backend = %config.cli.backend,
            has_v1_fields = config.agent.is_some(),
            custom_hats = config.hats.len(),
            "Configuration loaded"
        );
        Ok(config)
    }

    /// Normalizes v1 flat fields into v2 nested structure.
    ///
    /// V1 flat fields take precedence over v2 nested fields when both are present.
    /// This allows users to use either format or mix them.
    pub fn normalize(&mut self) {
        if self.factory.is_some() && !self.factory_applied {
            crate::factory_sugar::apply_factory_sugar_to_config(self);
        }

        let mut normalized_count = 0;

        // Map v1 `agent` to v2 `cli.backend`
        if let Some(ref agent) = self.agent {
            debug!(from = "agent", to = "cli.backend", value = %agent, "Normalizing v1 field");
            self.cli.backend = agent.clone();
            normalized_count += 1;
        }

        // Map v1 `prompt_file` to v2 `event_loop.prompt_file`
        if let Some(ref pf) = self.prompt_file {
            debug!(from = "prompt_file", to = "event_loop.prompt_file", value = %pf, "Normalizing v1 field");
            self.event_loop.prompt_file = pf.clone();
            normalized_count += 1;
        }

        // Map v1 `completion_promise` to v2 `event_loop.completion_promise`
        if let Some(ref cp) = self.completion_promise {
            debug!(
                from = "completion_promise",
                to = "event_loop.completion_promise",
                "Normalizing v1 field"
            );
            self.event_loop.completion_promise = cp.clone();
            normalized_count += 1;
        }

        // Map v1 `max_iterations` to v2 `event_loop.max_iterations`
        if let Some(mi) = self.max_iterations {
            debug!(
                from = "max_iterations",
                to = "event_loop.max_iterations",
                value = mi,
                "Normalizing v1 field"
            );
            self.event_loop.max_iterations = mi;
            normalized_count += 1;
        }

        // Map v1 `max_runtime` to v2 `event_loop.max_runtime_seconds`
        if let Some(mr) = self.max_runtime {
            debug!(
                from = "max_runtime",
                to = "event_loop.max_runtime_seconds",
                value = mr,
                "Normalizing v1 field"
            );
            self.event_loop.max_runtime_seconds = mr;
            normalized_count += 1;
        }

        // Map v1 `max_cost` to v2 `event_loop.max_cost_usd`
        if self.max_cost.is_some() {
            debug!(
                from = "max_cost",
                to = "event_loop.max_cost_usd",
                "Normalizing v1 field"
            );
            self.event_loop.max_cost_usd = self.max_cost;
            normalized_count += 1;
        }

        // Merge extra_instructions into instructions for each hat. Script hats
        // keep theirs, so validation rejects the field the user actually set.
        for (hat_id, hat) in &mut self.hats {
            if !hat.extra_instructions.is_empty() && !hat.is_script() {
                for fragment in hat.extra_instructions.drain(..) {
                    if !hat.instructions.ends_with('\n') {
                        hat.instructions.push('\n');
                    }
                    hat.instructions.push_str(&fragment);
                }
                debug!(hat = %hat_id, "Merged extra_instructions into hat instructions");
                normalized_count += 1;
            }
        }

        self.apply_fragments();

        if normalized_count > 0 {
            debug!(
                fields_normalized = normalized_count,
                "V1 to V2 config normalization complete"
            );
        }
    }

    /// Appends each matching fragment's text to its hat's instructions, after
    /// `extra_instructions`, in config order. Runs once per config: a config
    /// that was resolved, serialized, and loaded again is left alone.
    fn apply_fragments(&mut self) {
        if self.fragments.is_empty() || self.fragments_applied {
            return;
        }
        let mut hat_ids: Vec<String> = self.hats.keys().cloned().collect();
        hat_ids.sort();
        for hat_id in hat_ids {
            let indices = self.fragment_indices_for_hat(&hat_id);
            if indices.is_empty() {
                continue;
            }
            let texts: Vec<String> = indices
                .iter()
                .map(|&i| self.fragments[i].text.clone())
                .collect();
            let Some(hat) = self.hats.get_mut(&hat_id) else {
                continue;
            };
            for text in texts {
                if !hat.instructions.is_empty() && !hat.instructions.ends_with('\n') {
                    hat.instructions.push('\n');
                }
                hat.instructions.push_str(&text);
            }
            debug!(hat = %hat_id, fragments = ?indices, "Applied model-specific fragments");
        }
        self.fragments_applied = true;
    }

    /// The model a hat runs on, as far as config can tell; `None` for a
    /// script hat, an unknown hat, or a hat with no model anywhere.
    ///
    /// Mirrors how the loop runner builds the command line: a model flag
    /// (`--model <id>`, `--model=<id>`, `-m <id>`) already in the hat's
    /// backend args wins, because the runner then leaves `model:` off; else
    /// `hat.model`, else `cli.model`. The args are the hat backend's own
    /// `args` (or `cli.args` when the hat uses the global backend), then
    /// `backend_args`. A model flag with no value leaves the model unknown.
    pub fn hat_model(&self, hat_id: &str) -> Option<&str> {
        let hat = self.hats.get(hat_id)?;
        if hat.is_script() {
            return None;
        }
        let base_args = hat
            .backend
            .as_ref()
            .map_or(self.cli.args.as_slice(), HatBackend::args);
        let hat_args = hat.backend_args.as_deref().unwrap_or_default();
        let pinned = match model_in_args(base_args) {
            ArgsModel::Absent => model_in_args(hat_args),
            found => found,
        };
        match pinned {
            ArgsModel::Pinned(model) => Some(model),
            ArgsModel::Dangling => None,
            ArgsModel::Absent => hat.model.as_deref().or(self.cli.model.as_deref()),
        }
    }

    /// The model the coordinator (hatless) prompt runs on: a model flag in
    /// `cli.args`, else `cli.model`.
    pub fn coordinator_model(&self) -> Option<&str> {
        match model_in_args(&self.cli.args) {
            ArgsModel::Pinned(model) => Some(model),
            ArgsModel::Dangling => None,
            ArgsModel::Absent => self.cli.model.as_deref(),
        }
    }

    /// Indices into `fragments` that apply to a hat, in config order.
    /// Empty for script hats and hats with no known model.
    pub fn fragment_indices_for_hat(&self, hat_id: &str) -> Vec<usize> {
        self.matching_fragments(hat_id, self.hat_model(hat_id))
    }

    /// Indices into `fragments` that apply to the coordinator prompt.
    pub fn coordinator_fragment_indices(&self) -> Vec<usize> {
        self.matching_fragments(COORDINATOR_FRAGMENT_TARGET, self.coordinator_model())
    }

    /// Text of the fragments that apply to the coordinator prompt, in config order.
    pub fn coordinator_fragments(&self) -> Vec<&str> {
        self.coordinator_fragment_indices()
            .into_iter()
            .map(|i| self.fragments[i].text.as_str())
            .collect()
    }

    fn matching_fragments(&self, target: &str, model: Option<&str>) -> Vec<usize> {
        let Some(model) = model else {
            return Vec::new();
        };
        self.fragments
            .iter()
            .enumerate()
            .filter(|(_, f)| f.targets(target) && f.matches_model(model))
            .map(|(i, _)| i)
            .collect()
    }

    /// Fragment checks: every fragment can apply as written, `ralph` is not
    /// ambiguous with a hat of that name, and no fragment names a script hat.
    fn validate_fragments(&self) -> Result<(), ConfigError> {
        for (index, fragment) in self.fragments.iter().enumerate() {
            if let Some(reason) = fragment.defect() {
                return Err(ConfigError::InvalidFragment { index, reason });
            }
            let Some(targets) = &fragment.hats else {
                continue;
            };
            for hat_id in targets {
                if hat_id == COORDINATOR_FRAGMENT_TARGET
                    && self.hats.contains_key(COORDINATOR_FRAGMENT_TARGET)
                {
                    return Err(ConfigError::InvalidFragment {
                        index,
                        reason: format!(
                            "'hats' names '{COORDINATOR_FRAGMENT_TARGET}', which targets the coordinator prompt, but a hat is also named '{COORDINATOR_FRAGMENT_TARGET}'; rename that hat"
                        ),
                    });
                }
                if self.hats.get(hat_id).is_some_and(HatConfig::is_script) {
                    return Err(ConfigError::ScriptHatInFragment {
                        hat: hat_id.clone(),
                        index,
                    });
                }
            }
        }
        Ok(())
    }

    /// Validates the configuration and returns warnings.
    ///
    /// This method checks for:
    /// - Deferred features that are enabled (archive_prompts, enable_metrics)
    /// - Dropped fields that are present (max_tokens, retry_delay, tool_permissions)
    /// - Ambiguous trigger routing across custom hats
    /// - Mutual exclusivity of prompt and prompt_file
    ///
    /// Returns a list of warnings that should be displayed to the user.
    pub fn validate(&self) -> Result<Vec<ConfigWarning>, ConfigError> {
        let mut warnings = Vec::new();

        // Correctness checks below run unconditionally — `_suppress_warnings` only
        // hides *warnings*, never backend/routing/safety errors.

        // Global backend selector must be `auto`, `custom`, or a catalogued name.
        let global_backend = self.cli.backend.as_str();
        if global_backend != "auto"
            && global_backend != "custom"
            && !crate::backend::is_named(global_backend)
        {
            return Err(ConfigError::UnknownGlobalBackend {
                backend: global_backend.to_string(),
                valid_names: valid_global_backend_names(),
            });
        }

        // Check for mutual exclusivity of prompt and prompt_file in config
        // Only error if both are explicitly set (not defaults)
        if self.event_loop.prompt.is_some()
            && !self.event_loop.prompt_file.is_empty()
            && self.event_loop.prompt_file != default_prompt_file()
        {
            return Err(ConfigError::MutuallyExclusive {
                field1: "event_loop.prompt".to_string(),
                field2: "event_loop.prompt_file".to_string(),
            });
        }
        if self.event_loop.completion_promise.trim().is_empty() {
            return Err(ConfigError::InvalidCompletionPromise);
        }

        // `custom` selector requires a command; named backends honor an override.
        if self.cli.backend == "custom" && self.cli.command.as_ref().is_none_or(String::is_empty) {
            return Err(ConfigError::CustomBackendRequiresCommand);
        }

        if let Some(factory_cfg) = &self.factory {
            crate::factory_sugar::validate_factory_sugar(factory_cfg)?;
        }

        // `agent_priority` entries must be catalogued (detectable) backends.
        for entry in &self.agent_priority {
            if !crate::backend::is_named(entry) {
                return Err(ConfigError::UnknownPriorityEntry {
                    entry: entry.clone(),
                    valid_names: valid_priority_names(),
                });
            }
        }

        // Adapter override keys must be a catalogued backend or `custom` (`auto` is
        // a detection selector, not an override target).
        for key in self.adapters.overrides.keys() {
            if key != "custom" && !crate::backend::is_named(key) {
                return Err(ConfigError::UnknownAdapterOverride {
                    key: key.clone(),
                    valid_names: valid_override_names(),
                });
            }
        }

        // Warnings are collected only when not suppressed; correctness checks above
        // and below always run regardless of `_suppress_warnings`.
        if !self.suppress_warnings {
            // Check for deferred features
            if self.archive_prompts {
                warnings.push(ConfigWarning::DeferredFeature {
                    field: "archive_prompts".to_string(),
                    message: "Feature not yet available in v2".to_string(),
                });
            }

            if self.enable_metrics {
                warnings.push(ConfigWarning::DeferredFeature {
                    field: "enable_metrics".to_string(),
                    message: "Feature not yet available in v2".to_string(),
                });
            }

            // Check for dropped fields
            if self.max_tokens.is_some() {
                warnings.push(ConfigWarning::DroppedField {
                    field: "max_tokens".to_string(),
                    reason: "Token limits are controlled by the CLI tool".to_string(),
                });
            }

            if self.retry_delay.is_some() {
                warnings.push(ConfigWarning::DroppedField {
                    field: "retry_delay".to_string(),
                    reason: "Retry logic handled differently in v2".to_string(),
                });
            }

            if let Some(threshold) = self.event_loop.mutation_score_warn_threshold
                && !(0.0..=100.0).contains(&threshold)
            {
                warnings.push(ConfigWarning::InvalidValue {
                    field: "event_loop.mutation_score_warn_threshold".to_string(),
                    message: "Value must be between 0 and 100".to_string(),
                });
            }

            // Check adapter tool_permissions (dropped field) on the default settings
            // and every named override.
            if self.adapters.default.tool_permissions.is_some()
                || self
                    .adapters
                    .overrides
                    .values()
                    .any(|settings| settings.tool_permissions.is_some())
            {
                warnings.push(ConfigWarning::DroppedField {
                    field: "adapters.*.tool_permissions".to_string(),
                    reason: "CLI tool manages its own permissions".to_string(),
                });
            }

            // One-time migration notice: Pi, Roo, Copilot, and OpenCode previously
            // inherited `adapters.claude` via a catch-all; they now resolve to
            // `adapters.default` unless given their own override. Per the design
            // trigger, warn only when `adapters.claude` is set and none of those
            // inheritors has its own override.
            if self.adapters.overrides.contains_key("claude") {
                const INHERITORS: &[&str] = &["pi", "roo", "copilot", "opencode"];
                let affected: Vec<&str> = INHERITORS
                    .iter()
                    .copied()
                    .filter(|name| !self.adapters.overrides.contains_key(*name))
                    .collect();
                if affected.len() == INHERITORS.len() {
                    warnings.push(ConfigWarning::ClaudeFallbackMigration {
                        backends: affected.iter().map(|s| s.to_string()).collect(),
                        default_timeout_secs: self.adapters.default.timeout,
                    });
                }
            }
        }

        // Validate RObot config
        self.robot.validate()?;

        // Validate hooks config semantics (v1 guardrails)
        self.validate_hooks()?;

        // Check for required description field on all hats
        for (hat_id, hat_config) in &self.hats {
            if hat_config
                .description
                .as_ref()
                .is_none_or(|d| d.trim().is_empty())
            {
                return Err(ConfigError::MissingDescription {
                    hat: hat_id.clone(),
                });
            }
        }

        // Validate Tier 1 global swarm cap
        let swarm = &self.event_loop.swarm;
        if swarm.max_parallel_workers == 0 {
            return Err(ConfigError::InvalidSwarmConfig {
                field: "event_loop.swarm.max_parallel_workers".to_string(),
                message: "must be >= 1".to_string(),
            });
        }
        if swarm.max_tokens == Some(0) {
            return Err(ConfigError::InvalidSwarmConfig {
                field: "event_loop.swarm.max_tokens".to_string(),
                message: "must be >= 1 when set".to_string(),
            });
        }
        let max_hat_concurrency = self.hats.values().map(|h| h.concurrency).max().unwrap_or(1);
        let effective_global_cap = swarm.effective_max_parallel_workers(max_hat_concurrency);

        // Check wave / swarm config validity
        for (hat_id, hat_config) in &self.hats {
            if hat_config.concurrency == 0 {
                return Err(ConfigError::InvalidConcurrency {
                    hat: hat_id.clone(),
                    value: 0,
                });
            }
            if hat_config.aggregate.is_some() && hat_config.concurrency > 1 {
                return Err(ConfigError::AggregateOnConcurrentHat {
                    hat: hat_id.clone(),
                });
            }
            if hat_config.max_in_flight == Some(0) {
                return Err(ConfigError::InvalidSwarmConfig {
                    field: format!("hats.{hat_id}.max_in_flight"),
                    message: "must be >= 1 when set".to_string(),
                });
            }
            if hat_config.token_budget == Some(0) {
                return Err(ConfigError::InvalidSwarmConfig {
                    field: format!("hats.{hat_id}.token_budget"),
                    message: "must be >= 1 when set".to_string(),
                });
            }
            if hat_config.wall_budget_secs == Some(0) {
                return Err(ConfigError::InvalidSwarmConfig {
                    field: format!("hats.{hat_id}.wall_budget_secs"),
                    message: "must be >= 1 when set".to_string(),
                });
            }
            if swarm.max_parallel_workers_is_explicit()
                && hat_config.concurrency > swarm.max_parallel_workers
            {
                return Err(ConfigError::InvalidSwarmConfig {
                    field: format!("hats.{hat_id}.concurrency"),
                    message: format!(
                        "({}) exceeds event_loop.swarm.max_parallel_workers ({})",
                        hat_config.concurrency, swarm.max_parallel_workers
                    ),
                });
            }
            if let Some(scale) = &hat_config.scale {
                if scale.min == 0 || scale.min > scale.max || scale.max > hat_config.concurrency {
                    return Err(ConfigError::InvalidSwarmConfig {
                        field: format!("hats.{hat_id}.scale"),
                        message: format!(
                            "must satisfy 1 <= min ({}) <= max ({}) <= concurrency ({})",
                            scale.min, scale.max, hat_config.concurrency
                        ),
                    });
                }
                if scale.max > effective_global_cap {
                    return Err(ConfigError::InvalidSwarmConfig {
                        field: format!("hats.{hat_id}.scale.max"),
                        message: format!(
                            "({}) exceeds effective event_loop.swarm.max_parallel_workers ({})",
                            scale.max, effective_global_cap
                        ),
                    });
                }
            }
            if hat_config.concurrency > 1 && !hat_config.is_read_only_tools() {
                match hat_config.isolation {
                    IsolationMode::ReadOnly => {
                        return Err(ConfigError::ReadOnlyConcurrentWriter {
                            hat: hat_id.clone(),
                        });
                    }
                    IsolationMode::Auto => {
                        warnings.push(ConfigWarning::InvalidValue {
                            field: format!("hats.{hat_id}.isolation"),
                            message: "concurrent hat allows Edit/Write with isolation: auto; set isolation: worktree for safe parallel writes".to_string(),
                        });
                    }
                    IsolationMode::Worktree => {}
                }
            }
            if let Some(aggregate) = &hat_config.aggregate {
                match &aggregate.mode {
                    AggregateMode::WaitForAll => {}
                    AggregateMode::Quorum { min, .. } => {
                        if *min == 0 {
                            return Err(ConfigError::InvalidSwarmConfig {
                                field: format!("hats.{hat_id}.aggregate.min"),
                                message: "quorum min must be >= 1".to_string(),
                            });
                        }
                    }
                    AggregateMode::FirstVerified { gate, .. } => {
                        if gate.first().is_none_or(|exe| exe.trim().is_empty()) {
                            return Err(ConfigError::InvalidSwarmConfig {
                                field: format!("hats.{hat_id}.aggregate.gate"),
                                message: "first_verified gate must be a non-empty argv list"
                                    .to_string(),
                            });
                        }
                        if gate.iter().any(|arg| arg.contains('\0')) {
                            return Err(ConfigError::InvalidSwarmConfig {
                                field: format!("hats.{hat_id}.aggregate.gate"),
                                message: "gate argv must not contain NUL bytes".to_string(),
                            });
                        }
                    }
                    AggregateMode::VetoOnFail { .. } => {}
                }
            }
        }

        self.validate_fragments()?;
        self.validate_script_hats(&mut warnings)?;

        // Validate each hat's backend selector. Named and named-with-args backends
        // must reference a catalogued backend; Kiro-agent forms must use a supported
        // Kiro mode; custom command forms must carry a non-empty command.
        for (hat_id, hat_config) in &self.hats {
            if let Some(hat_backend) = &hat_config.backend {
                match hat_backend {
                    HatBackend::Named(name)
                    | HatBackend::NamedWithArgs {
                        backend_type: name, ..
                    } => {
                        if !crate::backend::is_named(name) {
                            return Err(ConfigError::UnknownHatBackend {
                                hat: hat_id.clone(),
                                backend: name.clone(),
                                valid_names: valid_override_names(),
                            });
                        }
                    }
                    HatBackend::KiroAgent { backend_type, .. } => {
                        if backend_type != "kiro" && backend_type != "kiro-acp" {
                            return Err(ConfigError::InvalidKiroBackendType {
                                hat: hat_id.clone(),
                                backend_type: backend_type.clone(),
                            });
                        }
                    }
                    HatBackend::Custom { command, .. } => {
                        if command.trim().is_empty() {
                            return Err(ConfigError::CustomBackendRequiresCommand);
                        }
                    }
                }
            }
        }

        // Check for reserved triggers: task.start and task.resume are reserved for Ralph
        // Per design: Ralph coordinates first, then delegates to custom hats via events
        const RESERVED_TRIGGERS: &[&str] = &["task.start", "task.resume"];
        for (hat_id, hat_config) in &self.hats {
            for trigger in &hat_config.triggers {
                if RESERVED_TRIGGERS.contains(&trigger.as_str()) {
                    return Err(ConfigError::ReservedTrigger {
                        trigger: trigger.clone(),
                        hat: hat_id.clone(),
                    });
                }
            }
        }

        // Check for ambiguous routing: each trigger topic must map to exactly one hat
        // unless `event_loop.swarm.allow_parallel_hats: true` explicitly opts into
        // isolation-safe heterogeneous parallel stage overlap.
        if !self.hats.is_empty() {
            let mut trigger_to_hats: HashMap<&str, Vec<&str>> = HashMap::new();
            for (hat_id, hat_config) in &self.hats {
                for trigger in &hat_config.triggers {
                    trigger_to_hats
                        .entry(trigger.as_str())
                        .or_default()
                        .push(hat_id.as_str());
                }
            }
            let mut triggers: Vec<&str> = trigger_to_hats.keys().copied().collect();
            triggers.sort_unstable();
            for trigger in triggers {
                let mut mapped = trigger_to_hats.remove(trigger).unwrap_or_default();
                mapped.sort_unstable();
                if mapped.len() <= 1 {
                    continue;
                }
                if !self.event_loop.swarm.allow_parallel_hats {
                    return Err(ConfigError::AmbiguousRouting {
                        trigger: trigger.to_string(),
                        hat1: mapped[0].to_string(),
                        hat2: mapped[1].to_string(),
                    });
                }
                let shared_writers: Vec<&str> = mapped
                    .iter()
                    .copied()
                    .filter(|id| {
                        let cfg = &self.hats[*id];
                        let iso = cfg.effective_isolation();
                        iso != IsolationMode::ReadOnly && iso != IsolationMode::Worktree
                    })
                    .collect();
                if shared_writers.len() > 1 {
                    return Err(ConfigError::UnsafeParallelHatOverlap {
                        trigger: trigger.to_string(),
                        hats: shared_writers.join(", "),
                    });
                }
            }
        }

        self.validate_gates(&mut warnings)?;

        Ok(warnings)
    }

    /// Script hat checks: `run` excludes a prompt and concurrency, must name
    /// something to run, and can't carry a NUL. Model-only fields on a script
    /// hat are ignored with a warning. Also rejects `max_script_runs: 0`.
    fn validate_script_hats(&self, warnings: &mut Vec<ConfigWarning>) -> Result<(), ConfigError> {
        if self.event_loop.max_script_runs == 0 {
            return Err(ConfigError::InvalidMaxScriptRuns);
        }

        let mut hat_ids: Vec<&String> = self.hats.keys().collect();
        hat_ids.sort();
        for hat_id in hat_ids {
            let hat = &self.hats[hat_id];
            let Some(run) = &hat.run else {
                continue;
            };
            let prompt_field = if !hat.instructions.trim().is_empty() {
                Some("instructions")
            } else if !hat.extra_instructions.is_empty() {
                Some("extra_instructions")
            } else {
                None
            };
            if let Some(field) = prompt_field {
                return Err(ConfigError::ScriptHatWithInstructions {
                    hat: hat_id.clone(),
                    field: field.to_string(),
                });
            }
            if hat.concurrency > 1 {
                return Err(ConfigError::ScriptHatConcurrency {
                    hat: hat_id.clone(),
                    value: hat.concurrency,
                });
            }
            if run.is_empty() {
                return Err(ConfigError::EmptyScriptHatRun {
                    hat: hat_id.clone(),
                });
            }
            if run.has_nul() {
                return Err(ConfigError::ScriptHatRunHasNul {
                    hat: hat_id.clone(),
                });
            }
            if hat.default_publishes.as_deref() == Some(self.event_loop.completion_promise.as_str())
            {
                return Err(ConfigError::ScriptHatDefaultCompletion {
                    hat: hat_id.clone(),
                    promise: self.event_loop.completion_promise.clone(),
                });
            }

            if self.suppress_warnings {
                continue;
            }
            let ignored = [
                ("backend", hat.backend.is_some()),
                ("backend_args", hat.backend_args.is_some()),
                ("effort", hat.effort.is_some()),
                ("model", hat.model.is_some()),
                ("disallowed_tools", !hat.disallowed_tools.is_empty()),
            ];
            for (field, set) in ignored {
                if set {
                    warnings.push(ConfigWarning::InvalidValue {
                        field: format!("hats.{hat_id}.{field}"),
                        message: "ignored on a script hat (it sets 'run', so no model runs)"
                            .to_string(),
                    });
                }
            }
        }
        Ok(())
    }

    /// Gate checks: one gate per event, a blocked topic distinct from every
    /// gated event, the completion and cancellation promises, and the topics
    /// Ralph checks for evidence, non-empty command argv, no NUL
    /// in strings that reach a spawned process, and a warning when no hat
    /// publishes the gated event.
    fn validate_gates(&self, warnings: &mut Vec<ConfigWarning>) -> Result<(), ConfigError> {
        let mut seen = std::collections::HashSet::new();
        for gate in &self.gates {
            if !seen.insert(gate.event.as_str()) {
                return Err(ConfigError::DuplicateGate {
                    event: gate.event.clone(),
                });
            }
        }
        for gate in &self.gates {
            // Blocked events are not gated again and skip Ralph's own checks.
            // A blocked topic that is the gated event, another gate's event,
            // or a topic Ralph checks or acts on would route a failing event
            // as if it had passed.
            let blocked = gate.blocked_topic();
            let blocked_why = if blocked == gate.event {
                Some(
                    "which is the gated event itself, so failing events would route as if they passed",
                )
            } else if seen.contains(blocked.as_str()) {
                Some(
                    "which is another gate's event, so failing events would route without that gate running",
                )
            } else if blocked == self.event_loop.completion_promise {
                Some("which is the completion promise")
            } else if !self.event_loop.cancellation_promise.is_empty()
                && blocked == self.event_loop.cancellation_promise
            {
                Some("which is the cancellation promise")
            } else if ["build.done", "review.done", "verify.passed"].contains(&blocked.as_str()) {
                Some(
                    "which Ralph checks for backpressure evidence, so failing events would route as if they passed",
                )
            } else {
                None
            };
            if let Some(why) = blocked_why {
                return Err(ConfigError::GateBlockedTopic {
                    event: gate.event.clone(),
                    blocked,
                    why: why.to_string(),
                });
            }
            let has_nul = |field: &str| ConfigError::GateValueHasNul {
                event: gate.event.clone(),
                field: field.to_string(),
            };
            for requirement in &gate.requires {
                match requirement {
                    GateRequirement::Command(cmd) => {
                        if cmd.command.first().is_none_or(|exe| exe.trim().is_empty()) {
                            return Err(ConfigError::EmptyGateCommand {
                                event: gate.event.clone(),
                            });
                        }
                        if cmd.command.iter().any(|arg| arg.contains('\0')) {
                            return Err(has_nul("command"));
                        }
                    }
                    GateRequirement::Field(field) => {
                        if let Some(verify) = &field.verify
                            && verify.commit().reachable_from.contains('\0')
                        {
                            return Err(has_nul("reachable_from"));
                        }
                    }
                }
            }
        }

        // Without custom hats Ralph itself may publish anything, and the
        // completion promise is published by whichever hat finishes the work.
        if self.suppress_warnings || self.hats.is_empty() {
            return Ok(());
        }
        for (index, gate) in self.gates.iter().enumerate() {
            if gate.event == self.event_loop.completion_promise {
                continue;
            }
            let published = self.hats.values().any(|hat| {
                hat.publishes
                    .iter()
                    .chain(hat.default_publishes.iter())
                    .any(|pattern| Topic::new(pattern).matches_str(&gate.event))
            });
            if !published {
                warnings.push(ConfigWarning::InvalidValue {
                    field: format!("gates[{index}].event"),
                    message: format!(
                        "no hat publishes '{}', so this gate never applies",
                        gate.event
                    ),
                });
            }
        }
        Ok(())
    }

    fn validate_hooks(&self) -> Result<(), ConfigError> {
        Self::validate_non_v1_hook_fields("hooks", &self.hooks.extra)?;

        let defaults = &self.hooks.defaults;
        for (name, value) in [
            ("timeout_seconds", defaults.timeout_seconds),
            ("max_output_bytes", defaults.max_output_bytes),
        ] {
            if value == 0 {
                return Err(ConfigError::HookValidation {
                    field: format!("hooks.defaults.{name}"),
                    message: "must be greater than 0".to_string(),
                });
            }
        }

        for (phase_event, hook_specs) in &self.hooks.events {
            for (index, hook) in hook_specs.iter().enumerate() {
                let hook_field_base = format!("hooks.events.{phase_event}[{index}]");
                let invalid = |field: &str, message: &str| ConfigError::HookValidation {
                    field: format!("{hook_field_base}.{field}"),
                    message: message.to_string(),
                };

                if hook.name.trim().is_empty() {
                    return Err(invalid("name", "is required and must be non-empty"));
                }
                if hook
                    .command
                    .first()
                    .is_none_or(|command| command.trim().is_empty())
                {
                    return Err(invalid(
                        "command",
                        "is required and must include an executable at command[0]",
                    ));
                }
                if hook.on_error.is_none() {
                    return Err(invalid(
                        "on_error",
                        "is required in v1 (warn | block | suspend)",
                    ));
                }
                for (name, value) in [
                    ("timeout_seconds", hook.timeout_seconds),
                    ("max_output_bytes", hook.max_output_bytes),
                ] {
                    if value == Some(0) {
                        return Err(invalid(name, "must be greater than 0 when specified"));
                    }
                }
                if hook.suspend_mode.is_some() && hook.on_error != Some(HookOnError::Suspend) {
                    return Err(invalid("suspend_mode", "requires on_error: suspend"));
                }

                Self::validate_non_v1_hook_fields(&hook_field_base, &hook.extra)?;
                Self::validate_mutation_contract(&hook_field_base, &hook.mutate)?;
            }
        }

        Ok(())
    }

    fn validate_non_v1_hook_fields(
        path_prefix: &str,
        fields: &HashMap<String, serde_yaml::Value>,
    ) -> Result<(), ConfigError> {
        for key in fields.keys() {
            let field = format!("{path_prefix}.{key}");
            match key.as_str() {
                "global" | "globals" | "global_defaults" | "global_hooks" | "scope" => {
                    return Err(ConfigError::UnsupportedHookField {
                        field,
                        reason: "Use ~/.ralph/config.yml for user-level defaults; per-hook `global`/`scope` fields are not supported in v1"
                            .to_string(),
                    });
                }
                "parallel" | "parallelism" | "max_parallel" | "concurrency" | "run_in_parallel" => {
                    return Err(ConfigError::UnsupportedHookField {
                        field,
                        reason:
                            "Parallel hook execution is out of scope for v1; hooks must run sequentially"
                                .to_string(),
                    });
                }
                _ => {}
            }
        }

        Ok(())
    }

    fn validate_mutation_contract(
        hook_field_base: &str,
        mutate: &HookMutationConfig,
    ) -> Result<(), ConfigError> {
        let mutate_field_base = format!("{hook_field_base}.mutate");

        if !mutate.enabled {
            if mutate.format.is_some() || !mutate.extra.is_empty() {
                return Err(ConfigError::HookValidation {
                    field: mutate_field_base,
                    message: "mutation settings require mutate.enabled: true".to_string(),
                });
            }
            return Ok(());
        }

        if let Some(format) = mutate.format.as_deref()
            && !format.eq_ignore_ascii_case("json")
        {
            return Err(ConfigError::HookValidation {
                field: format!("{mutate_field_base}.format"),
                message: "only 'json' is supported for v1 mutation payloads".to_string(),
            });
        }

        if let Some(key) = mutate.extra.keys().next() {
            let field = format!("{mutate_field_base}.{key}");
            let reason = match key.as_str() {
                "prompt" | "prompt_mutation" | "events" | "event" | "config" | "full_context" => {
                    "v1 allows metadata-only mutation; prompt/event/config mutation is unsupported"
                        .to_string()
                }
                "xml" => "v1 mutation payloads are JSON-only".to_string(),
                _ => "unsupported mutate field in v1 (supported keys: enabled, format)".to_string(),
            };

            return Err(ConfigError::UnsupportedHookField { field, reason });
        }

        Ok(())
    }

    /// Gets the effective backend name, resolving "auto" using the priority list.
    pub fn effective_backend(&self) -> &str {
        &self.cli.backend
    }

    /// Returns the agent priority list for auto-detection.
    ///
    /// If `agent_priority` is empty, falls back to the catalog's canonical detection
    /// order ([`crate::backend::default_priority`]); otherwise returns the user's
    /// list (entries are validated by [`validate`](Self::validate)).
    pub fn get_agent_priority(&self) -> Vec<&str> {
        if self.agent_priority.is_empty() {
            crate::backend::default_priority()
        } else {
            self.agent_priority.iter().map(String::as_str).collect()
        }
    }

    /// Gets the adapter settings for a specific backend.
    ///
    /// Returns the backend's override when present, otherwise the shared `default`.
    /// Unrelated backends no longer fall back to Claude's settings.
    pub fn adapter_settings(&self, backend: &str) -> &AdapterSettings {
        self.adapters
            .overrides
            .get(backend)
            .unwrap_or(&self.adapters.default)
    }

    /// R13 per-worker execution timeout in seconds.
    ///
    /// Precedence: an active `hat.timeout`, else the resolved adapter settings
    /// timeout for `backend_name` (per-backend override → shared `default` →
    /// built-in 300s). `hat.aggregate.timeout` is deliberately **excluded**:
    /// it governs the separate aggregator-wait budget (see Step 4), not each
    /// worker's own deadline. Both the ordinary iteration path and wave workers
    /// resolve their deadline through this single chain.
    pub fn per_worker_timeout_secs(&self, hat_timeout: Option<u32>, backend_name: &str) -> u64 {
        hat_timeout
            .map(u64::from)
            .unwrap_or_else(|| self.adapter_settings(backend_name).timeout)
    }
}

/// Catalogued backends plus the `auto` and `custom` selectors — every acceptable
/// global `cli.backend` value, formatted for error messages.
fn valid_global_backend_names() -> String {
    let mut names = crate::backend::valid_names();
    names.extend_from_slice(&["auto", "custom"]);
    names.join(", ")
}

/// Catalogued backends plus `custom` — every acceptable adapter-override key and
/// named-hat backend (`auto` is a detection selector, not an override target).
fn valid_override_names() -> String {
    let mut names = crate::backend::valid_names();
    names.push("custom");
    names.join(", ")
}

/// Catalogued backends only — the acceptable `agent_priority` entries, since only
/// named backends are auto-detectable.
fn valid_priority_names() -> String {
    crate::backend::valid_names().join(", ")
}

/// Configuration warnings emitted during validation.
#[derive(Debug, Clone)]
pub enum ConfigWarning {
    /// Feature is enabled but not yet available in v2.
    DeferredFeature { field: String, message: String },
    /// Field is present but ignored in v2.
    DroppedField { field: String, reason: String },
    /// Field has an invalid value.
    InvalidValue { field: String, message: String },
    /// One-time migration notice: backends that previously inherited
    /// `adapters.claude` now resolve to `adapters.default` unless overridden.
    ClaudeFallbackMigration {
        backends: Vec<String>,
        /// The effective `adapters.default.timeout` (seconds) those backends now
        /// resolve to, so the message stays truthful if the default was customized.
        default_timeout_secs: u64,
    },
}

impl std::fmt::Display for ConfigWarning {
    #[allow(clippy::match_same_arms)] // Different arms have different messages despite similar structure
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConfigWarning::DeferredFeature { field, message }
            | ConfigWarning::InvalidValue { field, message } => {
                write!(f, "Warning [{field}]: {message}")
            }
            ConfigWarning::DroppedField { field, reason } => {
                write!(f, "Warning [{field}]: Field ignored - {reason}")
            }
            ConfigWarning::ClaudeFallbackMigration {
                backends,
                default_timeout_secs,
            } => {
                write!(
                    f,
                    "Warning [adapters.claude]: {} no longer inherit 'adapters.claude' and now use 'adapters.default' ({}s). Move per-backend overrides to their own key (e.g. 'adapters.{}') to keep their settings.",
                    backends.join(", "),
                    default_timeout_secs,
                    backends.first().map(String::as_str).unwrap_or("pi")
                )
            }
        }
    }
}

/// Event loop configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventLoopConfig {
    /// Inline prompt text (mutually exclusive with prompt_file).
    pub prompt: Option<String>,

    /// Path to the prompt file.
    #[serde(default = "default_prompt_file")]
    pub prompt_file: String,

    /// Event topic that signals loop completion (must be emitted via `ralph emit`).
    #[serde(default = "default_completion_promise")]
    pub completion_promise: String,

    /// Maximum number of iterations before timeout.
    #[serde(default = "default_max_iterations")]
    pub max_iterations: u32,

    /// Maximum runtime in seconds.
    #[serde(default = "default_max_runtime")]
    pub max_runtime_seconds: u64,

    /// Maximum cost in USD before stopping.
    pub max_cost_usd: Option<f64>,

    /// Stop after this many consecutive failures.
    #[serde(default = "default_max_failures")]
    pub max_consecutive_failures: u32,

    /// Delay in seconds before starting the next iteration.
    /// Skipped when the next iteration is triggered by a human event.
    #[serde(default)]
    pub cooldown_delay_seconds: u64,

    /// Starting hat for multi-hat mode (deprecated, use starting_event instead).
    pub starting_hat: Option<String>,

    /// Event to publish after Ralph completes initial coordination.
    ///
    /// When custom hats are defined, Ralph handles `task.start` to do gap analysis
    /// and planning, then publishes this event to delegate to the first hat.
    ///
    /// Example: `starting_event: "tdd.start"` for TDD workflow.
    ///
    /// If not specified and hats are defined, Ralph will determine the appropriate
    /// event from the hat topology.
    pub starting_event: Option<String>,

    /// Warn when mutation testing score drops below this percentage (0-100).
    ///
    /// Warning-only: build.done is still accepted even if below threshold.
    #[serde(default)]
    pub mutation_score_warn_threshold: Option<f64>,

    /// When true, LOOP_COMPLETE does not terminate the loop.
    ///
    /// Instead of exiting, the loop injects a `task.resume` event and continues
    /// idling until new work arrives (human guidance, Telegram commands, etc.).
    /// The loop will only terminate on hard limits (max_iterations, max_runtime,
    /// max_cost), consecutive failures, or explicit interrupt/stop.
    #[serde(default)]
    pub persistent: bool,

    /// Event topics that must have been seen before LOOP_COMPLETE is accepted.
    /// If any required event has not been seen during the loop's lifetime,
    /// completion is rejected and a task.resume event is injected.
    #[serde(default)]
    pub required_events: Vec<String>,

    /// Event topic that triggers graceful early termination WITHOUT chain validation.
    /// Use this for human rejection, timeout escalation, or other abort paths.
    /// Defaults to "" (disabled). Set to "loop.cancel" to enable.
    #[serde(default)]
    pub cancellation_promise: String,

    /// When true, events emitted by a hat are validated against its declared
    /// `publishes` list. Out-of-scope events are dropped and replaced with
    /// `{hat_id}.scope_violation` diagnostic events. Defaults to false (permissive).
    #[serde(default)]
    pub enforce_hat_scope: bool,

    /// Context window size in tokens. When `None`, resolved from backend
    /// default (claude/pi = 200_000; other backends = 0, which suppresses the
    /// `Context:` display suffix). Set explicitly to override the default
    /// (e.g. Sonnet 4.x `[1m]` users: `1_000_000`).
    #[serde(default)]
    pub context_window_tokens: Option<u64>,

    /// Maximum number of script hat runs. Script runs don't count toward
    /// `max_iterations`, so this bounds script hats that trigger each other.
    #[serde(default = "default_max_script_runs")]
    pub max_script_runs: u32,

    /// Native engine intra-iteration stall detection configuration.
    #[serde(default)]
    pub stall_detection: StallDetectionConfig,

    /// Opt-in bounded swarm caps, trail TTL, and heterogeneous parallel stage settings.
    #[serde(default)]
    pub swarm: SwarmConfig,
}

/// Tier 1 global swarm configuration (`event_loop.swarm`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SwarmConfig {
    /// Hard global ceiling on concurrent workers across the loop.
    /// Defaults to `2` for local thermal/PTY safety.
    pub max_parallel_workers: u32,

    /// Optional global effective-token ceiling across the loop run.
    pub max_tokens: Option<u64>,

    /// Default evaporation TTL (seconds) for `.ralph/swarm-trails.jsonl` records.
    pub trail_ttl_secs: u64,

    /// Opt-in heterogeneous parallel stage execution: simultaneously triggered
    /// distinct hats run concurrently under `max_parallel_workers` when isolation-safe.
    pub allow_parallel_hats: bool,

    #[serde(skip)]
    max_parallel_workers_explicit: bool,
}

fn default_max_parallel_workers() -> u32 {
    2
}

fn default_trail_ttl_secs() -> u64 {
    600
}

impl Default for SwarmConfig {
    fn default() -> Self {
        Self {
            max_parallel_workers: default_max_parallel_workers(),
            max_tokens: None,
            trail_ttl_secs: default_trail_ttl_secs(),
            allow_parallel_hats: false,
            max_parallel_workers_explicit: false,
        }
    }
}

impl SwarmConfig {
    /// True when `max_parallel_workers` was explicitly specified in config.
    pub fn max_parallel_workers_is_explicit(&self) -> bool {
        self.max_parallel_workers_explicit
    }

    /// Returns the effective global worker ceiling: the explicit value when set,
    /// or `max(default=2, max_hat_concurrency)` when omitted so legacy `v2.x`
    /// configs with `concurrency: 3..4` stay backwards-compatible.
    pub fn effective_max_parallel_workers(&self, max_hat_concurrency: u32) -> u32 {
        if self.max_parallel_workers_explicit {
            self.max_parallel_workers.max(1)
        } else {
            self.max_parallel_workers.max(max_hat_concurrency).max(1)
        }
    }
}

impl<'de> Deserialize<'de> for SwarmConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct RawSwarmConfig {
            max_parallel_workers: Option<u32>,
            max_tokens: Option<u64>,
            trail_ttl_secs: Option<u64>,
            allow_parallel_hats: bool,
        }

        let raw = RawSwarmConfig::deserialize(deserializer)?;
        Ok(Self {
            max_parallel_workers: raw
                .max_parallel_workers
                .unwrap_or_else(default_max_parallel_workers),
            max_tokens: raw.max_tokens,
            trail_ttl_secs: raw.trail_ttl_secs.unwrap_or_else(default_trail_ttl_secs),
            allow_parallel_hats: raw.allow_parallel_hats,
            max_parallel_workers_explicit: raw.max_parallel_workers.is_some(),
        })
    }
}

/// Configuration for native engine intra-iteration stall detection.
///
/// Tracks normalized tool calls and workspace progress signals inside each
/// iteration so stuck read/exec loops are terminated and recovered cleanly
/// without relying on prompt prose.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StallDetectionConfig {
    /// Enable intra-iteration stall detection. Defaults to `true`.
    pub enabled: bool,

    /// Maximum identical read-only tool calls without intervening progress.
    ///
    /// Calibrated against 130 real `v2.4` `agy` NDJSON traces (2,451 tool calls,
    /// 0 false positives): trips at `max_identical_reads` consecutive identical
    /// reads (default `2`) or `max_identical_reads + 1` total identical reads
    /// since the last workspace/events mutation (default `3`). Set to `0` to
    /// disable duplicate-read detection.
    pub max_identical_reads: u32,

    /// Maximum tool calls completed since the last progress token without any
    /// progress. Set to `0` to disable.
    pub max_no_progress_tool_calls: u32,

    /// Maximum wall-clock seconds elapsed since the last progress token while
    /// actively completing tool calls without progress. Never interrupts a
    /// single in-flight slow command mid-execution — evaluated only when a tool
    /// completes without progress or between tool calls. Set to `0` to disable.
    pub no_progress_timeout_secs: u64,

    /// Consecutive stalled iterations before terminating the loop with
    /// `TerminationReason::LoopStalled`. Resets to `0` on any non-stalled
    /// iteration. Effective minimum is `1`.
    pub max_stalls: u32,
}

impl Default for StallDetectionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_identical_reads: 2,
            max_no_progress_tool_calls: 8,
            no_progress_timeout_secs: 120,
            max_stalls: 2,
        }
    }
}

/// Resolves the context-window ceiling in tokens for this run.
///
/// Precedence:
/// 1. `event_loop.context_window_tokens` (explicit user override).
/// 2. Backend default: `claude` | `pi` → `200_000`.
/// 3. Unknown backends → `0` (suppresses the `Context:` suffix downstream).
pub fn resolve_context_window(cfg: &RalphConfig) -> u64 {
    resolve_context_window_for_backend(cfg, cfg.cli.backend.as_str())
}

/// Resolves the context-window ceiling for an already-selected backend.
///
/// Use this in hat execution paths where the effective backend may differ from
/// `cli.backend` because of per-hat backend configuration.
pub fn resolve_context_window_for_backend(cfg: &RalphConfig, backend: &str) -> u64 {
    if let Some(n) = cfg.event_loop.context_window_tokens {
        return n;
    }
    match backend {
        "claude" | "pi" => 200_000,
        "agy" | "antigravity" => 1_000_000,
        _ => 0,
    }
}

fn default_prompt_file() -> String {
    "PROMPT.md".to_string()
}

fn default_completion_promise() -> String {
    "LOOP_COMPLETE".to_string()
}

fn default_max_iterations() -> u32 {
    100
}

fn default_max_runtime() -> u64 {
    14400 // 4 hours
}

fn default_max_failures() -> u32 {
    5
}

fn default_max_script_runs() -> u32 {
    500
}

impl Default for EventLoopConfig {
    fn default() -> Self {
        Self {
            prompt: None,
            prompt_file: default_prompt_file(),
            completion_promise: default_completion_promise(),
            max_iterations: default_max_iterations(),
            max_runtime_seconds: default_max_runtime(),
            max_cost_usd: None,
            max_consecutive_failures: default_max_failures(),
            cooldown_delay_seconds: 0,
            starting_hat: None,
            starting_event: None,
            mutation_score_warn_threshold: None,
            persistent: false,
            required_events: Vec::new(),
            cancellation_promise: String::new(),
            enforce_hat_scope: false,
            context_window_tokens: None,
            max_script_runs: default_max_script_runs(),
            stall_detection: StallDetectionConfig::default(),
            swarm: SwarmConfig::default(),
        }
    }
}

/// Core paths and settings shared across all hats.
///
/// Per spec: "Core behaviors (always injected, can customize paths)"
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoreConfig {
    /// Scratchpad configuration (path and enabled flag).
    /// Accepts both plain string (legacy) and structured object.
    #[serde(default, deserialize_with = "deserialize_scratchpad_config")]
    pub scratchpad: ScratchpadConfig,

    /// Path to the specs directory (source of truth for requirements).
    #[serde(default = "default_specs_dir")]
    pub specs_dir: String,

    /// Guardrails injected into every prompt (core behaviors).
    ///
    /// Per spec: These are always present regardless of hat.
    #[serde(default = "default_guardrails")]
    pub guardrails: Vec<String>,

    /// Root directory for workspace-relative paths (.ralph/, specs, etc.).
    ///
    /// All relative paths (scratchpad, specs_dir, memories) are resolved relative
    /// to this directory. Defaults to the current working directory.
    ///
    /// This is especially important for E2E tests that run in isolated workspaces.
    #[serde(skip)]
    pub workspace_root: std::path::PathBuf,
}

fn default_specs_dir() -> String {
    ".ralph/specs/".to_string()
}

fn default_guardrails() -> Vec<String> {
    vec![
        "Fresh context each iteration - scratchpad is memory".to_string(),
        "Don't assume 'not implemented' - search first".to_string(),
        "Backpressure is law - tests/typecheck/lint/audit must pass".to_string(),
        "When behavior is runnable or user-facing, exercise the real app with the strongest available harness (Playwright, tmux, real CLI/API) and try at least one adversarial path before reporting done".to_string(),
        "Make reversible decisions yourself and record consequential ones in .ralph/agent/decisions.md".to_string(),
        "Commit atomically - one logical change per commit, capture the why".to_string(),
    ]
}

impl Default for CoreConfig {
    fn default() -> Self {
        Self {
            scratchpad: ScratchpadConfig::default(),
            specs_dir: default_specs_dir(),
            guardrails: default_guardrails(),
            workspace_root: std::env::var("RALPH_WORKSPACE_ROOT")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|_| {
                    std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."))
                }),
        }
    }
}

impl CoreConfig {
    /// Sets the workspace root for resolving relative paths.
    ///
    /// This is used by E2E tests to point to their isolated test workspace.
    pub fn with_workspace_root(mut self, root: impl Into<std::path::PathBuf>) -> Self {
        self.workspace_root = root.into();
        self
    }

    /// Resolves a relative path against the workspace root.
    ///
    /// If the path is already absolute, it is returned as-is.
    /// Otherwise, it is joined with the workspace root.
    pub fn resolve_path(&self, relative: &str) -> std::path::PathBuf {
        let path = std::path::Path::new(relative);
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.workspace_root.join(path)
        }
    }
}

/// CLI backend configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CliConfig {
    /// Backend to use: "auto", "claude", "kiro", "kiro-acp", "gemini",
    /// "codex", "forge", "amp", "copilot", "opencode", "pi", "roo", or "custom".
    #[serde(default = "default_backend")]
    pub backend: String,

    /// Command override. Required for "custom" backend.
    /// For named backends, overrides the default binary path.
    pub command: Option<String>,

    /// How to pass prompts: "arg" or "stdin".
    #[serde(default = "default_prompt_mode")]
    pub prompt_mode: String,

    /// Execution mode when --interactive not specified.
    /// Values: "autonomous" (default), "interactive"
    #[serde(default = "default_mode")]
    pub default_mode: String,

    /// Idle timeout in seconds for interactive mode.
    /// Process is terminated after this many seconds of inactivity (no output AND no user input).
    /// Set to 0 to disable idle timeout.
    #[serde(default = "default_idle_timeout")]
    pub idle_timeout_secs: u32,

    /// Custom arguments to pass to the CLI command (for backend: "custom").
    /// These are inserted before the prompt argument.
    #[serde(default)]
    pub args: Vec<String>,

    /// Custom prompt flag for arg mode (for backend: "custom").
    /// If None, defaults to "-p" for arg mode.
    #[serde(default)]
    pub prompt_flag: Option<String>,

    /// Default reasoning effort for every hat that doesn't set its own.
    /// Backends without an effort control ignore it.
    #[serde(default)]
    pub effort: Option<EffortLevel>,

    /// Default model ID for every hat that doesn't set its own.
    /// Mapped to the backend's model flag; backends without one ignore it.
    /// An explicit model flag in `args` wins.
    #[serde(default)]
    pub model: Option<String>,
}

/// Reasoning effort requested from the backend for an iteration.
///
/// Mapped to each backend's own control (Claude: `--effort <level>`).
/// Backends without an effort control ignore it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EffortLevel {
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl EffortLevel {
    /// The level name as backends spell it.
    pub fn as_str(self) -> &'static str {
        match self {
            EffortLevel::Low => "low",
            EffortLevel::Medium => "medium",
            EffortLevel::High => "high",
            EffortLevel::Xhigh => "xhigh",
            EffortLevel::Max => "max",
        }
    }
}

fn default_backend() -> String {
    "claude".to_string()
}

fn default_prompt_mode() -> String {
    "arg".to_string()
}

fn default_mode() -> String {
    "autonomous".to_string()
}

fn default_idle_timeout() -> u32 {
    30 // 30 seconds per spec
}

impl Default for CliConfig {
    fn default() -> Self {
        Self {
            backend: default_backend(),
            command: None,
            prompt_mode: default_prompt_mode(),
            default_mode: default_mode(),
            idle_timeout_secs: default_idle_timeout(),
            args: Vec::new(),
            prompt_flag: None,
            effort: None,
            model: None,
        }
    }
}

/// TUI configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TuiConfig {
    /// Prefix key combination (e.g., "ctrl-a", "ctrl-b").
    pub prefix_key: String,
}

/// Memory injection mode.
///
/// Controls how memories are injected into agent context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InjectMode {
    /// Ralph automatically injects memories at the start of each iteration.
    #[default]
    Auto,
    /// Agent must explicitly run `ralph memory search` to access memories.
    Manual,
    /// Memories feature is disabled.
    None,
}

impl std::fmt::Display for InjectMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Auto => write!(f, "auto"),
            Self::Manual => write!(f, "manual"),
            Self::None => write!(f, "none"),
        }
    }
}

/// Memories configuration.
///
/// Controls the persistent learning system that allows Ralph to accumulate
/// wisdom across sessions. Memories are stored in `.ralph/agent/memories.md`.
///
/// When enabled, the memories skill is automatically injected to teach
/// agents how to create and search memories (skill injection is implicit).
///
/// Example configuration:
/// ```yaml
/// memories:
///   enabled: true
///   inject: auto
///   budget: 2000
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoriesConfig {
    /// Whether the memories feature is enabled.
    ///
    /// When true, memories are injected and the skill is taught to the agent.
    #[serde(default)]
    pub enabled: bool,

    /// How memories are injected into agent context.
    #[serde(default)]
    pub inject: InjectMode,

    /// Maximum tokens to inject (0 = unlimited).
    ///
    /// When set, memories are truncated to fit within this budget.
    #[serde(default)]
    pub budget: usize,

    /// Filter configuration for memory injection.
    #[serde(default)]
    pub filter: MemoriesFilter,
}

impl Default for MemoriesConfig {
    fn default() -> Self {
        Self {
            enabled: true, // Memories enabled by default
            inject: InjectMode::Auto,
            budget: 0,
            filter: MemoriesFilter::default(),
        }
    }
}

/// Filter configuration for memory injection.
///
/// Controls which memories are included when priming context.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MemoriesFilter {
    /// Filter by memory types (empty = all types).
    pub types: Vec<String>,

    /// Filter by tags (empty = all tags).
    pub tags: Vec<String>,

    /// Only include memories from the last N days (0 = no time limit).
    pub recent: u32,
}

/// Tasks configuration.
///
/// Controls the runtime task tracking system that allows Ralph to manage
/// work items across iterations. Tasks are stored in `.ralph/agent/tasks.jsonl`.
///
/// When enabled, tasks replace scratchpad for loop completion verification.
///
/// Example configuration:
/// ```yaml
/// tasks:
///   enabled: true
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TasksConfig {
    /// Whether the tasks feature is enabled.
    ///
    /// When true, tasks are used for loop completion verification.
    pub enabled: bool,
}

impl Default for TasksConfig {
    fn default() -> Self {
        Self {
            enabled: true, // Tasks enabled by default
        }
    }
}

/// Hooks configuration.
///
/// Controls per-project orchestrator lifecycle hooks. Hooks are disabled by
/// default and are inert until explicitly enabled.
///
/// Example configuration:
/// ```yaml
/// hooks:
///   enabled: true
///   defaults:
///     timeout_seconds: 30
///     max_output_bytes: 8192
///     suspend_mode: wait_for_resume
///   events:
///     pre.loop.start:
///       - name: env-guard
///         command: ["./scripts/hooks/env-guard.sh"]
///         on_error: block
/// ```
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HooksConfig {
    /// Whether lifecycle hooks are enabled.
    #[serde(default)]
    pub enabled: bool,

    /// Default guardrails applied to hook specs when per-hook values are absent.
    #[serde(default)]
    pub defaults: HookDefaults,

    /// Hook lists by lifecycle phase-event key.
    #[serde(default)]
    pub events: HashMap<HookPhaseEvent, Vec<HookSpec>>,

    /// Unknown keys captured for v1 guardrails.
    #[serde(default, flatten)]
    pub extra: HashMap<String, serde_yaml::Value>,
}

/// Hook defaults applied when a hook spec omits optional limits.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct HookDefaults {
    /// Maximum execution time per hook in seconds.
    pub timeout_seconds: u64,

    /// Maximum stdout/stderr bytes stored per stream.
    pub max_output_bytes: u64,

    /// Suspend strategy used when `on_error: suspend` and no per-hook mode is set.
    pub suspend_mode: HookSuspendMode,
}

impl Default for HookDefaults {
    fn default() -> Self {
        Self {
            timeout_seconds: 30,
            max_output_bytes: 8192,
            suspend_mode: HookSuspendMode::default(),
        }
    }
}

/// Supported lifecycle phase-event keys for v1 hooks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HookPhaseEvent {
    #[serde(rename = "pre.loop.start")]
    PreLoopStart,
    #[serde(rename = "post.loop.start")]
    PostLoopStart,
    #[serde(rename = "pre.iteration.start")]
    PreIterationStart,
    #[serde(rename = "post.iteration.start")]
    PostIterationStart,
    #[serde(rename = "pre.plan.created")]
    PrePlanCreated,
    #[serde(rename = "post.plan.created")]
    PostPlanCreated,
    #[serde(rename = "pre.human.interact")]
    PreHumanInteract,
    #[serde(rename = "post.human.interact")]
    PostHumanInteract,
    #[serde(rename = "pre.loop.complete")]
    PreLoopComplete,
    #[serde(rename = "post.loop.complete")]
    PostLoopComplete,
    #[serde(rename = "pre.loop.error")]
    PreLoopError,
    #[serde(rename = "post.loop.error")]
    PostLoopError,
}

impl HookPhaseEvent {
    /// Canonical string value used in YAML keys and telemetry.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PreLoopStart => "pre.loop.start",
            Self::PostLoopStart => "post.loop.start",
            Self::PreIterationStart => "pre.iteration.start",
            Self::PostIterationStart => "post.iteration.start",
            Self::PrePlanCreated => "pre.plan.created",
            Self::PostPlanCreated => "post.plan.created",
            Self::PreHumanInteract => "pre.human.interact",
            Self::PostHumanInteract => "post.human.interact",
            Self::PreLoopComplete => "pre.loop.complete",
            Self::PostLoopComplete => "post.loop.complete",
            Self::PreLoopError => "pre.loop.error",
            Self::PostLoopError => "post.loop.error",
        }
    }

    /// Parses a phase-event string to the canonical enum.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "pre.loop.start" => Some(Self::PreLoopStart),
            "post.loop.start" => Some(Self::PostLoopStart),
            "pre.iteration.start" => Some(Self::PreIterationStart),
            "post.iteration.start" => Some(Self::PostIterationStart),
            "pre.plan.created" => Some(Self::PrePlanCreated),
            "post.plan.created" => Some(Self::PostPlanCreated),
            "pre.human.interact" => Some(Self::PreHumanInteract),
            "post.human.interact" => Some(Self::PostHumanInteract),
            "pre.loop.complete" => Some(Self::PreLoopComplete),
            "post.loop.complete" => Some(Self::PostLoopComplete),
            "pre.loop.error" => Some(Self::PreLoopError),
            "post.loop.error" => Some(Self::PostLoopError),
            _ => None,
        }
    }
}

impl std::fmt::Display for HookPhaseEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str((*self).as_str())
    }
}

fn validate_hooks_phase_event_keys(value: &serde_yaml::Value) -> Result<(), ConfigError> {
    let Some(events_map) = value
        .get("hooks")
        .and_then(|hooks| hooks.get("events"))
        .and_then(serde_yaml::Value::as_mapping)
    else {
        return Ok(());
    };

    for key in events_map.keys() {
        if let Some(phase_event) = key.as_str()
            && HookPhaseEvent::parse(phase_event).is_none()
        {
            return Err(ConfigError::InvalidHookPhaseEvent {
                phase_event: phase_event.to_string(),
            });
        }
    }

    Ok(())
}

/// Per-hook failure disposition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookOnError {
    /// Continue orchestration and record warning telemetry.
    Warn,
    /// Stop the current lifecycle action as a failure.
    Block,
    /// Suspend orchestration and await policy-specific recovery.
    Suspend,
}

/// Suspend mode used for `on_error: suspend`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookSuspendMode {
    /// Pause the loop until an explicit operator resume signal is received.
    #[default]
    WaitForResume,
    /// Retry automatically with bounded backoff.
    RetryBackoff,
    /// Wait for resume, then retry once.
    WaitThenRetry,
}

/// Mutation settings for a hook.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HookMutationConfig {
    /// Opt-in flag for parsing stdout as mutation JSON.
    #[serde(default)]
    pub enabled: bool,

    /// Optional explicit payload format guardrail. Only `json` is valid in v1.
    #[serde(default)]
    pub format: Option<String>,

    /// Unknown keys captured for v1 mutation guardrails.
    #[serde(default, flatten)]
    pub extra: HashMap<String, serde_yaml::Value>,
}

/// Hook specification for a single lifecycle event mapping.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookSpec {
    /// Stable hook identifier used in telemetry and diagnostics.
    #[serde(default)]
    pub name: String,

    /// Command argv form (`command[0]` executable + args).
    #[serde(default)]
    pub command: Vec<String>,

    /// Optional working directory override.
    #[serde(default)]
    pub cwd: Option<PathBuf>,

    /// Optional environment variable overrides.
    #[serde(default)]
    pub env: HashMap<String, String>,

    /// Per-hook timeout override in seconds.
    #[serde(default)]
    pub timeout_seconds: Option<u64>,

    /// Per-hook output cap override in bytes (applies per stream).
    #[serde(default)]
    pub max_output_bytes: Option<u64>,

    /// Failure behavior (`warn`, `block`, `suspend`). Required in v1.
    #[serde(default)]
    pub on_error: Option<HookOnError>,

    /// Optional suspend strategy override for `on_error: suspend`.
    #[serde(default)]
    pub suspend_mode: Option<HookSuspendMode>,

    /// Mutation policy (opt-in, JSON-only contract enforced by validation/runtime).
    #[serde(default)]
    pub mutate: HookMutationConfig,

    /// Unknown keys captured for v1 guardrails.
    #[serde(default, flatten)]
    pub extra: HashMap<String, serde_yaml::Value>,
}

/// Skills configuration.
///
/// Controls the skill discovery and injection system that makes tool
/// knowledge and domain expertise available to agents during loops.
///
/// Skills use a two-tier injection model: a compact skill index is always
/// present in every prompt, and the agent loads full skill content on demand
/// via `ralph tools skill load <name>`.
///
/// Example configuration:
/// ```yaml
/// skills:
///   enabled: true
///   dirs:
///     - ".claude/skills"
///   overrides:
///     pdd:
///       enabled: false
///     memories:
///       auto_inject: true
///       hats: ["ralph"]
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillsConfig {
    /// Whether the skills system is enabled.
    pub enabled: bool,

    /// Directories to scan for skill files.
    /// Relative paths resolved against workspace root.
    pub dirs: Vec<PathBuf>,

    /// Per-skill overrides keyed by skill name.
    pub overrides: HashMap<String, SkillOverride>,
}

impl Default for SkillsConfig {
    fn default() -> Self {
        Self {
            enabled: true, // Skills enabled by default
            dirs: vec![],
            overrides: HashMap::new(),
        }
    }
}

/// Per-skill configuration override.
///
/// Allows enabling/disabling individual skills and overriding their
/// frontmatter fields (hats, backends, tags, auto_inject).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillOverride {
    /// Disable a discovered skill.
    pub enabled: Option<bool>,

    /// Restrict skill to specific hats.
    pub hats: Vec<String>,

    /// Restrict skill to specific backends.
    pub backends: Vec<String>,

    /// Tags for categorization.
    pub tags: Vec<String>,

    /// Inject full content into prompt (not just index entry).
    pub auto_inject: Option<bool>,
}

/// Preflight check configuration.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PreflightConfig {
    /// Whether to run preflight checks before `ralph run`.
    pub enabled: bool,

    /// Whether to treat warnings as failures.
    pub strict: bool,

    /// Specific checks to skip (by name). Empty = run all checks.
    pub skip: Vec<String>,
}

/// Feature flags for optional Ralph capabilities.
///
/// Example configuration:
/// ```yaml
/// features:
///   parallel: true  # Enable parallel loops via git worktrees
///   auto_merge: false  # Auto-merge worktree branches on completion
///   preflight:
///     enabled: false      # Opt-in: run preflight checks before `ralph run`
///     strict: false       # Treat warnings as failures
///     skip: ["telegram"]  # Skip specific checks by name
///   loop_naming:
///     format: human-readable  # or "timestamp" for legacy format
///     max_length: 50
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct FeaturesConfig {
    /// Whether parallel loops are enabled.
    ///
    /// When true (default), if another loop holds the lock, Ralph spawns
    /// a parallel loop in a git worktree. When false, Ralph errors instead.
    pub parallel: bool,

    /// Whether to automatically merge worktree branches on completion.
    ///
    /// When false (default), completed worktree loops queue for manual merge.
    /// When true, Ralph automatically merges the worktree branch into the
    /// main branch after a parallel loop completes.
    pub auto_merge: bool,

    /// Loop naming configuration for worktree branches.
    ///
    /// Controls how loop IDs are generated for parallel loops.
    /// Default uses human-readable format: `fix-header-swift-peacock`
    /// Legacy timestamp format: `ralph-YYYYMMDD-HHMMSS-XXXX`
    pub loop_naming: crate::loop_name::LoopNamingConfig,

    /// Preflight check configuration.
    pub preflight: PreflightConfig,
}

impl Default for FeaturesConfig {
    fn default() -> Self {
        Self {
            parallel: true,    // Parallel loops enabled by default
            auto_merge: false, // Auto-merge disabled by default for safety
            loop_naming: crate::loop_name::LoopNamingConfig::default(),
            preflight: PreflightConfig::default(),
        }
    }
}

impl Default for TuiConfig {
    fn default() -> Self {
        Self {
            prefix_key: "ctrl-a".to_string(),
        }
    }
}

impl TuiConfig {
    /// Parses the prefix_key string into KeyCode and KeyModifiers.
    /// Returns an error if the format is invalid.
    pub fn parse_prefix(
        &self,
    ) -> Result<(crossterm::event::KeyCode, crossterm::event::KeyModifiers), String> {
        use crossterm::event::{KeyCode, KeyModifiers};

        let parts: Vec<&str> = self.prefix_key.split('-').collect();
        if parts.len() != 2 {
            return Err(format!(
                "Invalid prefix_key format: '{}'. Expected format: 'ctrl-<key>' (e.g., 'ctrl-a', 'ctrl-b')",
                self.prefix_key
            ));
        }

        let modifier = match parts[0].to_lowercase().as_str() {
            "ctrl" => KeyModifiers::CONTROL,
            _ => {
                return Err(format!(
                    "Invalid modifier: '{}'. Only 'ctrl' is supported (e.g., 'ctrl-a')",
                    parts[0]
                ));
            }
        };

        let key_str = parts[1];
        if key_str.len() != 1 {
            return Err(format!(
                "Invalid key: '{}'. Expected a single character (e.g., 'a', 'b')",
                key_str
            ));
        }

        let key_char = key_str.chars().next().unwrap();
        let key_code = KeyCode::Char(key_char);

        Ok((key_code, modifier))
    }
}

/// Metadata for an event topic.
///
/// Defines what an event means, enabling auto-derived instructions for hats.
/// When a hat triggers on or publishes an event, this metadata is used to
/// generate appropriate behavior instructions.
///
/// Example:
/// ```yaml
/// events:
///   deploy.start:
///     description: "Deployment has been requested"
///     on_trigger: "Prepare artifacts, validate config, check dependencies"
///     on_publish: "Signal that deployment should begin"
/// ```
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct EventMetadata {
    /// Brief description of what this event represents.
    pub description: String,

    /// Instructions for a hat that triggers on (receives) this event.
    /// Describes what the hat should do when it receives this event.
    pub on_trigger: String,

    /// Instructions for a hat that publishes (emits) this event.
    /// Describes when/how the hat should emit this event.
    pub on_publish: String,
}

/// Backend configuration for a hat.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum HatBackend {
    // Order matters for serde untagged - most specific first
    /// Kiro agent with custom agent name and optional args.
    KiroAgent {
        #[serde(rename = "type")]
        backend_type: String,
        agent: String,
        #[serde(default)]
        args: Vec<String>,
    },
    /// Named backend with args (has `type` but no `agent`).
    NamedWithArgs {
        #[serde(rename = "type")]
        backend_type: String,
        #[serde(default)]
        args: Vec<String>,
    },
    /// Simple named backend (string form).
    Named(String),
    /// Custom backend with command and args.
    Custom {
        command: String,
        #[serde(default)]
        args: Vec<String>,
    },
}

impl HatBackend {
    /// Converts to CLI backend string for execution.
    pub fn to_cli_backend(&self) -> String {
        match self {
            HatBackend::Named(name) => name.clone(),
            HatBackend::NamedWithArgs { backend_type, .. } => backend_type.clone(),
            HatBackend::KiroAgent { backend_type, .. } => backend_type.clone(),
            HatBackend::Custom { .. } => "custom".to_string(),
        }
    }

    /// Backend name used to look up adapter settings (`adapters.<name>`) and the
    /// R13 per-worker timeout for this hat backend.
    ///
    /// `Named`, `NamedWithArgs`, and `KiroAgent` expose their declared backend
    /// name. `Custom` reduces to the command basename so an override keyed on the
    /// executable name still applies — `/usr/bin/codex` → `codex`, and a command
    /// with leading args `ollama run llama3` → `ollama`.
    pub fn settings_name(&self) -> String {
        match self {
            HatBackend::Named(name) => name.clone(),
            HatBackend::NamedWithArgs { backend_type, .. } => backend_type.clone(),
            HatBackend::KiroAgent { backend_type, .. } => backend_type.clone(),
            HatBackend::Custom { command, .. } => {
                let base_command = command.split_whitespace().next().unwrap_or(command);
                std::path::Path::new(base_command)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("custom")
                    .to_string()
            }
        }
    }

    /// Args the backend form carries itself (`args:` under `backend:`).
    pub fn args(&self) -> &[String] {
        match self {
            HatBackend::Named(_) => &[],
            HatBackend::NamedWithArgs { args, .. }
            | HatBackend::KiroAgent { args, .. }
            | HatBackend::Custom { args, .. } => args,
        }
    }
}

/// Configuration for a single hat.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HatConfig {
    /// Human-readable name for the hat.
    pub name: String,

    /// Short description of the hat's purpose (required).
    /// Used in the HATS table to help Ralph understand when to delegate to this hat.
    pub description: Option<String>,

    /// Events that trigger this hat to be worn.
    /// Per spec: "Hats define triggers — which events cause Ralph to wear this hat."
    #[serde(default)]
    pub triggers: Vec<String>,

    /// Topics this hat publishes.
    #[serde(default)]
    pub publishes: Vec<String>,

    /// Instructions prepended to prompts.
    #[serde(default)]
    pub instructions: String,

    /// Additional instruction fragments appended to `instructions`.
    ///
    /// Use with YAML anchors to share common instruction blocks across hats:
    /// ```yaml
    /// _verification: &verification |
    ///   ### Verification
    ///   ...
    ///
    /// hats:
    ///   architect:
    ///     instructions: |
    ///       ## ARCHITECT MODE
    ///       ...
    ///     extra_instructions:
    ///       - *verification
    /// ```
    #[serde(default)]
    pub extra_instructions: Vec<String>,

    /// Backend to use for this hat (inherits from cli.backend if not specified).
    #[serde(default)]
    pub backend: Option<HatBackend>,

    /// Custom args to append to the backend CLI when this hat is active.
    ///
    /// Accepts both `backend_args:` and shorthand `args:`.
    #[serde(default, alias = "args")]
    pub backend_args: Option<Vec<String>>,

    /// Reasoning effort for this hat (inherits `cli.effort` if not set).
    #[serde(default)]
    pub effort: Option<EffortLevel>,

    /// Model ID for this hat (inherits `cli.model` if not set).
    /// Mapped to the backend's model flag; an explicit model flag in
    /// `backend_args` or the hat backend's `args` wins.
    #[serde(default)]
    pub model: Option<String>,

    /// Default event to publish if hat forgets to write an event.
    #[serde(default)]
    pub default_publishes: Option<String>,

    /// Maximum number of times this hat may be activated in a single loop run.
    ///
    /// When the limit is exceeded, the orchestrator publishes `<hat_id>.exhausted`
    /// instead of activating the hat again.
    pub max_activations: Option<u32>,

    /// Per-hat scratchpad override. If None, inherits from core.scratchpad.
    /// Accepts both a plain string shorthand and a structured object.
    #[serde(default, deserialize_with = "deserialize_optional_scratchpad_config")]
    pub scratchpad: Option<ScratchpadConfig>,

    /// Tools the hat is not allowed to use.
    ///
    /// Injected as a TOOL RESTRICTIONS section in the prompt (soft enforcement).
    /// After each iteration, a file-modification audit checks compliance when
    /// `Edit` or `Write` are disallowed (hard enforcement via scope_violation event).
    #[serde(default)]
    pub disallowed_tools: Vec<String>,

    /// Execution timeout in seconds for this hat.
    ///
    /// Bounds wall-clock execution time for both sequential hat activations
    /// and individual wave workers. Defaults to the adapter-level timeout
    /// (typically 300s) if not set.
    #[serde(default)]
    pub timeout: Option<u32>,

    /// Maximum concurrent wave instances for this hat.
    ///
    /// When > 1, the loop runner spawns multiple backend instances in parallel
    /// for wave events targeting this hat. Default is 1 (sequential execution).
    #[serde(default = "default_concurrency")]
    pub concurrency: u32,

    /// Optional Tier 2 cap on wave items dispatched in a single wave activation.
    #[serde(default)]
    pub max_in_flight: Option<u32>,

    /// Optional Tier 2 per-stage effective token ceiling across wave workers.
    #[serde(default)]
    pub token_budget: Option<u64>,

    /// Optional Tier 2 per-stage wall-clock cap (seconds) for wave execution.
    #[serde(default)]
    pub wall_budget_secs: Option<u32>,

    /// Optional Tier 3 adaptive recruitment policy (`min` -> `max` on trigger).
    #[serde(default)]
    pub scale: Option<ScaleConfig>,

    /// Worker filesystem isolation mode (`auto`, `read_only`, `worktree`).
    #[serde(default)]
    pub isolation: IsolationMode,

    /// Topics that must have been seen before pending events for this hat
    /// dispatch it (fork-join barrier for parallel stages).
    #[serde(default)]
    pub requires_seen: Vec<String>,

    /// Aggregation configuration for this hat.
    ///
    /// When set, this hat acts as an aggregator — it buffers wave results and
    /// activates only when all correlated results have arrived (or timeout).
    /// Cannot be set on a hat with `concurrency > 1`.
    #[serde(default)]
    pub aggregate: Option<AggregateConfig>,

    /// Command to run instead of a model, which makes this a script hat.
    ///
    /// A string runs via `sh -c`; a list is an argv. The command publishes
    /// with `"$RALPH_BIN" emit`. Mutually exclusive with `instructions` and
    /// `extra_instructions`.
    #[serde(default)]
    pub run: Option<HatRun>,
}

fn default_concurrency() -> u32 {
    1
}

/// The command a script hat runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum HatRun {
    /// A shell command line, run via `sh -c`.
    Shell(String),
    /// An argv list: executable followed by its arguments.
    Argv(Vec<String>),
}

impl HatRun {
    /// The argv to spawn: `["sh", "-c", line]` for a shell line, the list as-is otherwise.
    pub fn argv(&self) -> Vec<String> {
        match self {
            HatRun::Shell(line) => vec!["sh".to_string(), "-c".to_string(), line.clone()],
            HatRun::Argv(argv) => argv.clone(),
        }
    }

    /// True when there is nothing to run: a blank shell line, an empty argv,
    /// or an argv whose executable is blank.
    pub fn is_empty(&self) -> bool {
        match self {
            HatRun::Shell(line) => line.trim().is_empty(),
            HatRun::Argv(argv) => argv.first().is_none_or(|exe| exe.trim().is_empty()),
        }
    }

    fn has_nul(&self) -> bool {
        match self {
            HatRun::Shell(line) => line.contains('\0'),
            HatRun::Argv(argv) => argv.iter().any(|arg| arg.contains('\0')),
        }
    }
}

/// Worker isolation mode for parallel wave workers and parallel hats.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IsolationMode {
    /// Resolves to `ReadOnly` when both `Edit` and `Write` are disallowed;
    /// otherwise keeps legacy shared-dir behavior with a validation warning on
    /// concurrent hats.
    #[default]
    Auto,
    /// Shared workspace with hard post-run git-status mutation guard.
    ReadOnly,
    /// Ephemeral git worktree per worker (`.worktrees/wave-<id>-<idx>`) with
    /// deterministic merge back and cleanup on completion or cancellation.
    Worktree,
}

/// Tier 3 response-threshold adaptive recruitment configuration (`hats.<id>.scale`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScaleConfig {
    /// Baseline active worker count.
    pub min: u32,
    /// Maximum active worker count when a recruitment trigger fires.
    pub max: u32,
    /// Integer thresholds that ramp workers from `min` to `max`.
    #[serde(default)]
    pub recruit_on: RecruitTrigger,
}

/// Recruitment triggers for [`ScaleConfig`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecruitTrigger {
    /// Ramp to `max` when pending wave items reach this count.
    pub pending_items: Option<u32>,
    /// Ramp to `max` when recent consecutive failures reach this count.
    pub failures: Option<u32>,
}

fn default_true() -> bool {
    true
}

/// Configuration for wave result aggregation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AggregateConfig {
    /// Aggregation mode and mode-specific options.
    #[serde(flatten)]
    pub mode: AggregateMode,

    /// Timeout in seconds for waiting on wave results.
    /// After this timeout, the aggregator activates with completed results.
    pub timeout: u32,
}

/// Aggregation mode for wave results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum AggregateMode {
    /// Wait for all wave instances to complete before activating the aggregator.
    WaitForAll,
    /// Complete as soon as `min` workers succeed or quorum becomes impossible.
    Quorum {
        /// Minimum successful workers required.
        min: u32,
        /// Immediately terminate remaining workers via group SIGKILL on early exit.
        #[serde(default = "default_true")]
        cancel_remaining: bool,
    },
    /// Run deterministic argv `gate` inside each completed worker's cwd/worktree
    /// and accept the first exit-0 winner.
    FirstVerified {
        /// Argv list (no shell interpolation).
        gate: Vec<String>,
        /// Immediately terminate sibling workers once a verified winner is found.
        #[serde(default = "default_true")]
        cancel_remaining: bool,
    },
    /// Cross-inhibition stop-signal: the first rejection/veto or worker failure
    /// immediately cancels remaining siblings and delivers the veto finding.
    VetoOnFail {
        /// Immediately terminate sibling workers on the first veto/failure.
        #[serde(default = "default_true")]
        cancel_remaining: bool,
    },
}

impl HatConfig {
    /// True when this hat runs a command instead of a model.
    pub fn is_script(&self) -> bool {
        self.run.is_some()
    }

    /// True when `disallowed_tools` forbids both `Edit` and `Write`.
    pub fn is_read_only_tools(&self) -> bool {
        let has_edit = self
            .disallowed_tools
            .iter()
            .any(|t| t.eq_ignore_ascii_case("edit"));
        let has_write = self
            .disallowed_tools
            .iter()
            .any(|t| t.eq_ignore_ascii_case("write"));
        has_edit && has_write
    }

    /// Resolves `isolation: auto` into `ReadOnly` when `Edit` and `Write` are
    /// disallowed; returns explicit `ReadOnly` / `Worktree` unchanged.
    pub fn effective_isolation(&self) -> IsolationMode {
        match self.isolation {
            IsolationMode::Auto if self.is_read_only_tools() => IsolationMode::ReadOnly,
            other => other,
        }
    }

    /// Converts trigger strings to Topic objects.
    pub fn trigger_topics(&self) -> Vec<Topic> {
        self.triggers.iter().map(|s| Topic::new(s)).collect()
    }

    /// Converts publish strings to Topic objects.
    pub fn publish_topics(&self) -> Vec<Topic> {
        self.publishes.iter().map(|s| Topic::new(s)).collect()
    }
}

/// RObot communication channel.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RobotMode {
    /// Use the Telegram-backed RObot service.
    #[default]
    Telegram,
    /// Use JSON files in `.ralph/api/` for API-driven interaction.
    Web,
}

impl RobotMode {
    /// Returns true when the Telegram service should be used.
    pub fn is_telegram(self) -> bool {
        matches!(self, Self::Telegram)
    }

    /// Returns true when the file-backed web service should be used.
    pub fn is_web(self) -> bool {
        matches!(self, Self::Web)
    }
}

/// RObot (Ralph-Orchestrator bot) configuration.
///
/// Enables bidirectional communication between AI agents and humans
/// during orchestration loops. When enabled, agents can emit `human.interact`
/// events to request clarification (blocking the loop), and humans can
/// send proactive guidance.
///
/// Example configuration:
/// ```yaml
/// RObot:
///   enabled: true
///   mode: telegram
///   timeout_seconds: 300
///   checkin_interval_seconds: 120  # Optional: send status every 2 min
///   telegram:
///     bot_token: "..."  # Or set RALPH_TELEGRAM_BOT_TOKEN env var
/// ```
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RobotConfig {
    /// Whether the RObot is enabled.
    #[serde(default)]
    pub enabled: bool,

    /// Communication channel to use. Defaults to Telegram for existing configs.
    #[serde(default)]
    pub mode: RobotMode,

    /// Timeout in seconds for waiting on human responses.
    /// Required when enabled (no default — must be explicit).
    /// A value of 0 means wait indefinitely.
    pub timeout_seconds: Option<u64>,

    /// Interval in seconds between periodic check-in messages sent via Telegram.
    /// When set, Ralph sends a status message every N seconds so the human
    /// knows it's still working. If `None`, no check-ins are sent.
    pub checkin_interval_seconds: Option<u64>,

    /// Telegram bot configuration.
    #[serde(default)]
    pub telegram: Option<TelegramBotConfig>,
}

impl RobotConfig {
    /// Validates the RObot config. Returns an error if enabled but misconfigured.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if !self.enabled {
            return Ok(());
        }

        if self.timeout_seconds.is_none() {
            return Err(ConfigError::RobotMissingField {
                field: "RObot.timeout_seconds".to_string(),
                hint: "timeout_seconds is required when RObot is enabled".to_string(),
            });
        }

        // Telegram mode needs a bot token from config, keychain, or env var.
        if self.mode.is_telegram() && self.resolve_bot_token().is_none() {
            return Err(ConfigError::RobotMissingField {
                field: "RObot.telegram.bot_token".to_string(),
                hint: "Run `ralph bot onboard --telegram`, set RALPH_TELEGRAM_BOT_TOKEN env var, or set RObot.telegram.bot_token in config"
                    .to_string(),
            });
        }

        Ok(())
    }

    /// Resolves the bot token from multiple sources.
    ///
    /// Resolution order (highest to lowest priority):
    /// 1. `RALPH_TELEGRAM_BOT_TOKEN` environment variable
    /// 2. `RObot.telegram.bot_token` in config file (explicit project override)
    /// 3. OS keychain (service: "ralph", user: "telegram-bot-token")
    pub fn resolve_bot_token(&self) -> Option<String> {
        // 1. Env var (highest priority)
        let env_token = std::env::var("RALPH_TELEGRAM_BOT_TOKEN").ok();
        let config_token = self
            .telegram
            .as_ref()
            .and_then(|telegram| telegram.bot_token.clone());

        if cfg!(test) {
            return env_token.or(config_token);
        }

        env_token
            // 2. Config file (explicit override)
            .or(config_token)
            // 3. OS keychain (best effort)
            .or_else(|| {
                std::panic::catch_unwind(|| {
                    keyring::Entry::new("ralph", "telegram-bot-token")
                        .ok()
                        .and_then(|e| e.get_password().ok())
                })
                .ok()
                .flatten()
            })
    }

    /// Resolves the custom Telegram API URL from multiple sources.
    ///
    /// Resolution order (highest to lowest priority):
    /// 1. `RALPH_TELEGRAM_API_URL` environment variable
    /// 2. `RObot.telegram.api_url` in config file
    pub fn resolve_api_url(&self) -> Option<String> {
        std::env::var("RALPH_TELEGRAM_API_URL").ok().or_else(|| {
            self.telegram
                .as_ref()
                .and_then(|telegram| telegram.api_url.clone())
        })
    }
}

/// Telegram bot configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelegramBotConfig {
    /// Bot token. Optional if `RALPH_TELEGRAM_BOT_TOKEN` env var is set.
    pub bot_token: Option<String>,

    /// Custom Telegram Bot API URL. Optional; when set, all API requests
    /// are sent to this URL instead of the default `https://api.telegram.org`.
    /// Useful for targeting a local mock server (e.g., `telegram-test-api`)
    /// in CI/CD. Can also be set via `RALPH_TELEGRAM_API_URL` env var.
    pub api_url: Option<String>,
}

/// An event gate: evidence an event must carry before it is routed.
///
/// ```yaml
/// gates:
///   - event: "review.ready"
///     requires:
///       - field: tests
///         status: passed
///       - command: ["cargo", "test"]
///         timeout: 300
///     blocked: "review.blocked"
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateConfig {
    /// Topic this gate applies to.
    pub event: String,

    /// Requirements, evaluated in order; the first failure stops evaluation.
    #[serde(default)]
    pub requires: Vec<GateRequirement>,

    /// Topic published instead of `event` when the gate fails.
    /// Defaults to `<prefix>.blocked` (`merge.done` -> `merge.blocked`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked: Option<String>,
}

impl GateConfig {
    /// Topic published when this gate fails.
    pub fn blocked_topic(&self) -> String {
        if let Some(blocked) = &self.blocked {
            return blocked.clone();
        }
        match self.event.rsplit_once('.') {
            Some((prefix, _)) => format!("{prefix}.blocked"),
            None => format!("{}.blocked", self.event),
        }
    }
}

/// One requirement of a gate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum GateRequirement {
    /// A payload field check (presence, status, bounds, or commit verification).
    Field(FieldRequirement),
    /// A command Ralph runs; exit 0 passes.
    Command(CommandRequirement),
}

/// Payload field requirement: `field: k` plus optional `status`, `min`/`max`, `verify`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldRequirement {
    /// Payload key that must be present with a non-vacuous value.
    pub field: String,

    /// Required status word (for example `passed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,

    /// Inclusive lower bound; the value must parse as a number (trailing `%` allowed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,

    /// Inclusive upper bound; the value must parse as a number (trailing `%` allowed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,

    /// Verification Ralph performs itself on the value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify: Option<FieldVerify>,
}

/// `verify:` on a field requirement: `verify: commit` or
/// `verify: { commit: { reachable_from: "HEAD", new: false } }`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum FieldVerify {
    /// Shorthand keyword form (`verify: commit`).
    Keyword(VerifyKeyword),
    /// Table form with options.
    Commit {
        /// Commit verification options.
        commit: CommitVerify,
    },
}

impl FieldVerify {
    /// Commit verification options, with defaults applied for the keyword form.
    pub fn commit(&self) -> CommitVerify {
        match self {
            FieldVerify::Keyword(VerifyKeyword::Commit) => CommitVerify::default(),
            FieldVerify::Commit { commit } => commit.clone(),
        }
    }
}

/// Keyword verifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VerifyKeyword {
    /// The value must be a commit.
    Commit,
}

/// Options for commit verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CommitVerify {
    /// Ref the commit must be reachable from.
    pub reachable_from: String,

    /// Require the commit to be new: not reachable from the HEAD recorded at iteration start.
    pub new: bool,
}

impl Default for CommitVerify {
    fn default() -> Self {
        Self {
            reachable_from: "HEAD".to_string(),
            new: true,
        }
    }
}

/// Command requirement: Ralph runs the argv and it must exit 0.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandRequirement {
    /// Command argv (`command[0]` executable + args).
    pub command: Vec<String>,

    /// Timeout in seconds (defaults to 300).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
}

/// Configuration errors.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("YAML parse error: {0}")]
    Yaml(#[from] serde_yaml::Error),

    #[error(
        "Ambiguous routing: trigger '{trigger}' is claimed by both '{hat1}' and '{hat2}'.\nFix: ensure only one hat claims this trigger or delegate with a new event.\nSee: docs/reference/troubleshooting.md#ambiguous-routing"
    )]
    AmbiguousRouting {
        trigger: String,
        hat1: String,
        hat2: String,
    },

    #[error(
        "Mutually exclusive fields: '{field1}' and '{field2}' cannot both be specified.\nFix: remove one field or split into separate configs.\nSee: docs/reference/troubleshooting.md#mutually-exclusive-fields"
    )]
    MutuallyExclusive { field1: String, field2: String },

    #[error("Invalid completion_promise: must be non-empty and non-whitespace")]
    InvalidCompletionPromise,

    #[error(
        "Custom backend requires a command.\nFix: set 'cli.command' in your config (or run `ralph init --backend custom`).\nSee: docs/reference/troubleshooting.md#custom-backend-command"
    )]
    CustomBackendRequiresCommand,

    #[error(
        "Reserved trigger '{trigger}' used by hat '{hat}' - task.start and task.resume are reserved for Ralph (the coordinator). Use a delegated event like 'work.start' instead.\nSee: docs/reference/troubleshooting.md#reserved-trigger"
    )]
    ReservedTrigger { trigger: String, hat: String },

    #[error(
        "Hat '{hat}' is missing required 'description' field - add a short description of the hat's purpose.\nSee: docs/reference/troubleshooting.md#missing-hat-description"
    )]
    MissingDescription { hat: String },

    #[error(
        "RObot config error: {field} - {hint}\nSee: docs/reference/troubleshooting.md#robot-config"
    )]
    RobotMissingField { field: String, hint: String },

    #[error(
        "Invalid hooks phase-event '{phase_event}'. Supported v1 phase-events: pre.loop.start, post.loop.start, pre.iteration.start, post.iteration.start, pre.plan.created, post.plan.created, pre.human.interact, post.human.interact, pre.loop.complete, post.loop.complete, pre.loop.error, post.loop.error.\nFix: use one of the supported keys under hooks.events."
    )]
    InvalidHookPhaseEvent { phase_event: String },

    #[error(
        "Hook config validation error at '{field}': {message}\nSee: specs/add-hooks-to-ralph-orchestrator-lifecycle/design.md#hookspec-fields-v1"
    )]
    HookValidation { field: String, message: String },

    #[error(
        "Unsupported hooks field '{field}' for v1. {reason}\nSee: specs/add-hooks-to-ralph-orchestrator-lifecycle/design.md#out-of-scope-v1-non-goals"
    )]
    UnsupportedHookField { field: String, reason: String },

    #[error(
        "Invalid config key 'project'. Use 'core' instead (e.g. 'core.specs_dir' instead of 'project.specs_dir').\nSee: docs/guide/configuration.md"
    )]
    DeprecatedProjectKey,

    #[error(
        "Hat '{hat}' has invalid concurrency: {value}. Must be >= 1.\nFix: set 'concurrency' to 1 or higher."
    )]
    InvalidConcurrency { hat: String, value: u32 },

    #[error(
        "Hat '{hat}' has both 'aggregate' and 'concurrency > 1'. An aggregator hat cannot also be a concurrent worker.\nFix: remove 'aggregate' or set 'concurrency' to 1."
    )]
    AggregateOnConcurrentHat { hat: String },

    #[error("Invalid swarm configuration for '{field}': {message}.")]
    InvalidSwarmConfig { field: String, message: String },

    #[error(
        "Hat '{hat}' sets 'concurrency > 1' with 'isolation: read_only' without disallowing both Edit and Write.\nFix: add 'disallowed_tools: [Edit, Write]' or set 'isolation: worktree'."
    )]
    ReadOnlyConcurrentWriter { hat: String },

    #[error(
        "Trigger '{trigger}' is shared by multiple non-isolated writer hats ({hats}) under allow_parallel_hats.\nFix: keep at most one shared-directory writer per trigger, mark read-only hats with 'isolation: read_only' + 'disallowed_tools: [Edit, Write]', or set 'isolation: worktree'."
    )]
    UnsafeParallelHatOverlap { trigger: String, hats: String },

    #[error(
        "Unknown global backend '{backend}'. Valid backends: {valid_names}.\nFix: set 'cli.backend' to one of the listed names, 'auto', or 'custom'.\nSee: docs/guide/configuration.md"
    )]
    UnknownGlobalBackend {
        backend: String,
        valid_names: String,
    },

    #[error(
        "Unknown agent_priority entry '{entry}'. Valid backends: {valid_names}.\nFix: keep only catalogued backend names in 'agent_priority'.\nSee: docs/guide/configuration.md"
    )]
    UnknownPriorityEntry { entry: String, valid_names: String },

    #[error(
        "Unknown adapter override '{key}'. Valid override keys: {valid_names}.\nFix: rename the key under 'adapters' to a catalogued backend or 'custom'.\nSee: docs/guide/configuration.md"
    )]
    UnknownAdapterOverride { key: String, valid_names: String },

    #[error(
        "Hat '{hat}' uses unknown backend '{backend}'. Valid backends: {valid_names}.\nFix: set the hat 'backend' to a catalogued name, a Kiro agent form, or a custom command.\nSee: docs/guide/configuration.md"
    )]
    UnknownHatBackend {
        hat: String,
        backend: String,
        valid_names: String,
    },

    #[error(
        "Hat '{hat}' has Kiro backend type '{backend_type}'. Supported Kiro modes: kiro, kiro-acp.\nFix: set 'type' to 'kiro' or 'kiro-acp'.\nSee: docs/guide/configuration.md"
    )]
    InvalidKiroBackendType { hat: String, backend_type: String },

    #[error(
        "More than one gate is declared for event '{event}'.\nFix: merge their 'requires' lists into a single gate.\nSee: docs/guide/configuration.md"
    )]
    DuplicateGate { event: String },

    #[error(
        "Gate for event '{event}' has a 'command' requirement with an empty argv.\nFix: give the command an executable, e.g. command: [\"cargo\", \"test\"].\nSee: docs/guide/configuration.md"
    )]
    EmptyGateCommand { event: String },

    #[error(
        "Gate for event '{event}' has a NUL byte in its '{field}' value, which cannot be passed to a process.\nFix: remove the \\0 escape from the value.\nSee: docs/guide/configuration.md"
    )]
    GateValueHasNul { event: String, field: String },

    #[error(
        "Gate for event '{event}' publishes '{blocked}' when it fails, {why}.\nFix: set 'blocked' to a distinct topic, e.g. blocked: \"{event}.rejected\".\nSee: docs/guide/configuration.md"
    )]
    GateBlockedTopic {
        event: String,
        blocked: String,
        why: String,
    },

    #[error(
        "Hat '{hat}' sets both 'run' and '{field}'. A script hat runs its command instead of a model, so it has no prompt.\nFix: remove '{field}', or remove 'run' to make it a model hat.\nSee: docs/guide/configuration.md"
    )]
    ScriptHatWithInstructions { hat: String, field: String },

    #[error(
        "fragments[{index}].hats names script hat '{hat}'. A script hat runs its command instead of a model, so it has no prompt for fragments to extend.\nFix: remove '{hat}' from fragments[{index}].hats, or remove 'run' from the hat to make it a model hat.\nSee: docs/guide/configuration.md"
    )]
    ScriptHatInFragment { hat: String, index: usize },

    #[error(
        "fragments[{index}] is invalid: {reason}.\nFix: correct fragments[{index}] in your config.\nSee: docs/guide/configuration.md"
    )]
    InvalidFragment { index: usize, reason: String },

    #[error(
        "Hat '{hat}' sets 'run' with concurrency {value}. Script hats run one command at a time.\nFix: remove 'concurrency' (or set it to 1).\nSee: docs/guide/configuration.md"
    )]
    ScriptHatConcurrency { hat: String, value: u32 },

    #[error(
        "Hat '{hat}' has an empty 'run' command.\nFix: give it a command line, e.g. run: \"sh scripts/step.sh\", or an argv list, e.g. run: [\"sh\", \"scripts/step.sh\"].\nSee: docs/guide/configuration.md"
    )]
    EmptyScriptHatRun { hat: String },

    #[error(
        "Hat '{hat}' has a NUL byte in its 'run' command, which cannot be passed to a process.\nFix: remove the \\0 escape from the command.\nSee: docs/guide/configuration.md"
    )]
    ScriptHatRunHasNul { hat: String },

    #[error(
        "Hat '{hat}' sets 'run' and default_publishes: \"{promise}\", the completion promise. Ralph never completes from a default event, so the script would rerun until the loop goes stale.\nFix: have the script emit it (\"$RALPH_BIN\" emit {promise} \"<summary>\"), or default to another topic.\nSee: docs/guide/configuration.md"
    )]
    ScriptHatDefaultCompletion { hat: String, promise: String },

    #[error(
        "event_loop.max_script_runs is 0, which would stop every loop before its first iteration.\nFix: set it to at least 1 (the default is 500).\nSee: docs/guide/configuration.md"
    )]
    InvalidMaxScriptRuns,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn validate_yaml(yaml: &str) -> Result<Vec<ConfigWarning>, ConfigError> {
        serde_yaml::from_str::<RalphConfig>(yaml)
            .unwrap()
            .validate()
    }

    fn validate_parsed_yaml(yaml: &str) -> Result<Vec<ConfigWarning>, ConfigError> {
        RalphConfig::parse_yaml(yaml).unwrap().validate()
    }

    #[test]
    fn test_default_config() {
        let config = RalphConfig::default();
        // Default config has no custom hats (uses default planner+builder)
        assert!(config.hats.is_empty());
        assert_eq!(config.event_loop.max_iterations, 100);
        assert_eq!(config.event_loop.prompt_file, "PROMPT.md");
        assert_eq!(config.event_loop.prompt, None);
        assert_eq!(config.tui.prefix_key, "ctrl-a");
        assert!(!config.features.auto_merge);
        assert!(!config.verbose);
        assert!(!config.features.preflight.enabled);
        assert!(!config.features.preflight.strict);
        assert!(config.features.preflight.skip.is_empty());
    }

    #[test]
    fn test_resolve_context_window_explicit_override_wins() {
        let mut config = RalphConfig::default();
        config.cli.backend = "claude".to_string();
        config.event_loop.context_window_tokens = Some(1_000_000);
        assert_eq!(resolve_context_window(&config), 1_000_000);
    }

    #[test]
    fn test_resolve_context_window_claude_default() {
        let mut config = RalphConfig::default();
        config.cli.backend = "claude".to_string();
        config.event_loop.context_window_tokens = None;
        assert_eq!(resolve_context_window(&config), 200_000);
    }

    #[test]
    fn test_resolve_context_window_pi_default() {
        let mut config = RalphConfig::default();
        config.cli.backend = "pi".to_string();
        config.event_loop.context_window_tokens = None;
        assert_eq!(resolve_context_window(&config), 200_000);
    }

    #[test]
    fn test_resolve_context_window_unknown_backend_is_zero() {
        let mut config = RalphConfig::default();
        config.cli.backend = "gemini".to_string();
        config.event_loop.context_window_tokens = None;
        assert_eq!(resolve_context_window(&config), 0);
    }

    #[test]
    fn test_resolve_context_window_override_beats_unknown_backend() {
        // Explicit override wins even for backends without a default window.
        let mut config = RalphConfig::default();
        config.cli.backend = "kiro".to_string();
        config.event_loop.context_window_tokens = Some(128_000);
        assert_eq!(resolve_context_window(&config), 128_000);
    }

    #[test]
    fn test_resolve_context_window_for_effective_hat_backend() {
        let mut config = RalphConfig::default();
        config.cli.backend = "kiro".to_string();
        config.event_loop.context_window_tokens = None;

        assert_eq!(resolve_context_window(&config), 0);
        assert_eq!(resolve_context_window_for_backend(&config, "pi"), 200_000);
        assert_eq!(
            resolve_context_window_for_backend(&config, "claude"),
            200_000
        );
        assert_eq!(
            resolve_context_window_for_backend(&config, "agy"),
            1_000_000
        );
        assert_eq!(
            resolve_context_window_for_backend(&config, "antigravity"),
            1_000_000
        );
        assert_eq!(resolve_context_window_for_backend(&config, "gemini"), 0);

        config.event_loop.context_window_tokens = Some(1_000_000);
        assert_eq!(
            resolve_context_window_for_backend(&config, "gemini"),
            1_000_000
        );
    }

    #[test]
    fn test_parse_yaml_with_custom_hats() {
        let yaml = r#"
event_loop:
  prompt_file: "TASK.md"
  completion_promise: "DONE"
  max_iterations: 50
cli:
  backend: "claude"
hats:
  implementer:
    name: "Implementer"
    triggers: ["task.*", "review.done"]
    publishes: ["impl.done"]
    instructions: "You are the implementation agent."
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        // Custom hats are defined
        assert_eq!(config.hats.len(), 1);
        assert_eq!(config.event_loop.prompt_file, "TASK.md");

        let hat = config.hats.get("implementer").unwrap();
        assert_eq!(hat.triggers.len(), 2);
    }

    #[test]
    fn test_preflight_config_deserialize() {
        let yaml = r#"
features:
  preflight:
    enabled: true
    strict: true
    skip: ["telegram", "git"]
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(config.features.preflight.enabled);
        assert!(config.features.preflight.strict);
        assert_eq!(
            config.features.preflight.skip,
            vec!["telegram".to_string(), "git".to_string()]
        );
    }

    #[test]
    fn test_parse_yaml_v1_format() {
        // V1 flat format - identical to Python v1.x config
        let yaml = r#"
agent: gemini
prompt_file: "TASK.md"
completion_promise: "RALPH_DONE"
max_iterations: 75
max_runtime: 7200
max_cost: 10.0
verbose: true
"#;
        let mut config: RalphConfig = serde_yaml::from_str(yaml).unwrap();

        // Before normalization, v2 fields have defaults
        assert_eq!(config.cli.backend, "claude"); // default
        assert_eq!(config.event_loop.max_iterations, 100); // default

        // Normalize v1 -> v2
        config.normalize();

        // After normalization, v2 fields have v1 values
        assert_eq!(config.cli.backend, "gemini");
        assert_eq!(config.event_loop.prompt_file, "TASK.md");
        assert_eq!(config.event_loop.completion_promise, "RALPH_DONE");
        assert_eq!(config.event_loop.max_iterations, 75);
        assert_eq!(config.event_loop.max_runtime_seconds, 7200);
        assert_eq!(config.event_loop.max_cost_usd, Some(10.0));
        assert!(config.verbose);
    }

    #[test]
    fn test_agent_priority() {
        let yaml = r"
agent: auto
agent_priority: [gemini, claude, codex]
";
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        let priority = config.get_agent_priority();
        assert_eq!(priority, vec!["gemini", "claude", "codex"]);
    }

    #[test]
    fn test_default_agent_priority() {
        let config = RalphConfig::default();
        let priority = config.get_agent_priority();
        // The legacy five-name stale default is replaced by the full catalog order.
        assert_eq!(priority, crate::backend::default_priority());
        assert_eq!(
            priority,
            vec![
                "claude",
                "kiro",
                "kiro-acp",
                "gemini",
                "agy",
                "antigravity",
                "codex",
                "forge",
                "amp",
                "copilot",
                "opencode",
                "pi",
                "roo",
                "omp",
            ]
        );
    }

    #[test]
    fn test_validate_deferred_features() {
        let yaml = r"
archive_prompts: true
enable_metrics: true
";
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        let warnings = config.validate().unwrap();

        assert_eq!(warnings.len(), 2);
        assert!(warnings
            .iter()
            .any(|w| matches!(w, ConfigWarning::DeferredFeature { field, .. } if field == "archive_prompts")));
        assert!(warnings
            .iter()
            .any(|w| matches!(w, ConfigWarning::DeferredFeature { field, .. } if field == "enable_metrics")));
    }

    #[test]
    fn test_validate_dropped_fields() {
        let yaml = r#"
max_tokens: 4096
retry_delay: 5
adapters:
  claude:
    tool_permissions: ["read", "write"]
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        let warnings = config.validate().unwrap();

        // max_tokens, retry_delay, and adapter tool_permissions are flagged as dropped.
        assert!(warnings.iter().any(
            |w| matches!(w, ConfigWarning::DroppedField { field, .. } if field == "max_tokens")
        ));
        assert!(warnings.iter().any(
            |w| matches!(w, ConfigWarning::DroppedField { field, .. } if field == "retry_delay")
        ));
        assert!(warnings
            .iter()
            .any(|w| matches!(w, ConfigWarning::DroppedField { field, .. } if field == "adapters.*.tool_permissions")));
        // Setting `adapters.claude` also triggers the one-time Claude-fallback
        // migration notice (pi/roo/copilot/opencode now resolve to adapters.default).
        assert!(
            warnings
                .iter()
                .any(|w| matches!(w, ConfigWarning::ClaudeFallbackMigration { .. }))
        );
    }

    const SUPPRESSED_FEATURES: &str = r"
_suppress_warnings: true
archive_prompts: true
max_tokens: 4096
";

    #[test]
    fn test_suppress_warnings() {
        let config: RalphConfig = serde_yaml::from_str(SUPPRESSED_FEATURES).unwrap();
        let warnings = config.validate().unwrap();

        // All warnings should be suppressed
        assert!(warnings.is_empty());
    }

    #[test]
    fn test_adapter_settings() {
        let yaml = r"
adapters:
  claude:
    timeout: 600
    enabled: true
  gemini:
    timeout: 300
    enabled: false
";
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();

        let claude = config.adapter_settings("claude");
        assert_eq!(claude.timeout, 600);
        assert!(claude.enabled);

        let gemini = config.adapter_settings("gemini");
        assert_eq!(gemini.timeout, 300);
        assert!(!gemini.enabled);
    }

    // ---- Step 1 TR3: generic AdaptersConfig (default + flattened overrides) ----

    const CLAUDE_TIMEOUT_OVERRIDE: &str = r"
adapters:
  claude:
    timeout: 999
";

    #[test]
    fn test_adapter_settings_default_for_unconfigured_backend() {
        // Pi has no override and must NOT inherit Claude — it resolves to default (300s).
        let config: RalphConfig = serde_yaml::from_str(CLAUDE_TIMEOUT_OVERRIDE).unwrap();
        let pi = config.adapter_settings("pi");
        assert_eq!(
            pi.timeout, 300,
            "unconfigured backend must use adapters.default, not inherit claude"
        );
        assert!(pi.enabled);
        // Claude override is still honored for claude itself.
        assert_eq!(config.adapter_settings("claude").timeout, 999);
    }

    #[test]
    fn test_adapter_settings_override_keys_visible_via_flatten() {
        // pi/roo/copilot/opencode overrides used to be silently dropped; flatten
        // makes them visible (later tests confirm unknown keys are rejected).
        let yaml = r"
adapters:
  pi:
    timeout: 120
  roo:
    timeout: 240
    enabled: false
";
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.adapter_settings("pi").timeout, 120);
        assert_eq!(config.adapter_settings("roo").timeout, 240);
        assert!(!config.adapter_settings("roo").enabled);
    }

    #[test]
    fn test_adapter_settings_cover_every_catalog_backend() {
        // Catalog conformance matrix — settings surface (TR#11). The generic
        // `adapters.default` + flattened `overrides` design must give EVERY
        // catalogued backend a settings surface with no per-backend
        // special-casing: a future catalogued backend inherits
        // `adapters.default` automatically and honors its own override key. This
        // is the settings cell of the matrix whose construction / interactive /
        // detection / help cells live in `ralph-adapters::cli_backend`.
        use crate::backend;

        // 1) Unconfigured: every catalogued backend inherits `adapters.default`.
        let yaml = "adapters:\n  default:\n    timeout: 314\n";
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        for metadata in backend::iter() {
            assert_eq!(
                config.adapter_settings(metadata.id).timeout,
                314,
                "unconfigured {} should inherit adapters.default",
                metadata.id
            );
        }

        // 2) An override keyed by ANY catalogued backend id is honored (not
        // silently dropped), proving the surface is keyed by catalog id, not a
        // hand list. Distinct timeouts detect a missing or colliding key.
        let mut yaml = String::from("adapters:\n  default:\n    timeout: 314\n");
        for (i, metadata) in backend::iter().enumerate() {
            yaml.push_str(&format!("  {}:\n    timeout: {}\n", metadata.id, 400 + i));
        }
        let config: RalphConfig = serde_yaml::from_str(&yaml).unwrap();
        for (i, metadata) in backend::iter().enumerate() {
            assert_eq!(
                config.adapter_settings(metadata.id).timeout,
                400 + i as u64,
                "override for {} must be honored",
                metadata.id
            );
        }
    }

    // ---- Step 1 TR5: R13 per-worker timeout resolution ----

    #[test]
    fn test_per_worker_timeout_hat_timeout_wins() {
        // Active hat.timeout overrides the backend's own override (999s) and the
        // default (300s).
        let config: RalphConfig = serde_yaml::from_str(CLAUDE_TIMEOUT_OVERRIDE).unwrap();
        assert_eq!(config.per_worker_timeout_secs(Some(50), "claude"), 50);
    }

    #[test]
    fn test_per_worker_timeout_uses_backend_override_when_hat_timeout_absent() {
        // No hat.timeout → the backend's own override (claude=999), not default.
        let config: RalphConfig = serde_yaml::from_str(CLAUDE_TIMEOUT_OVERRIDE).unwrap();
        assert_eq!(config.per_worker_timeout_secs(None, "claude"), 999);
    }

    #[test]
    fn test_per_worker_timeout_uses_default_then_builtin_300() {
        // pi has no override → adapters.default, which itself defaults to 300s.
        let config: RalphConfig = serde_yaml::from_str(CLAUDE_TIMEOUT_OVERRIDE).unwrap();
        assert_eq!(config.per_worker_timeout_secs(None, "pi"), 300);

        // A non-default `adapters.default.timeout` is honored for unconfigured backends.
        let yaml_with_default = r"
adapters:
  default:
    timeout: 450
";
        let config_default: RalphConfig = serde_yaml::from_str(yaml_with_default).unwrap();
        assert_eq!(config_default.per_worker_timeout_secs(None, "pi"), 450);
    }

    #[test]
    fn test_hat_backend_settings_name() {
        // Declared names pass through for every named variant.
        assert_eq!(
            HatBackend::Named("claude".to_string()).settings_name(),
            "claude"
        );
        assert_eq!(
            HatBackend::NamedWithArgs {
                backend_type: "gemini".to_string(),
                args: vec![],
            }
            .settings_name(),
            "gemini"
        );
        assert_eq!(
            HatBackend::KiroAgent {
                backend_type: "kiro".to_string(),
                agent: "agent-1".to_string(),
                args: vec![],
            }
            .settings_name(),
            "kiro"
        );
        // Custom uses the command basename so an override keyed on the executable
        // name still applies.
        assert_eq!(
            HatBackend::Custom {
                command: "ollama".to_string(),
                args: vec![],
            }
            .settings_name(),
            "ollama"
        );
        // Commands with leading args keep only the program name.
        assert_eq!(
            HatBackend::Custom {
                command: "ollama run llama3".to_string(),
                args: vec![],
            }
            .settings_name(),
            "ollama"
        );
        // Absolute/relative paths reduce to the file name.
        assert_eq!(
            HatBackend::Custom {
                command: "/usr/bin/codex".to_string(),
                args: vec![],
            }
            .settings_name(),
            "codex"
        );
    }

    // ---- Step 1 TR4: validation overhaul (correctness runs even if suppressed) ----

    #[test]
    fn test_validate_rejects_unknown_global_backend() {
        let yaml = r"
cli:
  backend: ompp
";
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        match config.validate().unwrap_err() {
            ConfigError::UnknownGlobalBackend {
                backend,
                valid_names,
            } => {
                assert_eq!(backend, "ompp");
                assert!(!valid_names.is_empty(), "valid_names must be non-empty");
                // The actionable list must name a catalogued backend plus selectors.
                assert!(
                    valid_names.contains("claude"),
                    "valid_names should list claude: {valid_names}"
                );
                assert!(
                    valid_names.contains("roo"),
                    "valid_names should list roo: {valid_names}"
                );
                assert!(
                    valid_names.contains("auto"),
                    "valid_names should list the auto selector: {valid_names}"
                );
            }
            other => panic!("expected UnknownGlobalBackend, got {other:?}"),
        }
    }

    #[test]
    fn test_validate_accepts_selectors_and_named_backends() {
        for yaml in [
            r"cli: { backend: auto }",
            r"cli: { backend: custom, command: my-tool }",
            r"cli: { backend: roo }",
        ] {
            let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
            assert!(config.validate().is_ok(), "should accept: {yaml}");
        }
    }

    #[test]
    fn test_validate_rejects_unknown_agent_priority() {
        let yaml = r"
agent_priority: [claude, bogus]
";
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        match config.validate().unwrap_err() {
            ConfigError::UnknownPriorityEntry { entry, valid_names } => {
                assert_eq!(entry, "bogus");
                assert!(!valid_names.is_empty(), "valid_names must be non-empty");
                assert!(
                    valid_names.contains("roo"),
                    "valid_names should list roo: {valid_names}"
                );
            }
            other => panic!("expected UnknownPriorityEntry, got {other:?}"),
        }
    }

    #[test]
    fn test_validate_rejects_unknown_adapter_override() {
        let yaml = r"
adapters:
  bogusbackend:
    timeout: 300
";
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        let err = config.validate().unwrap_err();
        assert!(matches!(
            err,
            ConfigError::UnknownAdapterOverride { ref key, .. } if key == "bogusbackend"
        ));
    }

    #[test]
    fn test_validate_accepts_custom_and_catalogued_overrides() {
        let yaml = r"
adapters:
  custom:
    timeout: 200
  roo:
    timeout: 100
";
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(config.validate().is_ok());
    }

    #[test]
    fn test_validate_rejects_unknown_hat_backend_named() {
        let yaml = r#"
hats:
  builder:
    name: "Builder"
    description: "x"
    backend: "ompp"
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        let err = config.validate().unwrap_err();
        assert!(matches!(
            err,
            ConfigError::UnknownHatBackend { ref backend, .. } if backend == "ompp"
        ));
    }

    #[test]
    fn test_validate_rejects_unknown_hat_backend_named_with_args() {
        // The map form (`{ type: <name>, args: [...] }`) hits the NamedWithArgs arm of
        // the or-pattern, distinct from the string `Named` form tested above.
        let yaml = r#"
hats:
  builder:
    name: "Builder"
    description: "x"
    backend:
      type: ompp
      args: ["-m", "x"]
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(matches!(
            config.validate().unwrap_err(),
            ConfigError::UnknownHatBackend { ref backend, .. } if backend == "ompp"
        ));
    }

    #[test]
    fn test_validate_rejects_hat_custom_with_empty_command() {
        // A hat Custom command form must carry a non-empty command.
        let yaml = r#"
hats:
  builder:
    name: "Builder"
    description: "x"
    backend:
      command: ""
      args: []
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(matches!(
            config.validate(),
            Err(ConfigError::CustomBackendRequiresCommand)
        ));
    }

    #[test]
    fn test_validate_rejects_unknown_kiro_backend_type() {
        let yaml = r#"
hats:
  builder:
    name: "Builder"
    description: "x"
    backend:
      type: bogus
      agent: foo
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        let err = config.validate().unwrap_err();
        assert!(matches!(
            err,
            ConfigError::InvalidKiroBackendType { ref backend_type, .. } if backend_type == "bogus"
        ));
    }

    #[test]
    fn test_validate_accepts_valid_hat_backends() {
        // Named (roo), NamedWithArgs (codex), both Kiro modes, and Custom command form.
        let yaml = r#"
hats:
  a: { name: "A", description: "x", backend: "roo" }
  b: { name: "B", description: "x", backend: { type: codex, args: ["-m", "x"] } }
  c: { name: "C", description: "x", backend: { type: kiro, agent: foo } }
  d: { name: "D", description: "x", backend: { type: kiro-acp, agent: bar } }
  e: { name: "E", description: "x", backend: { command: my-tool, args: [] } }
"#;
        let result = validate_yaml(yaml);
        assert!(result.is_ok(), "valid hat backends should pass: {result:?}");
    }

    #[test]
    fn test_suppress_warnings_does_not_suppress_correctness_errors() {
        // Suppression hides warnings but MUST NOT hide backend correctness errors.
        let yaml = r"
_suppress_warnings: true
cli:
  backend: ompp
";
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(matches!(
            config.validate(),
            Err(ConfigError::UnknownGlobalBackend { .. })
        ));
    }

    #[test]
    fn test_suppress_warnings_still_suppresses_pure_warnings() {
        // A config with only warning conditions and suppression returns no warnings.
        let config: RalphConfig = serde_yaml::from_str(SUPPRESSED_FEATURES).unwrap();
        assert!(config.validate().unwrap().is_empty());
    }

    #[test]
    fn test_claude_fallback_migration_warning() {
        // adapters.claude set, none of pi/roo/copilot/opencode overridden -> warn for all 4.
        let yaml = r"
adapters:
  claude:
    timeout: 600
";
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        let warnings = config.validate().unwrap();
        let migration = warnings.iter().find_map(|w| match w {
            ConfigWarning::ClaudeFallbackMigration {
                backends,
                default_timeout_secs,
            } => Some((backends.clone(), *default_timeout_secs)),
            _ => None,
        });
        let (backends, default_timeout_secs) =
            migration.expect("expected a ClaudeFallbackMigration warning");
        for name in ["pi", "roo", "copilot", "opencode"] {
            assert!(
                backends.contains(&name.to_string()),
                "expected {name} among affected backends, got {backends:?}"
            );
        }
        // The reported default timeout mirrors adapters.default (300s when unset).
        assert_eq!(default_timeout_secs, 300);
    }

    #[test]
    fn test_no_migration_warning_when_inheritor_has_override() {
        // pi has its own override -> the "none has its own override" trigger is false.
        let yaml = r"
adapters:
  claude:
    timeout: 600
  pi:
    timeout: 120
";
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        let warnings = config.validate().unwrap();
        assert!(
            !warnings
                .iter()
                .any(|w| matches!(w, ConfigWarning::ClaudeFallbackMigration { .. })),
            "no migration warning when an inheritor has its own override"
        );
    }

    #[test]
    fn test_migration_warning_suppressed_under_suppress_warnings() {
        let yaml = r"
_suppress_warnings: true
adapters:
  claude:
    timeout: 600
";
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(
            config.validate().unwrap().is_empty(),
            "migration warning must be suppressed"
        );
    }

    #[test]
    fn test_unknown_fields_ignored() {
        // Unknown fields should be silently ignored (forward compatibility)
        let yaml = r#"
agent: claude
unknown_field: "some value"
future_feature: true
"#;
        let result: Result<RalphConfig, _> = serde_yaml::from_str(yaml);
        // Should parse successfully, ignoring unknown fields
        assert!(result.is_ok());
    }

    #[test]
    fn test_custom_backend_args_shorthand() {
        let yaml = r#"
hats:
  opencode_builder:
    name: "Opencode"
    description: "Opencode hat"
    backend: "opencode"
    args: ["-m", "model"]
"#;
        let config = RalphConfig::parse_yaml(yaml).unwrap();
        let hat = config.hats.get("opencode_builder").unwrap();
        assert!(hat.backend_args.is_some());
        assert_eq!(
            hat.backend_args.as_ref().unwrap(),
            &vec!["-m".to_string(), "model".to_string()]
        );
    }

    #[test]
    fn test_custom_backend_args_explicit_key() {
        let yaml = r#"
hats:
  opencode_builder:
    name: "Opencode"
    description: "Opencode hat"
    backend: "opencode"
    backend_args: ["-m", "model"]
"#;
        let config = RalphConfig::parse_yaml(yaml).unwrap();
        let hat = config.hats.get("opencode_builder").unwrap();
        assert!(hat.backend_args.is_some());
        assert_eq!(
            hat.backend_args.as_ref().unwrap(),
            &vec!["-m".to_string(), "model".to_string()]
        );
    }

    #[test]
    fn test_project_key_rejected() {
        let yaml = r#"
project:
  specs_dir: "my_specs"
"#;
        let result = RalphConfig::parse_yaml(yaml);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            ConfigError::DeprecatedProjectKey
        ));
    }

    #[test]
    fn test_ambiguous_routing_rejected() {
        // Per spec: "Every trigger maps to exactly one hat | No ambiguous routing"
        // Note: using semantic events since task.start is reserved
        let yaml = r#"
hats:
  planner:
    name: "Planner"
    description: "Plans tasks"
    triggers: ["planning.start", "build.done"]
  builder:
    name: "Builder"
    description: "Builds code"
    triggers: ["build.task", "build.done"]
"#;
        let result = validate_yaml(yaml);

        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            matches!(&err, ConfigError::AmbiguousRouting { trigger, .. } if trigger == "build.done"),
            "Expected AmbiguousRouting error for 'build.done', got: {:?}",
            err
        );
    }

    #[test]
    fn test_unique_triggers_accepted() {
        // Valid config: each trigger maps to exactly one hat
        // Note: task.start is reserved for Ralph, so use semantic events
        let yaml = r#"
hats:
  planner:
    name: "Planner"
    description: "Plans tasks"
    triggers: ["planning.start", "build.done", "build.blocked"]
  builder:
    name: "Builder"
    description: "Builds code"
    triggers: ["build.task"]
"#;
        let result = validate_yaml(yaml);

        assert!(
            result.is_ok(),
            "Expected valid config, got: {:?}",
            result.unwrap_err()
        );
    }

    #[test]
    fn test_reserved_trigger_task_start_rejected() {
        // Per design: task.start is reserved for Ralph (the coordinator)
        let yaml = r#"
hats:
  my_hat:
    name: "My Hat"
    description: "Test hat"
    triggers: ["task.start"]
"#;
        let result = validate_yaml(yaml);

        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            matches!(&err, ConfigError::ReservedTrigger { trigger, hat }
                if trigger == "task.start" && hat == "my_hat"),
            "Expected ReservedTrigger error for 'task.start', got: {:?}",
            err
        );
    }

    #[test]
    fn test_reserved_trigger_task_resume_rejected() {
        // Per design: task.resume is reserved for Ralph (the coordinator)
        let yaml = r#"
hats:
  my_hat:
    name: "My Hat"
    description: "Test hat"
    triggers: ["task.resume", "other.event"]
"#;
        let result = validate_yaml(yaml);

        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            matches!(&err, ConfigError::ReservedTrigger { trigger, hat }
                if trigger == "task.resume" && hat == "my_hat"),
            "Expected ReservedTrigger error for 'task.resume', got: {:?}",
            err
        );
    }

    #[test]
    fn test_missing_description_rejected() {
        // Description is required for all hats
        let yaml = r#"
hats:
  my_hat:
    name: "My Hat"
    triggers: ["build.task"]
"#;
        let result = validate_yaml(yaml);

        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            matches!(&err, ConfigError::MissingDescription { hat } if hat == "my_hat"),
            "Expected MissingDescription error, got: {:?}",
            err
        );
    }

    #[test]
    fn test_empty_description_rejected() {
        // Empty description should also be rejected
        let yaml = r#"
hats:
  my_hat:
    name: "My Hat"
    description: "   "
    triggers: ["build.task"]
"#;
        let result = validate_yaml(yaml);

        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            matches!(&err, ConfigError::MissingDescription { hat } if hat == "my_hat"),
            "Expected MissingDescription error for empty description, got: {:?}",
            err
        );
    }

    #[test]
    fn test_core_config_defaults() {
        let config = RalphConfig::default();
        assert_eq!(config.core.scratchpad, ScratchpadConfig::default());
        assert_eq!(config.core.scratchpad.path, ".ralph/agent/scratchpad.md");
        assert!(config.core.scratchpad.enabled);
        assert_eq!(config.core.specs_dir, ".ralph/specs/");
        // Default guardrails per spec
        assert_eq!(config.core.guardrails.len(), 6);
        assert!(config.core.guardrails[0].contains("Fresh context"));
        assert!(config.core.guardrails[1].contains("search first"));
        assert!(config.core.guardrails[2].contains("Backpressure"));
        assert!(config.core.guardrails[3].contains("strongest available harness"));
        assert!(config.core.guardrails[4].contains("reversible decisions"));
        assert!(config.core.guardrails[5].contains("Commit atomically"));
    }

    #[test]
    fn test_core_config_customizable() {
        let yaml = r#"
core:
  scratchpad: ".workspace/plan.md"
  specs_dir: "./specifications/"
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.core.scratchpad.path, ".workspace/plan.md");
        assert!(config.core.scratchpad.enabled);
        assert_eq!(config.core.specs_dir, "./specifications/");
        // Guardrails should use defaults when not specified
        assert_eq!(config.core.guardrails.len(), 6);
    }

    #[test]
    fn test_core_config_custom_guardrails() {
        let yaml = r#"
core:
  scratchpad: ".ralph/agent/scratchpad.md"
  specs_dir: "./specs/"
  guardrails:
    - "Custom rule one"
    - "Custom rule two"
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.core.guardrails.len(), 2);
        assert_eq!(config.core.guardrails[0], "Custom rule one");
        assert_eq!(config.core.guardrails[1], "Custom rule two");
    }

    #[test]
    fn test_prompt_and_prompt_file_mutually_exclusive() {
        // Both prompt and prompt_file specified in config should error
        let yaml = r#"
event_loop:
  prompt: "inline text"
  prompt_file: "custom.md"
"#;
        let result = validate_yaml(yaml);

        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            matches!(&err, ConfigError::MutuallyExclusive { field1, field2 }
                if field1 == "event_loop.prompt" && field2 == "event_loop.prompt_file"),
            "Expected MutuallyExclusive error, got: {:?}",
            err
        );
    }

    #[test]
    fn test_prompt_with_default_prompt_file_allowed() {
        // Having inline prompt with default prompt_file value should be OK
        let yaml = r#"
event_loop:
  prompt: "inline text"
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        let result = config.validate();

        assert!(
            result.is_ok(),
            "Should allow inline prompt with default prompt_file"
        );
        assert_eq!(config.event_loop.prompt, Some("inline text".to_string()));
        assert_eq!(config.event_loop.prompt_file, "PROMPT.md");
    }

    #[test]
    fn test_custom_backend_requires_command() {
        // Custom backend without command should error
        let yaml = r#"
cli:
  backend: "custom"
"#;
        let result = validate_yaml(yaml);

        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            matches!(&err, ConfigError::CustomBackendRequiresCommand),
            "Expected CustomBackendRequiresCommand error, got: {:?}",
            err
        );
    }

    #[test]
    fn test_empty_completion_promise_rejected() {
        let yaml = r#"
event_loop:
  completion_promise: "   "
"#;
        let result = validate_yaml(yaml);

        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            matches!(&err, ConfigError::InvalidCompletionPromise),
            "Expected InvalidCompletionPromise error, got: {:?}",
            err
        );
    }

    #[test]
    fn test_custom_backend_with_empty_command_errors() {
        // Custom backend with empty command should error
        let yaml = r#"
cli:
  backend: "custom"
  command: ""
"#;
        let result = validate_yaml(yaml);

        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            matches!(&err, ConfigError::CustomBackendRequiresCommand),
            "Expected CustomBackendRequiresCommand error, got: {:?}",
            err
        );
    }

    #[test]
    fn test_custom_backend_with_command_succeeds() {
        // Custom backend with valid command should pass validation
        let yaml = r#"
cli:
  backend: "custom"
  command: "my-agent"
"#;
        let result = validate_yaml(yaml);

        assert!(
            result.is_ok(),
            "Should allow custom backend with command: {:?}",
            result.unwrap_err()
        );
    }

    #[test]
    fn test_custom_backend_requires_command_message_actionable() {
        let err = ConfigError::CustomBackendRequiresCommand;
        let msg = err.to_string();
        assert!(msg.contains("cli.command"));
        assert!(msg.contains("ralph init --backend custom"));
        assert!(msg.contains("docs/reference/troubleshooting.md#custom-backend-command"));
    }

    #[test]
    fn test_reserved_trigger_message_actionable() {
        let err = ConfigError::ReservedTrigger {
            trigger: "task.start".to_string(),
            hat: "builder".to_string(),
        };
        let msg = err.to_string();
        assert!(msg.contains("Reserved trigger"));
        assert!(msg.contains("docs/reference/troubleshooting.md#reserved-trigger"));
    }

    #[test]
    fn test_prompt_file_with_no_inline_allowed() {
        // Having only prompt_file specified should be OK
        let yaml = r#"
event_loop:
  prompt_file: "custom.md"
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        let result = config.validate();

        assert!(
            result.is_ok(),
            "Should allow prompt_file without inline prompt"
        );
        assert_eq!(config.event_loop.prompt, None);
        assert_eq!(config.event_loop.prompt_file, "custom.md");
    }

    #[test]
    fn test_tui_config_parse_ctrl_b() {
        let yaml = r#"
tui:
  prefix_key: "ctrl-b"
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        let (key_code, key_modifiers) = config.tui.parse_prefix().unwrap();

        use crossterm::event::{KeyCode, KeyModifiers};
        assert_eq!(key_code, KeyCode::Char('b'));
        assert_eq!(key_modifiers, KeyModifiers::CONTROL);
    }

    #[test]
    fn test_tui_config_parse_invalid_format() {
        let tui_config = TuiConfig {
            prefix_key: "invalid".to_string(),
        };
        let result = tui_config.parse_prefix();
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Invalid prefix_key format"));
    }

    #[test]
    fn test_tui_config_parse_invalid_modifier() {
        let tui_config = TuiConfig {
            prefix_key: "alt-a".to_string(),
        };
        let result = tui_config.parse_prefix();
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Invalid modifier"));
    }

    #[test]
    fn test_tui_config_parse_invalid_key() {
        let tui_config = TuiConfig {
            prefix_key: "ctrl-abc".to_string(),
        };
        let result = tui_config.parse_prefix();
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Invalid key"));
    }

    #[test]
    fn test_hat_backend_named() {
        let yaml = r#""claude""#;
        let backend: HatBackend = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(backend.to_cli_backend(), "claude");
        match backend {
            HatBackend::Named(name) => assert_eq!(name, "claude"),
            _ => panic!("Expected Named variant"),
        }
    }

    #[test]
    fn test_hat_backend_kiro_agent() {
        let yaml = r#"
type: "kiro"
agent: "builder"
"#;
        let backend: HatBackend = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(backend.to_cli_backend(), "kiro");
        match backend {
            HatBackend::KiroAgent {
                backend_type,
                agent,
                args,
            } => {
                assert_eq!(backend_type, "kiro");
                assert_eq!(agent, "builder");
                assert!(args.is_empty());
            }
            _ => panic!("Expected KiroAgent variant"),
        }
    }

    #[test]
    fn test_hat_backend_kiro_agent_with_args() {
        let yaml = r#"
type: "kiro"
agent: "builder"
args: ["--verbose", "--debug"]
"#;
        let backend: HatBackend = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(backend.to_cli_backend(), "kiro");
        match backend {
            HatBackend::KiroAgent {
                backend_type,
                agent,
                args,
            } => {
                assert_eq!(backend_type, "kiro");
                assert_eq!(agent, "builder");
                assert_eq!(args, vec!["--verbose", "--debug"]);
            }
            _ => panic!("Expected KiroAgent variant"),
        }
    }

    #[test]
    fn test_hat_backend_named_with_args() {
        let yaml = r#"
type: "claude"
args: ["--model", "claude-sonnet-4"]
"#;
        let backend: HatBackend = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(backend.to_cli_backend(), "claude");
        match backend {
            HatBackend::NamedWithArgs { backend_type, args } => {
                assert_eq!(backend_type, "claude");
                assert_eq!(args, vec!["--model", "claude-sonnet-4"]);
            }
            _ => panic!("Expected NamedWithArgs variant"),
        }
    }

    #[test]
    fn test_hat_backend_named_with_args_empty() {
        // type: claude without args should still work (NamedWithArgs with empty args)
        let yaml = r#"
type: "gemini"
"#;
        let backend: HatBackend = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(backend.to_cli_backend(), "gemini");
        match backend {
            HatBackend::NamedWithArgs { backend_type, args } => {
                assert_eq!(backend_type, "gemini");
                assert!(args.is_empty());
            }
            _ => panic!("Expected NamedWithArgs variant"),
        }
    }

    #[test]
    fn test_hat_backend_custom() {
        let yaml = r#"
command: "/usr/bin/my-agent"
args: ["--flag", "value"]
"#;
        let backend: HatBackend = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(backend.to_cli_backend(), "custom");
        match backend {
            HatBackend::Custom { command, args } => {
                assert_eq!(command, "/usr/bin/my-agent");
                assert_eq!(args, vec!["--flag", "value"]);
            }
            _ => panic!("Expected Custom variant"),
        }
    }

    #[test]
    fn test_hat_config_with_backend() {
        let yaml = r#"
name: "Custom Builder"
triggers: ["build.task"]
publishes: ["build.done"]
instructions: "Build stuff"
backend: "gemini"
default_publishes: "task.done"
"#;
        let hat: HatConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(hat.name, "Custom Builder");
        assert!(hat.backend.is_some());
        match hat.backend.unwrap() {
            HatBackend::Named(name) => assert_eq!(name, "gemini"),
            _ => panic!("Expected Named backend"),
        }
        assert_eq!(hat.default_publishes, Some("task.done".to_string()));
    }

    #[test]
    fn test_hat_config_without_backend() {
        let yaml = r#"
name: "Default Hat"
triggers: ["task.start"]
publishes: ["task.done"]
instructions: "Do work"
"#;
        let hat: HatConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(hat.name, "Default Hat");
        assert!(hat.backend.is_none());
        assert!(hat.default_publishes.is_none());
    }

    #[test]
    fn test_mixed_backends_config() {
        let yaml = r#"
event_loop:
  prompt_file: "TASK.md"
  max_iterations: 50

cli:
  backend: "claude"

hats:
  planner:
    name: "Planner"
    triggers: ["task.start"]
    publishes: ["build.task"]
    instructions: "Plan the work"
    backend: "claude"
    
  builder:
    name: "Builder"
    triggers: ["build.task"]
    publishes: ["build.done"]
    instructions: "Build the thing"
    backend:
      type: "kiro"
      agent: "builder"
      
  reviewer:
    name: "Reviewer"
    triggers: ["build.done"]
    publishes: ["review.complete"]
    instructions: "Review the work"
    backend:
      command: "/usr/local/bin/custom-agent"
      args: ["--mode", "review"]
    default_publishes: "review.complete"
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.hats.len(), 3);

        // Check planner (Named backend)
        let planner = config.hats.get("planner").unwrap();
        assert!(planner.backend.is_some());
        match planner.backend.as_ref().unwrap() {
            HatBackend::Named(name) => assert_eq!(name, "claude"),
            _ => panic!("Expected Named backend for planner"),
        }

        // Check builder (KiroAgent backend)
        let builder = config.hats.get("builder").unwrap();
        assert!(builder.backend.is_some());
        match builder.backend.as_ref().unwrap() {
            HatBackend::KiroAgent {
                backend_type,
                agent,
                args,
            } => {
                assert_eq!(backend_type, "kiro");
                assert_eq!(agent, "builder");
                assert!(args.is_empty());
            }
            _ => panic!("Expected KiroAgent backend for builder"),
        }

        // Check reviewer (Custom backend)
        let reviewer = config.hats.get("reviewer").unwrap();
        assert!(reviewer.backend.is_some());
        match reviewer.backend.as_ref().unwrap() {
            HatBackend::Custom { command, args } => {
                assert_eq!(command, "/usr/local/bin/custom-agent");
                assert_eq!(args, &vec!["--mode".to_string(), "review".to_string()]);
            }
            _ => panic!("Expected Custom backend for reviewer"),
        }
        assert_eq!(
            reviewer.default_publishes,
            Some("review.complete".to_string())
        );
    }

    #[test]
    fn test_features_config_auto_merge_from_yaml() {
        // Users can opt into auto_merge via config
        let yaml = r"
features:
  auto_merge: true
";
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(
            config.features.auto_merge,
            "auto_merge should be true when configured"
        );
    }

    #[test]
    fn test_features_config_auto_merge_false_from_yaml() {
        // Explicit false should work too
        let yaml = r"
features:
  auto_merge: false
";
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(
            !config.features.auto_merge,
            "auto_merge should be false when explicitly configured"
        );
    }

    #[test]
    fn test_features_config_preserves_parallel_when_adding_auto_merge() {
        // Ensure adding auto_merge doesn't break existing parallel feature
        let yaml = r"
features:
  parallel: false
  auto_merge: true
";
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(!config.features.parallel, "parallel should be false");
        assert!(config.features.auto_merge, "auto_merge should be true");
    }

    #[test]
    fn test_skills_config_defaults_when_absent() {
        // Configs without a skills: section should still parse (backwards compat)
        let yaml = r"
agent: claude
";
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(config.skills.enabled);
        assert!(config.skills.dirs.is_empty());
        assert!(config.skills.overrides.is_empty());
    }

    #[test]
    fn test_skills_config_deserializes_all_fields() {
        let yaml = r#"
skills:
  enabled: true
  dirs:
    - ".claude/skills"
    - "/shared/skills"
  overrides:
    pdd:
      enabled: false
    memories:
      auto_inject: true
      hats: ["ralph"]
      backends: ["claude"]
      tags: ["core"]
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(config.skills.enabled);
        assert_eq!(config.skills.dirs.len(), 2);
        assert_eq!(
            config.skills.dirs[0],
            std::path::PathBuf::from(".claude/skills")
        );
        assert_eq!(config.skills.overrides.len(), 2);

        let pdd = config.skills.overrides.get("pdd").unwrap();
        assert_eq!(pdd.enabled, Some(false));

        let memories = config.skills.overrides.get("memories").unwrap();
        assert_eq!(memories.auto_inject, Some(true));
        assert_eq!(memories.hats, vec!["ralph"]);
        assert_eq!(memories.backends, vec!["claude"]);
        assert_eq!(memories.tags, vec!["core"]);
    }

    #[test]
    fn test_skills_config_disabled() {
        let yaml = r"
skills:
  enabled: false
";
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(!config.skills.enabled);
        assert!(config.skills.dirs.is_empty());
    }

    #[test]
    fn test_skill_override_partial_fields() {
        let yaml = r#"
skills:
  overrides:
    my-skill:
      hats: ["builder", "reviewer"]
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        let override_ = config.skills.overrides.get("my-skill").unwrap();
        assert_eq!(override_.enabled, None);
        assert_eq!(override_.auto_inject, None);
        assert_eq!(override_.hats, vec!["builder", "reviewer"]);
        assert!(override_.backends.is_empty());
        assert!(override_.tags.is_empty());
    }

    #[test]
    fn test_hooks_config_valid_yaml_parses_and_validates() {
        let yaml = r#"
hooks:
  enabled: true
  defaults:
    timeout_seconds: 45
    max_output_bytes: 16384
    suspend_mode: wait_for_resume
  events:
    pre.loop.start:
      - name: env-guard
        command: ["./scripts/hooks/env-guard.sh", "--check"]
        on_error: block
    post.loop.complete:
      - name: notify
        command: ["./scripts/hooks/notify.sh"]
        on_error: warn
        mutate:
          enabled: true
          format: json
"#;
        let config = RalphConfig::parse_yaml(yaml).unwrap();

        assert!(config.hooks.enabled);
        assert_eq!(config.hooks.defaults.timeout_seconds, 45);
        assert_eq!(config.hooks.defaults.max_output_bytes, 16384);
        assert_eq!(config.hooks.events.len(), 2);

        let warnings = config.validate().unwrap();
        assert!(warnings.is_empty());
    }

    #[test]
    fn test_hooks_parse_rejects_invalid_phase_event_key() {
        let yaml = r#"
hooks:
  enabled: true
  events:
    pre.loop.launch:
      - name: bad-phase
        command: ["./scripts/hooks/bad-phase.sh"]
        on_error: warn
"#;

        let result = RalphConfig::parse_yaml(yaml);
        assert!(result.is_err());

        let err = result.unwrap_err();
        assert!(matches!(
            &err,
            ConfigError::InvalidHookPhaseEvent { phase_event }
            if phase_event == "pre.loop.launch"
        ));
    }

    #[test]
    fn test_hooks_parse_rejects_backpressure_phase_event_keys_in_v1() {
        let yaml = r#"
hooks:
  enabled: true
  events:
    pre.backpressure.triggered:
      - name: unsupported-backpressure
        command: ["./scripts/hooks/backpressure.sh"]
        on_error: warn
"#;

        let result = RalphConfig::parse_yaml(yaml);
        assert!(result.is_err());

        let err = result.unwrap_err();
        assert!(matches!(
            &err,
            ConfigError::InvalidHookPhaseEvent { phase_event }
            if phase_event == "pre.backpressure.triggered"
        ));

        let message = err.to_string();
        assert!(message.contains("Supported v1 phase-events"));
        assert!(message.contains("pre.plan.created"));
        assert!(message.contains("post.loop.error"));
    }

    #[test]
    fn test_hooks_parse_rejects_invalid_on_error_enum_value() {
        let yaml = r#"
hooks:
  enabled: true
  events:
    pre.loop.start:
      - name: bad-on-error
        command: ["./scripts/hooks/bad-on-error.sh"]
        on_error: explode
"#;

        let result = RalphConfig::parse_yaml(yaml);
        assert!(result.is_err());

        let err = result.unwrap_err();
        assert!(matches!(&err, ConfigError::Yaml(_)));

        let message = err.to_string();
        assert!(message.contains("unknown variant `explode`"));
        assert!(message.contains("warn"));
        assert!(message.contains("block"));
        assert!(message.contains("suspend"));
    }

    #[test]
    fn test_hooks_validate_rejects_missing_name() {
        let yaml = r#"
hooks:
  enabled: true
  events:
    pre.loop.start:
      - command: ["./scripts/hooks/no-name.sh"]
        on_error: block
"#;
        let result = validate_parsed_yaml(yaml);
        assert!(result.is_err());

        let err = result.unwrap_err();
        assert!(matches!(
            &err,
            ConfigError::HookValidation { field, .. }
            if field == "hooks.events.pre.loop.start[0].name"
        ));
    }

    #[test]
    fn test_hooks_validate_rejects_missing_command() {
        let yaml = r"
hooks:
  enabled: true
  events:
    pre.loop.start:
      - name: missing-command
        on_error: block
";
        let result = validate_parsed_yaml(yaml);
        assert!(result.is_err());

        let err = result.unwrap_err();
        assert!(matches!(
            &err,
            ConfigError::HookValidation { field, .. }
            if field == "hooks.events.pre.loop.start[0].command"
        ));
    }

    #[test]
    fn test_hooks_validate_rejects_missing_on_error() {
        let yaml = r#"
hooks:
  enabled: true
  events:
    pre.loop.start:
      - name: missing-on-error
        command: ["./scripts/hooks/no-on-error.sh"]
"#;
        let result = validate_parsed_yaml(yaml);
        assert!(result.is_err());

        let err = result.unwrap_err();
        assert!(matches!(
            &err,
            ConfigError::HookValidation { field, .. }
            if field == "hooks.events.pre.loop.start[0].on_error"
        ));
    }

    #[test]
    fn test_hooks_validate_rejects_zero_timeout_seconds() {
        let yaml = r"
hooks:
  enabled: true
  defaults:
    timeout_seconds: 0
";
        let result = validate_parsed_yaml(yaml);
        assert!(result.is_err());

        let err = result.unwrap_err();
        assert!(matches!(
            &err,
            ConfigError::HookValidation { field, .. }
            if field == "hooks.defaults.timeout_seconds"
        ));
    }

    #[test]
    fn test_hooks_validate_rejects_zero_max_output_bytes() {
        let yaml = r"
hooks:
  enabled: true
  defaults:
    max_output_bytes: 0
";
        let result = validate_parsed_yaml(yaml);
        assert!(result.is_err());

        let err = result.unwrap_err();
        assert!(matches!(
            &err,
            ConfigError::HookValidation { field, .. }
            if field == "hooks.defaults.max_output_bytes"
        ));
    }

    #[test]
    fn test_hooks_validate_rejects_parallel_non_v1_field() {
        let yaml = r"
hooks:
  enabled: true
  parallel: true
";
        let result = validate_parsed_yaml(yaml);
        assert!(result.is_err());

        let err = result.unwrap_err();
        assert!(matches!(
            &err,
            ConfigError::UnsupportedHookField { field, .. }
            if field == "hooks.parallel"
        ));
    }

    #[test]
    fn test_hooks_validate_rejects_global_scope_non_v1_field() {
        let yaml = r#"
hooks:
  enabled: true
  events:
    pre.loop.start:
      - name: global-scope
        command: ["./scripts/hooks/global.sh"]
        on_error: warn
        scope: global
"#;
        let result = validate_parsed_yaml(yaml);
        assert!(result.is_err());

        let err = result.unwrap_err();
        assert!(matches!(
            &err,
            ConfigError::UnsupportedHookField { field, .. }
            if field == "hooks.events.pre.loop.start[0].scope"
        ));
    }

    // ─────────────────────────────────────────────────────────────────────────
    // ROBOT CONFIG TESTS
    // ─────────────────────────────────────────────────────────────────────────

    #[test]
    fn test_robot_config_defaults_disabled() {
        let config = RalphConfig::default();
        assert!(!config.robot.enabled);
        assert_eq!(config.robot.mode, RobotMode::Telegram);
        assert!(config.robot.timeout_seconds.is_none());
        assert!(config.robot.telegram.is_none());
    }

    #[test]
    fn test_robot_config_absent_parses_as_default() {
        // Existing configs without RObot: section should still parse
        let yaml = r"
agent: claude
";
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(!config.robot.enabled);
        assert_eq!(config.robot.mode, RobotMode::Telegram);
        assert!(config.robot.timeout_seconds.is_none());
    }

    #[test]
    fn test_robot_config_valid_full() {
        let yaml = r#"
RObot:
  enabled: true
  timeout_seconds: 300
  telegram:
    bot_token: "123456:ABC-DEF"
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(config.robot.enabled);
        assert_eq!(config.robot.mode, RobotMode::Telegram);
        assert_eq!(config.robot.timeout_seconds, Some(300));
        let telegram = config.robot.telegram.as_ref().unwrap();
        assert_eq!(telegram.bot_token, Some("123456:ABC-DEF".to_string()));

        // Validation should pass
        assert!(config.validate().is_ok());
    }

    #[test]
    fn test_robot_config_web_mode_does_not_require_telegram() {
        let yaml = r"
RObot:
  enabled: true
  mode: web
  timeout_seconds: 0
";
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(config.robot.enabled);
        assert_eq!(config.robot.mode, RobotMode::Web);
        assert_eq!(config.robot.timeout_seconds, Some(0));
        assert!(config.robot.telegram.is_none());
        assert!(config.validate().is_ok());
    }

    #[test]
    fn test_robot_config_disabled_skips_validation() {
        // Disabled RObot config should pass validation even with missing fields
        let yaml = r"
RObot:
  enabled: false
";
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(!config.robot.enabled);
        assert!(config.validate().is_ok());
    }

    #[test]
    fn test_robot_config_enabled_missing_timeout_fails() {
        let yaml = r#"
RObot:
  enabled: true
  telegram:
    bot_token: "123456:ABC-DEF"
"#;
        let result = validate_yaml(yaml);
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            matches!(&err, ConfigError::RobotMissingField { field, .. }
                if field == "RObot.timeout_seconds"),
            "Expected RobotMissingField for timeout_seconds, got: {:?}",
            err
        );
    }

    #[test]
    fn test_robot_config_enabled_missing_timeout_and_token_fails_on_timeout_first() {
        // Both timeout and token are missing, but timeout is checked first
        let robot = RobotConfig {
            enabled: true,
            mode: RobotMode::Telegram,
            timeout_seconds: None,
            checkin_interval_seconds: None,
            telegram: None,
        };
        let result = robot.validate();
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            matches!(&err, ConfigError::RobotMissingField { field, .. }
                if field == "RObot.timeout_seconds"),
            "Expected timeout validation failure first, got: {:?}",
            err
        );
    }

    #[test]
    fn test_robot_config_resolve_bot_token_from_config() {
        // Config has a token — resolve_bot_token returns it
        // (env var behavior is tested separately via integration tests since
        // forbid(unsafe_code) prevents env var manipulation in unit tests)
        let config = RobotConfig {
            enabled: true,
            mode: RobotMode::Telegram,
            timeout_seconds: Some(300),
            checkin_interval_seconds: None,
            telegram: Some(TelegramBotConfig {
                bot_token: Some("config-token".to_string()),
                api_url: None,
            }),
        };

        // When RALPH_TELEGRAM_BOT_TOKEN is not set, config token is returned
        // (Can't set/unset env vars in tests due to forbid(unsafe_code))
        let resolved = config.resolve_bot_token();
        // The result depends on whether RALPH_TELEGRAM_BOT_TOKEN is set in the
        // test environment. We can at least assert it's Some.
        assert!(resolved.is_some());
    }

    #[test]
    fn test_robot_config_resolve_bot_token_none_without_config() {
        // No config token and no telegram section
        let config = RobotConfig {
            enabled: true,
            mode: RobotMode::Telegram,
            timeout_seconds: Some(300),
            checkin_interval_seconds: None,
            telegram: None,
        };

        // Without env var AND without config token, resolve returns None
        // (unless RALPH_TELEGRAM_BOT_TOKEN happens to be set in test env)
        let resolved = config.resolve_bot_token();
        if std::env::var("RALPH_TELEGRAM_BOT_TOKEN").is_err() {
            assert!(resolved.is_none());
        }
    }

    #[test]
    fn test_robot_config_validate_with_config_token() {
        // Validation passes when bot_token is in config
        let robot = RobotConfig {
            enabled: true,
            mode: RobotMode::Telegram,
            timeout_seconds: Some(300),
            checkin_interval_seconds: None,
            telegram: Some(TelegramBotConfig {
                bot_token: Some("test-token".to_string()),
                api_url: None,
            }),
        };
        assert!(robot.validate().is_ok());
    }

    #[test]
    fn test_robot_config_validate_missing_telegram_section() {
        // No telegram section at all and no env var → fails
        // (Skip if env var happens to be set)
        if std::env::var("RALPH_TELEGRAM_BOT_TOKEN").is_ok() {
            return;
        }

        let robot = RobotConfig {
            enabled: true,
            mode: RobotMode::Telegram,
            timeout_seconds: Some(300),
            checkin_interval_seconds: None,
            telegram: None,
        };
        let result = robot.validate();
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            matches!(&err, ConfigError::RobotMissingField { field, .. }
                if field == "RObot.telegram.bot_token"),
            "Expected bot_token validation failure, got: {:?}",
            err
        );
    }

    #[test]
    fn test_robot_config_validate_empty_bot_token() {
        // telegram section present but bot_token is None
        // (Skip if env var happens to be set)
        if std::env::var("RALPH_TELEGRAM_BOT_TOKEN").is_ok() {
            return;
        }

        let robot = RobotConfig {
            enabled: true,
            mode: RobotMode::Telegram,
            timeout_seconds: Some(300),
            checkin_interval_seconds: None,
            telegram: Some(TelegramBotConfig {
                bot_token: None,
                api_url: None,
            }),
        };
        let result = robot.validate();
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            matches!(&err, ConfigError::RobotMissingField { field, .. }
                if field == "RObot.telegram.bot_token"),
            "Expected bot_token validation failure, got: {:?}",
            err
        );
    }

    #[test]
    fn test_extra_instructions_merged_during_normalize() {
        let yaml = r#"
_fragments:
  shared_protocol: &shared_protocol |
    ### Shared Protocol
    Follow this protocol.

hats:
  builder:
    name: "Builder"
    triggers: ["build.start"]
    instructions: |
      ## BUILDER MODE
      Build things.
    extra_instructions:
      - *shared_protocol
"#;
        let mut config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        let hat = config.hats.get("builder").unwrap();

        // Before normalize: extra_instructions has content, instructions does not include it
        assert_eq!(hat.extra_instructions.len(), 1);
        assert!(!hat.instructions.contains("Shared Protocol"));

        config.normalize();

        let hat = config.hats.get("builder").unwrap();
        // After normalize: extra_instructions drained, instructions includes the fragment
        assert!(hat.extra_instructions.is_empty());
        assert!(hat.instructions.contains("## BUILDER MODE"));
        assert!(hat.instructions.contains("### Shared Protocol"));
        assert!(hat.instructions.contains("Follow this protocol."));
    }

    #[test]
    fn test_extra_instructions_empty_by_default() {
        let yaml = r#"
hats:
  simple:
    name: "Simple"
    triggers: ["start"]
    instructions: "Do the thing."
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        let hat = config.hats.get("simple").unwrap();
        assert!(hat.extra_instructions.is_empty());
    }

    // === Per-Hat Scratchpad Configuration Tests ===

    /// AC1: Legacy plain-string config
    #[test]
    fn test_scratchpad_legacy_plain_string() {
        let yaml = r#"
core:
  scratchpad: ".workspace/plan.md"
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(
            config.core.scratchpad,
            ScratchpadConfig {
                enabled: true,
                path: ".workspace/plan.md".to_string()
            }
        );
    }

    /// AC2: Structured config with enabled/path
    #[test]
    fn test_scratchpad_structured_config() {
        let yaml = r#"
core:
  scratchpad:
    enabled: true
    path: ".ralph/agent/scratchpad.md"
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(
            config.core.scratchpad,
            ScratchpadConfig {
                enabled: true,
                path: ".ralph/agent/scratchpad.md".to_string()
            }
        );
    }

    /// AC2 variant: Structured config with enabled: false
    #[test]
    fn test_scratchpad_structured_disabled() {
        let yaml = r"
core:
  scratchpad:
    enabled: false
";
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(!config.core.scratchpad.enabled);
        assert_eq!(config.core.scratchpad.path, ".ralph/agent/scratchpad.md");
    }

    /// AC8: Hat with plain-string scratchpad shorthand
    #[test]
    fn test_hat_scratchpad_plain_string() {
        let yaml = r#"
hats:
  planner:
    name: "Planner"
    triggers: ["plan.start"]
    scratchpad: ".ralph/agent/planner.md"
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        let hat = config.hats.get("planner").unwrap();
        assert_eq!(
            hat.scratchpad,
            Some(ScratchpadConfig {
                enabled: true,
                path: ".ralph/agent/planner.md".to_string()
            })
        );
    }

    /// AC3 (config part): Hat disables scratchpad
    #[test]
    fn test_hat_scratchpad_disabled() {
        let yaml = r#"
hats:
  validator:
    name: "Validator"
    triggers: ["validate.start"]
    scratchpad:
      enabled: false
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        let hat = config.hats.get("validator").unwrap();
        assert_eq!(
            hat.scratchpad,
            Some(ScratchpadConfig {
                enabled: false,
                path: ".ralph/agent/scratchpad.md".to_string()
            })
        );
    }

    /// AC4 (config part): Hat with custom path
    #[test]
    fn test_hat_scratchpad_custom_path() {
        let yaml = r#"
hats:
  builder:
    name: "Builder"
    triggers: ["build.start"]
    scratchpad:
      path: ".ralph/agent/builder.md"
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        let hat = config.hats.get("builder").unwrap();
        assert_eq!(
            hat.scratchpad,
            Some(ScratchpadConfig {
                enabled: true,
                path: ".ralph/agent/builder.md".to_string()
            })
        );
    }

    /// AC5 (config part): Hat inherits global (no scratchpad key)
    #[test]
    fn test_hat_scratchpad_inherits_global() {
        let yaml = r#"
hats:
  reviewer:
    name: "Reviewer"
    triggers: ["review.start"]
    instructions: "Review the code."
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        let hat = config.hats.get("reviewer").unwrap();
        assert!(
            hat.scratchpad.is_none(),
            "No scratchpad key means None (inherit global)"
        );
    }

    /// Resolution function test
    #[test]
    fn test_scratchpad_resolve_hat_override() {
        let global = ScratchpadConfig {
            enabled: true,
            path: ".ralph/agent/scratchpad.md".to_string(),
        };
        let hat_override = ScratchpadConfig {
            enabled: true,
            path: ".ralph/agent/planner.md".to_string(),
        };
        let resolved = ScratchpadConfig::resolve(Some(&hat_override), &global);
        assert_eq!(resolved, hat_override);
    }

    #[test]
    fn test_scratchpad_resolve_global_fallback() {
        let global = ScratchpadConfig {
            enabled: true,
            path: ".ralph/agent/scratchpad.md".to_string(),
        };
        let resolved = ScratchpadConfig::resolve(None, &global);
        assert_eq!(resolved, global);
    }

    /// AC9 (config part): Multiple hats with different configs
    #[test]
    fn test_multiple_hats_different_scratchpad_configs() {
        let yaml = r#"
core:
  scratchpad:
    enabled: true
    path: ".ralph/agent/scratchpad.md"
hats:
  planner:
    name: "Planner"
    triggers: ["plan.start"]
    scratchpad:
      path: ".ralph/agent/planner.md"
  builder:
    name: "Builder"
    triggers: ["build.start"]
  validator:
    name: "Validator"
    triggers: ["validate.start"]
    scratchpad:
      enabled: false
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();

        // Planner has custom path
        let planner = config.hats.get("planner").unwrap();
        let planner_resolved =
            ScratchpadConfig::resolve(planner.scratchpad.as_ref(), &config.core.scratchpad);
        assert_eq!(planner_resolved.path, ".ralph/agent/planner.md");
        assert!(planner_resolved.enabled);

        // Builder inherits global
        let builder = config.hats.get("builder").unwrap();
        let builder_resolved =
            ScratchpadConfig::resolve(builder.scratchpad.as_ref(), &config.core.scratchpad);
        assert_eq!(builder_resolved.path, ".ralph/agent/scratchpad.md");
        assert!(builder_resolved.enabled);

        // Validator is disabled
        let validator = config.hats.get("validator").unwrap();
        let validator_resolved =
            ScratchpadConfig::resolve(validator.scratchpad.as_ref(), &config.core.scratchpad);
        assert!(!validator_resolved.enabled);
    }

    /// Edge case: core.scratchpad missing entirely
    #[test]
    fn test_scratchpad_missing_defaults() {
        let yaml = r#"
core:
  specs_dir: "./specs/"
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.core.scratchpad, ScratchpadConfig::default());
    }

    /// Edge case: hat scratchpad with enabled but no path
    #[test]
    fn test_hat_scratchpad_enabled_no_path() {
        let yaml = r#"
hats:
  worker:
    name: "Worker"
    triggers: ["work.start"]
    scratchpad:
      enabled: true
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        let hat = config.hats.get("worker").unwrap();
        let sc = hat.scratchpad.as_ref().unwrap();
        assert!(sc.enabled);
        assert_eq!(sc.path, ".ralph/agent/scratchpad.md");
    }

    /// Edge case: hat scratchpad with path but no enabled
    #[test]
    fn test_hat_scratchpad_path_no_enabled() {
        let yaml = r#"
hats:
  worker:
    name: "Worker"
    triggers: ["work.start"]
    scratchpad:
      path: ".ralph/agent/worker.md"
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        let hat = config.hats.get("worker").unwrap();
        let sc = hat.scratchpad.as_ref().unwrap();
        assert!(sc.enabled);
        assert_eq!(sc.path, ".ralph/agent/worker.md");
    }

    // ── Wave config tests (Step 2: HatConfig extensions) ──

    #[test]
    fn test_wave_config_concurrency_and_aggregate_parse() {
        let yaml = r#"
hats:
  reviewer:
    name: "Reviewer"
    description: "Reviews files in parallel"
    triggers: ["review.file"]
    publishes: ["review.done"]
    instructions: "Review the file."
    concurrency: 3
  aggregator:
    name: "Aggregator"
    description: "Aggregates review results"
    triggers: ["review.done"]
    publishes: ["review.complete"]
    instructions: "Aggregate results."
    aggregate:
      mode: wait_for_all
      timeout: 600
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();

        let reviewer = config.hats.get("reviewer").unwrap();
        assert_eq!(reviewer.concurrency, 3);
        assert!(reviewer.aggregate.is_none());

        let aggregator = config.hats.get("aggregator").unwrap();
        assert_eq!(aggregator.concurrency, 1); // default
        let agg = aggregator.aggregate.as_ref().unwrap();
        assert!(matches!(agg.mode, AggregateMode::WaitForAll));
        assert_eq!(agg.timeout, 600);
    }

    #[test]
    fn test_wave_config_defaults_without_new_fields() {
        // Existing YAML without concurrency/aggregate should parse with defaults
        let yaml = r#"
hats:
  builder:
    name: "Builder"
    description: "Builds code"
    triggers: ["build.task"]
    publishes: ["build.done"]
    instructions: "Build stuff."
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        let hat = config.hats.get("builder").unwrap();
        assert_eq!(hat.concurrency, 1);
        assert!(hat.aggregate.is_none());
    }

    #[test]
    fn test_wave_config_concurrency_zero_rejected() {
        let yaml = r#"
hats:
  worker:
    name: "Worker"
    description: "Parallel worker"
    triggers: ["work.item"]
    publishes: ["work.done"]
    instructions: "Do work."
    concurrency: 0
"#;
        let result = validate_yaml(yaml);

        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            matches!(&err, ConfigError::InvalidConcurrency { hat, .. } if hat == "worker"),
            "Expected InvalidConcurrency error, got: {:?}",
            err
        );
    }

    #[test]
    fn test_wave_config_aggregate_on_concurrent_hat_rejected() {
        // A hat cannot be both concurrent (concurrency > 1) and an aggregator
        let yaml = r#"
hats:
  hybrid:
    name: "Hybrid"
    description: "Invalid: both concurrent and aggregator"
    triggers: ["work.item"]
    publishes: ["work.done"]
    instructions: "Invalid config."
    concurrency: 3
    aggregate:
      mode: wait_for_all
      timeout: 300
"#;
        let result = validate_yaml(yaml);

        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            matches!(&err, ConfigError::AggregateOnConcurrentHat { hat, .. } if hat == "hybrid"),
            "Expected AggregateOnConcurrentHat error, got: {:?}",
            err
        );
    }

    #[test]
    fn test_wave_config_aggregate_on_non_concurrent_hat_valid() {
        // Aggregate on a hat with concurrency=1 (default) is valid
        let yaml = r#"
hats:
  aggregator:
    name: "Aggregator"
    description: "Collects results"
    triggers: ["work.done"]
    publishes: ["work.complete"]
    instructions: "Aggregate."
    aggregate:
      mode: wait_for_all
      timeout: 300
"#;
        let result = validate_yaml(yaml);

        assert!(
            result.is_ok(),
            "Aggregate on non-concurrent hat should be valid: {:?}",
            result.unwrap_err()
        );
    }

    // ── Event gates ─────────────────────────────────────────────────────────

    const GATE_HATS: &str = r#"
hats:
  builder:
    name: "Builder"
    description: "Builds"
    triggers: ["build.task"]
    publishes: ["foundation.done", "review.ready"]
"#;

    fn gate_config(gates_yaml: &str) -> RalphConfig {
        let yaml = format!("{GATE_HATS}{gates_yaml}");
        serde_yaml::from_str(&yaml).unwrap()
    }

    #[test]
    fn test_gates_default_empty() {
        let config: RalphConfig = serde_yaml::from_str("hats: {}").unwrap();
        assert!(config.gates.is_empty());
    }

    #[test]
    fn test_gates_parse_every_requirement_kind() {
        let config = gate_config(
            r#"
gates:
  - event: "foundation.done"
    requires:
      - field: commit
        verify: commit
  - event: "merge.done"
    requires:
      - field: merged
        verify: { commit: { reachable_from: "main", new: false } }
  - event: "review.ready"
    requires:
      - field: tests
        status: passed
      - field: coverage
        min: 80
        max: 100
      - command: ["python3", "-m", "unittest", "-q"]
        timeout: 300
    blocked: "review.blocked"
"#,
        );

        assert_eq!(config.gates.len(), 3);

        let foundation = &config.gates[0];
        assert_eq!(foundation.blocked_topic(), "foundation.blocked");
        let GateRequirement::Field(req) = &foundation.requires[0] else {
            panic!("expected field requirement");
        };
        assert_eq!(req.field, "commit");
        assert_eq!(
            req.verify.as_ref().unwrap().commit(),
            CommitVerify::default()
        );
        assert!(CommitVerify::default().new);
        assert_eq!(CommitVerify::default().reachable_from, "HEAD");

        let merge = &config.gates[1];
        assert_eq!(merge.blocked_topic(), "merge.blocked");
        let GateRequirement::Field(req) = &merge.requires[0] else {
            panic!("expected field requirement");
        };
        let commit = req.verify.as_ref().unwrap().commit();
        assert_eq!(commit.reachable_from, "main");
        assert!(!commit.new);

        let review = &config.gates[2];
        assert_eq!(review.blocked_topic(), "review.blocked");
        assert_eq!(review.requires.len(), 3);
        let GateRequirement::Field(tests) = &review.requires[0] else {
            panic!("expected field requirement");
        };
        assert_eq!(tests.status.as_deref(), Some("passed"));
        let GateRequirement::Field(coverage) = &review.requires[1] else {
            panic!("expected field requirement");
        };
        assert_eq!(coverage.min, Some(80.0));
        assert_eq!(coverage.max, Some(100.0));
        let GateRequirement::Command(cmd) = &review.requires[2] else {
            panic!("expected command requirement");
        };
        assert_eq!(cmd.command, vec!["python3", "-m", "unittest", "-q"]);
        assert_eq!(cmd.timeout, Some(300));

        assert!(config.validate().is_ok());
    }

    #[test]
    fn test_gate_blocked_topic_without_dot() {
        let gate = GateConfig {
            event: "LOOP_COMPLETE".to_string(),
            requires: vec![],
            blocked: None,
        };
        assert_eq!(gate.blocked_topic(), "LOOP_COMPLETE.blocked");
    }

    #[test]
    fn test_gate_unknown_requirement_key_rejected() {
        let yaml = format!(
            "{GATE_HATS}{}",
            r#"
gates:
  - event: "review.ready"
    requires:
      - feild: tests
"#
        );
        assert!(serde_yaml::from_str::<RalphConfig>(&yaml).is_err());
    }

    #[test]
    fn test_duplicate_gate_on_same_event_rejected() {
        let config = gate_config(
            r#"
gates:
  - event: "review.ready"
    requires: [{ field: tests }]
  - event: "review.ready"
    requires: [{ field: lint }]
"#,
        );
        let err = config.validate().unwrap_err();
        assert!(
            matches!(&err, ConfigError::DuplicateGate { event } if event == "review.ready"),
            "expected DuplicateGate, got {err:?}"
        );
    }

    #[test]
    fn test_gate_blocked_topic_must_differ_from_event_and_completion() {
        for (gate_yaml, blocked) in [
            // Explicitly blocked onto itself.
            (
                r#"event: "review.ready"
    blocked: "review.ready""#,
                "review.ready",
            ),
            // Default `<prefix>.blocked` of an event that is already `.blocked`.
            (r#"event: "build.blocked""#, "build.blocked"),
            (
                r#"event: "review.ready"
    blocked: "LOOP_COMPLETE""#,
                "LOOP_COMPLETE",
            ),
        ] {
            let config = gate_config(&format!(
                "\ngates:\n  - {gate_yaml}\n    requires:\n      - field: tests\n"
            ));
            let err = config.validate().unwrap_err();
            assert!(
                matches!(&err, ConfigError::GateBlockedTopic { blocked: b, .. } if b == blocked),
                "{gate_yaml}: expected GateBlockedTopic, got {err:?}"
            );
            assert!(err.to_string().contains("Fix:"), "{err}");
        }

        let config = gate_config(
            "\ngates:\n  - event: \"review.ready\"\n    blocked: \"review.rejected\"\n    requires:\n      - field: tests\n",
        );
        assert!(config.validate().is_ok());
    }

    #[test]
    fn test_gate_blocked_topic_must_not_be_checked_elsewhere() {
        // Blocked events are not gated again and skip Ralph's own checks, so a
        // blocked topic that is another gate's event, a hard-coded checked
        // topic, or the cancellation promise would act as if the event passed.
        let cases = [
            (
                "\ngates:\n  - event: \"review.ready\"\n    blocked: \"merge.done\"\n    requires:\n      - field: tests\n  - event: \"merge.done\"\n    requires:\n      - field: tests\n",
                "merge.done",
            ),
            (
                "\ngates:\n  - event: \"merge.done\"\n    requires:\n      - field: tests\n  - event: \"review.ready\"\n    blocked: \"merge.done\"\n    requires:\n      - field: tests\n",
                "merge.done",
            ),
            (
                "\nevent_loop:\n  cancellation_promise: \"loop.cancel\"\ngates:\n  - event: \"review.ready\"\n    blocked: \"loop.cancel\"\n    requires:\n      - field: tests\n",
                "loop.cancel",
            ),
        ];
        let special = ["build.done", "review.done", "verify.passed"].map(|topic| {
            (
                format!(
                    "\ngates:\n  - event: \"review.ready\"\n    blocked: \"{topic}\"\n    requires:\n      - field: tests\n"
                ),
                topic,
            )
        });
        for (yaml, blocked) in cases
            .iter()
            .map(|(yaml, blocked)| ((*yaml).to_string(), *blocked))
            .chain(special)
        {
            let err = gate_config(&yaml).validate().unwrap_err();
            assert!(
                matches!(&err, ConfigError::GateBlockedTopic { blocked: b, .. } if b == blocked),
                "{yaml}: expected GateBlockedTopic, got {err:?}"
            );
            assert!(err.to_string().contains("Fix:"), "{err}");
        }

        // An empty cancellation promise (the default) does not match an
        // empty-looking blocked topic, and a chain of distinct topics is fine.
        let config = gate_config(
            "\ngates:\n  - event: \"review.ready\"\n    blocked: \"review.rejected\"\n    requires:\n      - field: tests\n  - event: \"merge.done\"\n    blocked: \"merge.failed\"\n    requires:\n      - field: tests\n",
        );
        assert!(config.validate().is_ok());
    }

    #[test]
    fn test_gate_command_with_empty_argv_rejected() {
        for argv in ["[]", r#"["  "]"#] {
            let config = gate_config(&format!(
                "\ngates:\n  - event: \"review.ready\"\n    requires:\n      - command: {argv}\n"
            ));
            let err = config.validate().unwrap_err();
            assert!(
                matches!(&err, ConfigError::EmptyGateCommand { event } if event == "review.ready"),
                "argv {argv}: expected EmptyGateCommand, got {err:?}"
            );
        }
    }

    #[test]
    fn test_gate_strings_with_nul_rejected() {
        // YAML's "\0" escape decodes to a NUL, which no spawned argv can carry.
        for (requirement, field) in [
            (r#"command: ["sh", "-c", "true\0"]"#, "command"),
            (
                r#"field: "commit"
        verify: { commit: { reachable_from: "main\0" } }"#,
                "reachable_from",
            ),
        ] {
            let config = gate_config(&format!(
                "\ngates:\n  - event: \"review.ready\"\n    requires:\n      - {requirement}\n"
            ));
            let err = config.validate().unwrap_err();
            assert!(
                matches!(&err, ConfigError::GateValueHasNul { event, field: f } if event == "review.ready" && f == field),
                "{field}: expected GateValueHasNul, got {err:?}"
            );
        }
    }

    #[test]
    fn test_gate_on_unpublished_event_warns() {
        let config = gate_config(
            r#"
gates:
  - event: "nobody.publishes.this"
    requires: [{ field: commit }]
"#,
        );
        let warnings = config.validate().unwrap();
        assert!(
            warnings.iter().any(|w| matches!(
                w,
                ConfigWarning::InvalidValue { field, .. } if field == "gates[0].event"
            )),
            "expected unpublished-event warning, got {warnings:?}"
        );
    }

    #[test]
    fn test_gate_on_published_or_completion_event_does_not_warn() {
        let config = gate_config(
            r#"
gates:
  - event: "foundation.done"
    requires: [{ field: commit }]
  - event: "LOOP_COMPLETE"
    requires: [{ field: summary }]
"#,
        );
        let warnings = config.validate().unwrap();
        assert!(
            !warnings
                .iter()
                .any(|w| matches!(w, ConfigWarning::InvalidValue { field, .. } if field.starts_with("gates"))),
            "unexpected gate warning: {warnings:?}"
        );
    }

    #[test]
    fn test_gate_matches_wildcard_publishes() {
        let yaml = r#"
hats:
  builder:
    name: "Builder"
    description: "Builds"
    triggers: ["build.task"]
    publishes: ["clean.*"]
gates:
  - event: "clean.done"
    requires: [{ field: commit }]
"#;
        let config: RalphConfig = serde_yaml::from_str(yaml).unwrap();
        let warnings = config.validate().unwrap();
        assert!(
            !warnings
                .iter()
                .any(|w| matches!(w, ConfigWarning::InvalidValue { field, .. } if field.starts_with("gates"))),
            "unexpected gate warning: {warnings:?}"
        );
    }
    const SCRIPT_HAT_BASE: &str = r#"
hats:
  advance:
    name: "Queue keeper"
    description: "Advances the queue"
    triggers: ["queue.start"]
    publishes: ["queue.advance"]
"#;

    fn script_hat_config(extra: &str) -> RalphConfig {
        let yaml = format!("{SCRIPT_HAT_BASE}{extra}");
        serde_yaml::from_str(&yaml).unwrap()
    }

    #[test]
    fn test_script_hat_run_parses_string_and_argv() {
        let config = script_hat_config("    run: \"sh scripts/advance.sh\"\n");
        let hat = &config.hats["advance"];
        assert!(hat.is_script());
        assert_eq!(
            hat.run.as_ref().unwrap().argv(),
            vec!["sh", "-c", "sh scripts/advance.sh"]
        );

        let config = script_hat_config("    run: [\"python3\", \"step.py\", \"--x\"]\n");
        assert_eq!(
            config.hats["advance"].run.as_ref().unwrap().argv(),
            vec!["python3", "step.py", "--x"]
        );
        assert!(config.validate().is_ok());

        let config = script_hat_config("    instructions: \"Do it\"\n");
        assert!(!config.hats["advance"].is_script());
        assert!(config.hats["advance"].run.is_none());
    }

    #[test]
    fn test_script_hat_run_rejects_non_string_values() {
        for run in ["run: 42", "run: [\"sh\", 1]", "run: { cmd: x }"] {
            let yaml = format!("{SCRIPT_HAT_BASE}    {run}\n");
            assert!(
                serde_yaml::from_str::<RalphConfig>(&yaml).is_err(),
                "{run} should not parse"
            );
        }
    }

    #[test]
    fn test_script_hat_with_instructions_rejected_naming_hat() {
        for (extra, field) in [
            (
                "    run: \"true\"\n    instructions: \"Do the thing\"\n",
                "instructions",
            ),
            (
                "    run: \"true\"\n    extra_instructions: [\"More\"]\n",
                "extra_instructions",
            ),
        ] {
            let err = script_hat_config(extra).validate().unwrap_err();
            assert!(
                matches!(&err, ConfigError::ScriptHatWithInstructions { hat, field: f } if hat == "advance" && f == field),
                "{field}: expected ScriptHatWithInstructions, got {err:?}"
            );
            let message = err.to_string();
            assert!(message.contains("'advance'"), "message: {message}");
            assert!(message.contains(field), "message: {message}");
        }
    }

    /// The CLI normalizes before it validates. Normalizing merges
    /// `extra_instructions` into `instructions`, which must not hide the
    /// field the user actually set on a script hat.
    #[test]
    fn test_script_hat_extra_instructions_named_after_normalize() {
        let mut config =
            script_hat_config("    run: \"true\"\n    extra_instructions: [\"More\"]\n");
        config.normalize();
        let err = config.validate().unwrap_err();
        assert!(
            matches!(&err, ConfigError::ScriptHatWithInstructions { hat, field } if hat == "advance" && field == "extra_instructions"),
            "expected extra_instructions, got {err:?}"
        );
    }

    /// Ralph never accepts a completion promise from `default_publishes`, so
    /// a script hat with one would rerun until the loop goes stale.
    #[test]
    fn test_script_hat_default_publishes_completion_promise_rejected() {
        let err =
            script_hat_config("    run: \"true\"\n    default_publishes: \"LOOP_COMPLETE\"\n")
                .validate()
                .unwrap_err();
        assert!(
            matches!(&err, ConfigError::ScriptHatDefaultCompletion { hat, promise } if hat == "advance" && promise == "LOOP_COMPLETE"),
            "expected ScriptHatDefaultCompletion, got {err:?}"
        );
        assert!(err.to_string().contains("'advance'"), "{err}");

        // Another default topic is fine, and so is a model hat defaulting to
        // the promise (Ralph asks it for an explicit event instead).
        assert!(
            script_hat_config("    run: \"true\"\n    default_publishes: \"queue.advance\"\n")
                .validate()
                .is_ok()
        );
        assert!(
            script_hat_config(
                "    instructions: \"Finish\"\n    default_publishes: \"LOOP_COMPLETE\"\n"
            )
            .validate()
            .is_ok()
        );
    }

    #[test]
    fn test_script_hat_with_concurrency_rejected() {
        let err = script_hat_config("    run: \"true\"\n    concurrency: 3\n")
            .validate()
            .unwrap_err();
        assert!(
            matches!(&err, ConfigError::ScriptHatConcurrency { hat, value: 3 } if hat == "advance"),
            "expected ScriptHatConcurrency, got {err:?}"
        );
        // concurrency 1 is the default and is fine.
        assert!(
            script_hat_config("    run: \"true\"\n    concurrency: 1\n")
                .validate()
                .is_ok()
        );
    }

    #[test]
    fn test_script_hat_empty_run_rejected() {
        for run in [
            "run: \"\"",
            "run: \"   \"",
            "run: []",
            "run: [\"\"]",
            "run: [\" \", \"x\"]",
        ] {
            let err = script_hat_config(&format!("    {run}\n"))
                .validate()
                .unwrap_err();
            assert!(
                matches!(&err, ConfigError::EmptyScriptHatRun { hat } if hat == "advance"),
                "{run}: expected EmptyScriptHatRun, got {err:?}"
            );
        }
    }

    #[test]
    fn test_script_hat_run_with_nul_rejected() {
        for run in ["run: \"true\\0\"", "run: [\"sh\", \"-c\", \"a\\0b\"]"] {
            let err = script_hat_config(&format!("    {run}\n"))
                .validate()
                .unwrap_err();
            assert!(
                matches!(&err, ConfigError::ScriptHatRunHasNul { hat } if hat == "advance"),
                "{run}: expected ScriptHatRunHasNul, got {err:?}"
            );
        }
    }

    #[test]
    fn test_script_hat_ignored_fields_warn() {
        let config = script_hat_config(
            "    run: \"true\"\n    backend: \"claude\"\n    backend_args: [\"--model\", \"x\"]\n    effort: high\n    model: m\n    disallowed_tools: [\"Edit\"]\n",
        );
        let warnings = config.validate().unwrap();
        for field in [
            "backend",
            "backend_args",
            "effort",
            "model",
            "disallowed_tools",
        ] {
            let expected = format!("hats.advance.{field}");
            assert!(
                warnings.iter().any(|w| matches!(w, ConfigWarning::InvalidValue { field, message } if *field == expected && message.contains("ignored"))),
                "no warning for {expected}: {warnings:?}"
            );
        }

        // A model hat with the same fields gets no such warning.
        let config = script_hat_config(
            "    instructions: \"x\"\n    backend: \"claude\"\n    effort: high\n    model: m\n    disallowed_tools: [\"Edit\"]\n",
        );
        let warnings = config.validate().unwrap();
        assert!(
            !warnings
                .iter()
                .any(|w| matches!(w, ConfigWarning::InvalidValue { field, .. } if field.starts_with("hats."))),
            "unexpected warning: {warnings:?}"
        );

        // Suppressed warnings stay suppressed; errors still fire.
        let mut config = script_hat_config("    run: \"true\"\n    effort: high\n");
        config.suppress_warnings = true;
        assert!(config.validate().unwrap().is_empty());
    }

    #[test]
    fn test_max_script_runs_default_and_zero_rejected() {
        let config: RalphConfig = serde_yaml::from_str("hats: {}").unwrap();
        assert_eq!(config.event_loop.max_script_runs, 500);
        assert_eq!(EventLoopConfig::default().max_script_runs, 500);

        let config: RalphConfig =
            serde_yaml::from_str("event_loop:\n  max_script_runs: 7\n").unwrap();
        assert_eq!(config.event_loop.max_script_runs, 7);

        let config: RalphConfig =
            serde_yaml::from_str("event_loop:\n  max_script_runs: 0\n").unwrap();
        assert!(matches!(
            config.validate().unwrap_err(),
            ConfigError::InvalidMaxScriptRuns
        ));
    }
}
