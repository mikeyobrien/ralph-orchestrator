//! CLI commands for the `ralph hats` namespace.
//!
//! Manage and inspect configured hats.
//!
//! Subcommands:
//! - `list`: Show all configured hats (Name, Description)
//! - `show`: Show detailed configuration for a specific hat

use crate::backend_support;
use crate::display::{Styled, colors};
use crate::preflight;
use crate::{ConfigSource, HatsSource, is_toml_preset_dir};
use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use indicatif::{ProgressBar, ProgressStyle};
use ralph_adapters::{CliBackend, detect_backend_default};
use ralph_core::{
    COORDINATOR_FRAGMENT_TARGET, HatConfig, HatRegistry, RalphConfig, truncate_with_ellipsis,
};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// Manage configured hats.
#[derive(Parser, Debug)]
pub struct HatsArgs {
    #[command(subcommand)]
    pub command: Option<HatsCommands>,
}

#[derive(Subcommand, Debug)]
pub enum HatsCommands {
    /// Render an offline evidence packet from DIR/packet.json with Node.js.
    Evidence {
        /// Directory containing the packet and its redacted records.
        dir: PathBuf,
        /// Exercise the packet using Playwright and verify A4 and Letter PDFs.
        #[arg(long)]
        check: bool,
    },
    /// Validate hat topology and report issues
    Validate {
        /// Also sanity-check hat instructions against the topology
        ///
        /// Scans each hat's `instructions` (plus `.ralph/agent/<hat-id>.md` when
        /// present) for event topics and warns when they disagree with the
        /// hat's `publishes` / `triggers` in the config.
        #[arg(short = 'i', long = "instructions")]
        instructions: bool,
    },
    /// Display hat topology graph
    Graph {
        /// Output format (unicode, ascii, compact, mermaid render locally; ai calls a model)
        #[arg(long, default_value = "unicode")]
        format: GraphFormat,
        /// Backend for `--format ai` model-generated diagrams (a catalogued backend id
        /// or `custom`; run `ralph doctor` for the full list). Ignored by local formats.
        #[arg(short = 'b', long = "backend")]
        backend: Option<String>,
    },
    /// List all configured hats (default if no subcommand)
    List {
        /// Output format (table, json)
        #[arg(long, default_value = "table")]
        format: ListFormat,
    },
    /// Show detailed configuration for a specific hat
    Show(ShowArgs),
    /// List all presets discoverable on this system (both YAML and TOML formats).
    ///
    /// Walks the same resolver paths used by `-H <name>`:
    ///   1. `./presets/<name>/`
    ///   2. `$XDG_CONFIG_HOME/ralph/presets/<name>/`
    ///   3. `$HOME/.config/ralph/presets/<name>/`
    ///   4. `$HOME/.config/autoloop/presets/<name>/` (shared with autoloop CLI)
    ///   5. `$RALPH_PRESETS_DIR/<name>/`
    ///   6. `$AUTOLOOP_PRESETS_DIR/<name>/` (deprecated alias for #5)
    ///
    /// A preset is either a `.yml`/`.yaml` file (ralph's native shape) or a
    /// directory containing `autoloops.toml` + `topology.toml` (multi-file TOML shape).
    ListPresets {
        /// Output format (table, json)
        #[arg(long, default_value = "table")]
        format: ListFormat,
    },
}

#[derive(ValueEnum, Clone, Debug, Default)]
pub enum GraphFormat {
    /// Unicode box-drawing characters (┌─┐│└┘▶) - rendered locally, deterministic
    #[default]
    Unicode,
    /// Pure ASCII characters (+--| chars) - rendered locally, deterministic
    Ascii,
    /// Compact single-glyph nodes - rendered locally, deterministic
    Compact,
    /// Raw Mermaid syntax - rendered locally, deterministic
    Mermaid,
    /// AI-generated diagram - calls a model via the configured backend
    Ai,
}

#[derive(ValueEnum, Clone, Debug, Default)]
pub enum ListFormat {
    #[default]
    Table,
    Json,
}

#[derive(Parser, Debug)]
pub struct ShowArgs {
    /// Name of the hat to show (ID or display name)
    pub name: String,
}

/// Feed the shipped code through stdin so the preset works outside a Ralph checkout.
/// User evidence is read as data by the renderer and never interpolated into code.
pub(crate) fn render_evidence(dir: &Path, check: bool) -> Result<()> {
    let mut node = Command::new("node");
    node.arg("--input-type=commonjs").arg("-").arg(dir);
    if check {
        node.arg("--check");
    }
    let mut child = node
        .stdin(Stdio::piped())
        .spawn()
        .context("Evidence rendering requires Node.js")?;
    let mut input = child.stdin.take().context("Missing Node stdin")?;
    let template = include_str!("../presets/astra/template.html");
    let sent = writeln!(
        input,
        "const template = {};",
        serde_json::to_string(template)?
    )
    .and_then(|()| input.write_all(include_bytes!("../presets/astra/render.cjs")))
    .and_then(|()| input.write_all(include_bytes!("../presets/astra/check.cjs")));
    drop(input);
    let status = child.wait()?;
    sent?;
    anyhow::ensure!(status.success(), "Evidence generation failed ({status})");
    Ok(())
}

/// Execute a hats command.
pub async fn execute(
    config_sources: &[ConfigSource],
    hats_source: Option<&HatsSource>,
    args: HatsArgs,
    use_colors: bool,
) -> Result<()> {
    let mut stdout = std::io::stdout();

    if let Some(HatsCommands::Evidence { dir, check }) = &args.command {
        return render_evidence(dir, *check);
    }

    // ListPresets doesn't need a loaded config; it's pure filesystem discovery.
    // Short-circuit before preflight so users can run it outside any ralph
    // workspace (matches `kubectl config get-contexts` style ergonomics).
    if let Some(HatsCommands::ListPresets { format }) = &args.command {
        let presets = discover_presets();
        return match format {
            ListFormat::Table => list_presets_table(&mut stdout, &presets, use_colors),
            ListFormat::Json => list_presets_json(&mut stdout, &presets),
        };
    }

    let config = preflight::load_config_for_preflight(config_sources, hats_source)
        .await
        .context("Failed to load config for hats")?;

    let registry = HatRegistry::from_config(&config);

    match args.command {
        None
        | Some(HatsCommands::List {
            format: ListFormat::Table,
        }) => list_hats(&mut stdout, &registry, use_colors),
        Some(HatsCommands::List {
            format: ListFormat::Json,
        }) => list_hats_json(&mut stdout, &registry),
        Some(HatsCommands::Show(show_args)) => {
            show_hat(&mut stdout, &registry, &show_args.name, use_colors)
        }
        Some(HatsCommands::Validate { instructions }) => validate_hats(
            &mut stdout,
            &config,
            &registry,
            use_colors,
            instructions
                .then(|| PathBuf::from(".ralph/agent"))
                .as_deref(),
        ),
        Some(HatsCommands::Graph { format, backend }) => {
            graph_hats(&mut stdout, &config, &registry, format, backend.as_deref())
        }
        Some(HatsCommands::ListPresets { .. } | HatsCommands::Evidence { .. }) => {
            unreachable!("handled above")
        }
    }
}

/// Preset file format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PresetFormat {
    /// Native ralph shape: a single `.yml` / `.yaml` file.
    Yaml,
    /// Multi-file TOML shape: a directory with `autoloops.toml` + `topology.toml`.
    Toml,
}

impl PresetFormat {
    fn label(self) -> &'static str {
        match self {
            PresetFormat::Yaml => "yaml",
            PresetFormat::Toml => "toml",
        }
    }
}

/// A single discovered preset (any format).
#[derive(Debug, Clone, serde::Serialize)]
pub struct DiscoveredPreset {
    /// Preset name (file stem for YAML, directory basename for TOML).
    pub name: String,
    /// Absolute path to the preset file or directory.
    pub path: PathBuf,
    /// Which resolver path class matched (`project`, `xdg`, `home`, `autoloop`, `env`).
    pub source: &'static str,
    /// Format on disk.
    pub format: PresetFormat,
    /// One-line description if discoverable.
    pub description: Option<String>,
}

/// Walk the preset resolver paths and return every preset found.
///
/// Covers BOTH preset formats:
/// - YAML single-file presets (`<root>/*.yml`)
/// - TOML multi-file preset directories (`<root>/<name>/autoloops.toml + topology.toml`)
///
/// Roots, in order:
/// 1. `./presets/` (project-local)
/// 2. `$XDG_CONFIG_HOME/ralph/presets/` (user, canonical)
/// 3. `$HOME/.config/ralph/presets/` (user, fallback for #2)
/// 4. `$HOME/.config/autoloop/presets/` (shared with autoloop CLI; back-compat)
/// 5. `$RALPH_PRESETS_DIR/` (explicit override)
/// 6. `$AUTOLOOP_PRESETS_DIR/` (deprecated alias for #5)
///
/// First-wins on name collisions.
pub(crate) fn discover_presets() -> Vec<DiscoveredPreset> {
    let mut roots: Vec<(&'static str, PathBuf)> = Vec::new();

    roots.push(("project", PathBuf::from("presets")));
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        roots.push(("xdg", PathBuf::from(xdg).join("ralph/presets")));
    }
    if let Ok(home) = std::env::var("HOME") {
        let home = PathBuf::from(home);
        roots.push(("home", home.join(".config/ralph/presets")));
        roots.push(("autoloop", home.join(".config/autoloop/presets")));
    }
    if let Ok(explicit) = std::env::var("RALPH_PRESETS_DIR") {
        roots.push(("env", PathBuf::from(explicit)));
    }
    if let Ok(explicit) = std::env::var("AUTOLOOP_PRESETS_DIR") {
        roots.push(("env", PathBuf::from(explicit)));
    }

    discover_in_roots(&roots)
}

/// Inner discovery that takes explicit roots so tests can exercise the logic
/// without mutating process-wide environment variables (crate forbids unsafe,
/// which `std::env::set_var` requires).
fn discover_in_roots(roots: &[(&'static str, PathBuf)]) -> Vec<DiscoveredPreset> {
    // Preserve first-wins semantics by keying on name and skipping duplicates.
    let mut by_name: BTreeMap<String, DiscoveredPreset> = BTreeMap::new();
    for (source, root) in roots {
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(discovered) = classify_entry(&path, source) else {
                continue;
            };
            // Skip if already discovered in an earlier root (first-wins).
            if by_name.contains_key(&discovered.name) {
                continue;
            }
            by_name.insert(discovered.name.clone(), discovered);
        }
    }
    by_name.into_values().collect()
}

/// Classify a filesystem entry as a YAML preset, TOML preset dir, or neither.
fn classify_entry(path: &Path, source: &'static str) -> Option<DiscoveredPreset> {
    if is_toml_preset_dir(path) {
        let name = path.file_name()?.to_str()?.to_string();
        return Some(DiscoveredPreset {
            name,
            path: path.to_path_buf(),
            source,
            format: PresetFormat::Toml,
            description: read_toml_preset_description(path),
        });
    }
    if is_yaml_preset_file(path) {
        let name = path.file_stem()?.to_str()?.to_string();
        return Some(DiscoveredPreset {
            name,
            path: path.to_path_buf(),
            source,
            format: PresetFormat::Yaml,
            description: read_yaml_preset_description(path),
        });
    }
    None
}

/// True if `path` is a readable `.yml` / `.yaml` file.
fn is_yaml_preset_file(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("yml" | "yaml")
    )
}

/// Read a one-line description from a TOML preset directory: `README.md`
/// first prose line, falling back to the first `#` comment in `autoloops.toml`.
fn read_toml_preset_description(preset_dir: &Path) -> Option<String> {
    if let Some(desc) = first_readme_prose_line(&preset_dir.join("README.md")) {
        return Some(desc);
    }
    let autoloops = preset_dir.join("autoloops.toml");
    if let Ok(contents) = std::fs::read_to_string(&autoloops) {
        for line in contents.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("# ") {
                let rest = rest.trim();
                if !rest.is_empty() {
                    return Some(truncate_with_ellipsis(rest, 80));
                }
            }
        }
    }
    None
}

/// Read a one-line description from a YAML preset: first `#` comment line
/// in the file (skipping shebang / blank / ABOUTME preamble).
fn read_yaml_preset_description(path: &Path) -> Option<String> {
    let contents = std::fs::read_to_string(path).ok()?;
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("# ") {
            let rest = rest.trim();
            if rest.is_empty() || rest.eq_ignore_ascii_case("ralph.yml") {
                continue;
            }
            return Some(truncate_with_ellipsis(rest, 80));
        }
        // First non-comment line means no header block — give up.
        return None;
    }
    None
}

/// Return the first non-empty, non-heading line of `README.md`, or the first
/// heading's text if no prose line exists.
fn first_readme_prose_line(readme: &Path) -> Option<String> {
    let contents = std::fs::read_to_string(readme).ok()?;
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        return Some(truncate_with_ellipsis(trimmed, 80));
    }
    for line in contents.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("# ") {
            return Some(truncate_with_ellipsis(rest.trim(), 80));
        }
    }
    None
}

fn list_presets_table<W: Write>(
    writer: &mut W,
    presets: &[DiscoveredPreset],
    _use_colors: bool,
) -> Result<()> {
    if presets.is_empty() {
        writeln!(
            writer,
            "No presets found. Searched:\n  - ./presets/\n  - $XDG_CONFIG_HOME/ralph/presets/\n  - $HOME/.config/ralph/presets/\n  - $HOME/.config/autoloop/presets/\n  - $RALPH_PRESETS_DIR/\n  - $AUTOLOOP_PRESETS_DIR/ (deprecated)\n\nDrop a YAML preset or TOML-dir preset in any of the above. Example:\n  mkdir -p ~/.config/ralph/presets\n  ln -s /path/to/autoloop/packages/presets/presets/autocode ~/.config/ralph/presets/\n\nOr set:  export RALPH_PRESETS_DIR=/path/to/your/presets"
        )?;
        return Ok(());
    }

    writeln!(
        writer,
        "{:<22} {:<6} {:<9} DESCRIPTION",
        "PRESET", "FORMAT", "SOURCE"
    )?;
    writeln!(writer, "{}", "-".repeat(80))?;

    for p in presets {
        let desc = p.description.as_deref().unwrap_or("-");
        let desc = truncate_with_ellipsis(desc, 40);
        writeln!(
            writer,
            "{:<22} {:<6} {:<9} {}",
            p.name,
            p.format.label(),
            p.source,
            desc
        )?;
    }
    writeln!(writer)?;
    writeln!(
        writer,
        "Run a preset with:  ralph run -H <PRESET> -P PROMPT.md"
    )?;
    Ok(())
}

fn list_presets_json<W: Write>(writer: &mut W, presets: &[DiscoveredPreset]) -> Result<()> {
    serde_json::to_writer_pretty(&mut *writer, presets)?;
    writeln!(writer)?;
    Ok(())
}

fn list_hats_json<W: Write>(writer: &mut W, registry: &HatRegistry) -> Result<()> {
    let hats: Vec<_> = registry.all().collect();
    serde_json::to_writer_pretty(&mut *writer, &hats)?;
    writeln!(writer)?;
    Ok(())
}

fn list_hats<W: Write>(writer: &mut W, registry: &HatRegistry, _use_colors: bool) -> Result<()> {
    if registry.is_empty() {
        writeln!(
            writer,
            "No custom hats configured (using default HatlessRalph coordination)."
        )?;
        return Ok(());
    }

    writeln!(writer, "{:<20} DESCRIPTION", "HAT")?;
    writeln!(writer, "{}", "-".repeat(80))?;

    // Sort by name for consistent output
    let mut hats: Vec<_> = registry.all().collect();
    hats.sort_by(|a, b| a.name.cmp(&b.name));

    for hat in hats {
        let desc = if hat.description.is_empty() {
            "-"
        } else {
            &hat.description
        };

        // Truncate desc if too long
        let desc = truncate_with_ellipsis(desc, 55);

        writeln!(writer, "{:<20} {}", hat.name, desc)?;
    }
    Ok(())
}

/// Validates hat topology.
///
/// When `instructions_dir` is `Some`, instruction text is also cross-checked
/// against the topology; instruction files are resolved as
/// `<instructions_dir>/<hat-id>.md` and appended to the hat's inline
/// `instructions`. `None` runs topology checks only.
fn validate_hats<W: Write>(
    writer: &mut W,
    config: &RalphConfig,
    registry: &HatRegistry,
    use_colors: bool,
    instructions_dir: Option<&Path>,
) -> Result<()> {
    writeln!(writer, "Hat Topology Validation")?;
    writeln!(writer, "=======================")?;
    writeln!(writer)?;

    if registry.is_empty() {
        writeln!(writer, "No hats configured (solo mode).")?;
        // The coordinator still runs, so its fragments are worth checking.
        if config.fragments.is_empty() {
            return Ok(());
        }
        writeln!(writer)?;
    } else {
        writeln!(writer, "Hats: {} configured", registry.len())?;
        if let Some(start) = &config.event_loop.starting_event {
            writeln!(writer, "Entry: task.start -> {}", start)?;
        } else {
            writeln!(writer, "Entry: task.start (Ralph coordinates)")?;
        }
        writeln!(writer)?;
    }

    writeln!(writer, "Checks:")?;

    let mut warnings = 0;
    let mut errors = 0;

    // 0. The config rules `ralph run` enforces at load (for example a
    //    fragment naming a script hat), so validate never passes a config
    //    that run would reject.
    if let Err(e) = config.validate() {
        print_check(
            writer,
            CheckResult::Error,
            &format!("Config is invalid: {e}"),
            use_colors,
        )?;
        errors += 1;
    }

    if !registry.is_empty() {
        let (topology_warnings, topology_errors) =
            check_topology(writer, config, registry, use_colors)?;
        warnings += topology_warnings;
        errors += topology_errors;

        // 4. Instruction sanity (opt-in via --instructions)
        if let Some(dir) = instructions_dir {
            warnings += check_instructions(writer, config, registry, use_colors, dir)?;
        }
    }

    // 5. Model-specific fragments: which apply where, and any that apply nowhere
    let fragment_targets = fragment_targets(config);
    warnings += check_unmatched_fragments(writer, config, &fragment_targets, use_colors)?;
    print_fragment_report(writer, &fragment_targets)?;

    writeln!(writer)?;
    if errors > 0 {
        writeln!(
            writer,
            "Result: Invalid ({} errors, {} warnings)",
            errors, warnings
        )?;
        // Return error to propagate failure to main
        return Err(anyhow::anyhow!("Validation failed with {} errors", errors));
    } else if warnings > 0 {
        writeln!(writer, "Result: Valid ({} warnings)", warnings)?;
    } else {
        writeln!(writer, "Result: Valid")?;
    }
    Ok(())
}

/// Starting-event, orphan-event, and dead-end checks. Returns
/// `(warnings, errors)`.
fn check_topology<W: Write>(
    writer: &mut W,
    config: &RalphConfig,
    registry: &HatRegistry,
    use_colors: bool,
) -> Result<(usize, usize)> {
    let mut warnings = 0;
    let mut errors = 0;
    // 1. Starting event validation
    if let Some(start) = &config.event_loop.starting_event {
        if registry.has_subscriber(start) {
            let hat = registry.get_for_topic(start).unwrap();
            print_check(
                writer,
                CheckResult::Ok,
                &format!("Starting event '{}' has subscriber ({})", start, hat.name),
                use_colors,
            )?;
        } else {
            print_check(
                writer,
                CheckResult::Error,
                &format!("starting_event '{}' has no subscribers", start),
                use_colors,
            )?;
            errors += 1;
        }
    }

    // 2. Orphan event detection (published but no subscribers)
    for hat in registry.all() {
        for pub_event in &hat.publishes {
            let topic = pub_event.as_str();
            // Ignore loop completion/cancellation promises and required gate events
            if topic == config.event_loop.completion_promise
                || topic == config.event_loop.cancellation_promise
                || config.event_loop.required_events.iter().any(|e| e == topic)
            {
                continue;
            }
            // Ignore if Ralph subscribes (task.start, etc - though Ralph usually PUBLISHES task.start)
            // Ralph conceptually subscribes to everything as fallback, but we want to warn if no SPECIFIC hat handles it.
            if !registry.has_subscriber(topic) {
                print_check(
                    writer,
                    CheckResult::Warn,
                    &format!(
                        "Event '{}' published by '{}' has no hat subscribers",
                        topic, hat.name
                    ),
                    use_colors,
                )?;
                warnings += 1;
            }
        }
    }

    // Terminal hats may signal completion without publishing an event.
    if registry.all().all(|hat| !hat.publishes.is_empty()) {
        print_check(writer, CheckResult::Ok, "No dead-end hats", use_colors)?;
    }

    Ok((warnings, errors))
}

/// A prompt that fragments can target: a hat, or the coordinator.
struct FragmentTarget<'a> {
    id: &'a str,
    /// Effective model, as fragment matching sees it.
    model: Option<&'a str>,
    is_script: bool,
    /// Indices into `config.fragments` that apply, in config order.
    indices: Vec<usize>,
}

/// Every hat (sorted by ID) and then the coordinator, with the fragments
/// that config load resolved for each. Empty when there are no fragments.
fn fragment_targets(config: &RalphConfig) -> Vec<FragmentTarget<'_>> {
    if config.fragments.is_empty() {
        return Vec::new();
    }
    let mut hats: Vec<(&String, &HatConfig)> = config.hats.iter().collect();
    hats.sort_by_key(|(id, _)| id.as_str());
    hats.into_iter()
        .map(|(id, hat)| FragmentTarget {
            id,
            model: config.hat_model(id),
            is_script: hat.is_script(),
            indices: config.fragment_indices_for_hat(id),
        })
        .chain(std::iter::once(FragmentTarget {
            id: COORDINATOR_FRAGMENT_TARGET,
            model: config.coordinator_model(),
            is_script: false,
            indices: config.coordinator_fragment_indices(),
        }))
        .collect()
}

/// Warns once per fragment that applies to no hat and not to the
/// coordinator: usually a typo in a model glob or a hat ID. Returns the
/// warning count.
fn check_unmatched_fragments<W: Write>(
    writer: &mut W,
    config: &RalphConfig,
    targets: &[FragmentTarget<'_>],
    use_colors: bool,
) -> Result<usize> {
    let mut warnings = 0;
    for (index, fragment) in config.fragments.iter().enumerate() {
        if targets.iter().any(|t| t.indices.contains(&index)) {
            continue;
        }
        let mut msg = format!(
            "fragments[{index}] matches no hat or the coordinator (models: {:?}",
            fragment.models
        );
        if let Some(hats) = &fragment.hats {
            msg.push_str(&format!(", hats: {hats:?}"));
        }
        msg.push(')');
        print_check(writer, CheckResult::Warn, &msg, use_colors)?;
        warnings += 1;
    }
    if warnings == 0 && !config.fragments.is_empty() {
        print_check(
            writer,
            CheckResult::Ok,
            "Every fragment applies",
            use_colors,
        )?;
    }
    Ok(warnings)
}

/// Prints which fragments apply to which prompt. Nothing when there are no
/// fragments; a hat with no known model lists no fragments.
fn print_fragment_report<W: Write>(writer: &mut W, targets: &[FragmentTarget<'_>]) -> Result<()> {
    if targets.is_empty() {
        return Ok(());
    }
    writeln!(writer)?;
    writeln!(writer, "Fragments:")?;
    for target in targets {
        let model = match (target.is_script, target.model) {
            (true, _) => "(script hat)".to_string(),
            (false, Some(model)) => model.to_string(),
            (false, None) => "(no model)".to_string(),
        };
        let applied = if target.indices.is_empty() {
            "none".to_string()
        } else {
            target
                .indices
                .iter()
                .map(|i| format!("fragments[{i}]"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let note = if target.id == COORDINATOR_FRAGMENT_TARGET {
            "  (coordinator)"
        } else {
            ""
        };
        writeln!(writer, "  {:<20} {:<24} {applied}{note}", target.id, model)?;
    }
    Ok(())
}

/// Cross-checks instruction text against hat topology. Returns warning count.
///
/// Two low-noise signals, both warnings (instructions are prose; they never
/// hard-fail validation):
///   1. `emit <topic>` sites whose topic is not in that hat's `publishes`.
///   2. Backticked topics that belong to *another* hat (classic copy-paste).
///
/// Prose that merely names a topic without backticks is ignored, as are
/// backticked tokens that aren't topics anywhere in the config.
fn check_instructions<W: Write>(
    writer: &mut W,
    config: &RalphConfig,
    registry: &HatRegistry,
    use_colors: bool,
    instructions_dir: &Path,
) -> Result<usize> {
    let mut warnings = 0;

    // Literal topics known to the topology (wildcards excluded: they can't be
    // mentioned verbatim in prose).
    let mut known: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for hat in registry.all() {
        for topic in hat.subscriptions.iter().chain(hat.publishes.iter()) {
            if !topic.as_str().contains('*') {
                known.insert(topic.as_str());
            }
        }
    }
    // Global topics are fair game for any hat to mention.
    let global: std::collections::HashSet<&str> = config
        .event_loop
        .starting_event
        .as_deref()
        .into_iter()
        .chain(std::iter::once(
            config.event_loop.completion_promise.as_str(),
        ))
        .chain(std::iter::once("task.start"))
        .collect();

    for hat in registry.all() {
        // A script hat runs a command instead of a prompt: no prose to check.
        if registry
            .get_config(&hat.id)
            .is_some_and(HatConfig::is_script)
        {
            continue;
        }
        let mut text = hat.instructions.clone();
        let file = instructions_dir.join(format!("{}.md", hat.id));
        if let Ok(extra) = std::fs::read_to_string(&file) {
            text.push('\n');
            text.push_str(&extra);
        }

        if text.trim().is_empty() {
            print_check(
                writer,
                CheckResult::Warn,
                &format!("Hat '{}' has no instructions", hat.name),
                use_colors,
            )?;
            warnings += 1;
            continue;
        }

        let owns = |topic: &str| {
            hat.publishes
                .iter()
                .chain(hat.subscriptions.iter())
                .any(|t| t.matches_str(topic))
        };

        let (emits, mentions) = extract_instruction_topics(&text);

        for topic in &emits {
            if hat.publishes.iter().any(|t| t.matches_str(topic)) {
                continue;
            }
            print_check(
                writer,
                CheckResult::Warn,
                &format!(
                    "Hat '{}' instructions emit '{}' which is not in its publishes",
                    hat.name, topic
                ),
                use_colors,
            )?;
            warnings += 1;
        }

        for topic in &mentions {
            if emits.contains(topic) || global.contains(topic.as_str()) || owns(topic) {
                continue;
            }
            if !known.contains(topic.as_str()) {
                continue; // unknown token: not a topic, stay quiet
            }
            print_check(
                writer,
                CheckResult::Warn,
                &format!(
                    "Hat '{}' instructions reference '{}', which belongs to another hat",
                    hat.name, topic
                ),
                use_colors,
            )?;
            warnings += 1;
        }
    }

    if warnings == 0 {
        print_check(
            writer,
            CheckResult::Ok,
            "Instructions consistent with topology",
            use_colors,
        )?;
    }

    Ok(warnings)
}

/// Splits instruction text into (emitted topics, backticked topic mentions).
fn extract_instruction_topics(text: &str) -> (Vec<String>, Vec<String>) {
    let mut emits: Vec<String> = Vec::new();
    let mut mentions: Vec<String> = Vec::new();
    let mut after_emit = false;

    for raw in text.split_whitespace() {
        let token = clean_token(raw);
        if is_topic_like(token) {
            let bucket = if after_emit {
                &mut emits
            } else {
                &mut mentions
            };
            // Prose mentions need backticks; emit sites speak for themselves.
            if (after_emit || raw.contains('`')) && !bucket.iter().any(|t| t == token) {
                bucket.push(token.to_string());
            }
        }
        after_emit = token.eq_ignore_ascii_case("emit") || token.eq_ignore_ascii_case("emits");
    }

    (emits, mentions)
}

/// Strips markdown/punctuation wrapping from a whitespace-delimited token.
fn clean_token(raw: &str) -> &str {
    raw.trim_matches(|c: char| !(c.is_ascii_alphanumeric() || c == '*'))
}

/// True for `segment.segment[.segment...]` shaped tokens (event topic shape).
fn is_topic_like(token: &str) -> bool {
    token.split('.').count() >= 2
        && token.split('.').all(|seg| {
            !seg.is_empty()
                && seg.chars().all(|c| {
                    c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-' || c == '*'
                })
        })
}

enum CheckResult {
    Ok,
    Warn,
    Error,
}

fn print_check<W: Write>(
    writer: &mut W,
    result: CheckResult,
    msg: &str,
    use_colors: bool,
) -> Result<()> {
    let (label, color) = match result {
        CheckResult::Ok => ("ok", colors::GREEN),
        CheckResult::Warn => ("warn", colors::YELLOW),
        CheckResult::Error => ("err", colors::RED),
    };
    writeln!(writer, "  [{}] {msg}", Styled(use_colors, color, label))?;
    Ok(())
}

fn graph_hats<W: Write>(
    writer: &mut W,
    config: &RalphConfig,
    registry: &HatRegistry,
    format: GraphFormat,
    backend_override: Option<&str>,
) -> Result<()> {
    match format {
        GraphFormat::Mermaid => {
            writeln!(writer, "```mermaid")?;
            write!(writer, "{}", generate_mermaid_string(registry))?;
            writeln!(writer, "```")?;
        }
        GraphFormat::Compact => {
            write!(writer, "{}", generate_compact_graph(registry))?;
        }
        GraphFormat::Unicode => {
            write!(
                writer,
                "{}",
                generate_box_graph(
                    registry,
                    config.event_loop.starting_event.as_deref(),
                    BoxStyle::Unicode,
                )
            )?;
        }
        GraphFormat::Ascii => {
            write!(
                writer,
                "{}",
                generate_box_graph(
                    registry,
                    config.event_loop.starting_event.as_deref(),
                    BoxStyle::Ascii,
                )
            )?;
        }
        GraphFormat::Ai => {
            let rendered = render_hat_dag_via_ai(config, registry, backend_override)?;
            write!(writer, "{}", rendered)?;
        }
    }
    Ok(())
}

/// Render hat topology as ASCII DAG by calling an AI backend.
///
/// Shows the logical flow: task.start -> Ralph -> Hats
/// Uses the configured backend (or auto-detects) to generate the diagram.
fn render_hat_dag_via_ai(
    config: &RalphConfig,
    registry: &HatRegistry,
    backend_override: Option<&str>,
) -> Result<String> {
    if registry.is_empty() {
        return Ok("No hats configured.\n".to_string());
    }

    // Resolve backend: CLI flag > config > auto-detect
    let backend_name = resolve_backend(backend_override, config)?;

    // Build the prompt describing the graph
    let prompt = build_diagram_prompt(registry);

    // Create backend and generate diagram
    let backend = CliBackend::from_name(&backend_name)
        .map_err(|e| anyhow::anyhow!("Failed to create backend '{}': {}", backend_name, e))?;

    // Show spinner while generating
    let spinner = ProgressBar::new_spinner();
    spinner.set_style(
        ProgressStyle::default_spinner()
            .template("{spinner:.cyan} {msg}")
            .expect("valid template"),
    );
    spinner.set_message(format!("Generating diagram via {}...", backend_name));
    spinner.enable_steady_tick(Duration::from_millis(100));

    // Build command for non-interactive mode
    let (command, args, stdin_input, _temp_file) = backend.build_command(&prompt, false);

    // Spawn and capture output
    let mut child = Command::new(&command)
        .args(&args)
        .stdin(if stdin_input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("Failed to spawn backend command: {}", command))?;

    // Send stdin if needed
    if let Some(input) = stdin_input
        && let Some(mut stdin) = child.stdin.take()
    {
        use std::io::Write;
        stdin.write_all(input.as_bytes())?;
    }

    // Wait for completion
    let output = child
        .wait_with_output()
        .context("Failed to wait for backend")?;

    spinner.finish_and_clear();

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(anyhow::anyhow!(
            "Backend '{}' failed (exit code: {:?}):\n{}",
            backend_name,
            output.status.code(),
            stderr
        ));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    if stdout.trim().is_empty() {
        return Err(anyhow::anyhow!(
            "Backend '{}' returned empty output",
            backend_name
        ));
    }

    // Extract just the ASCII diagram from the response
    Ok(extract_diagram(&stdout))
}

/// Resolves which backend to use for diagram generation.
///
/// Precedence (highest to lowest):
/// 1. CLI flag (`--backend`)
/// 2. Config file (`cli.backend` in ralph.yml)
/// 3. Auto-detect (first available catalogued backend, in detection order —
///    see `ralph_core::backend::default_priority`)
fn resolve_backend(flag_override: Option<&str>, config: &RalphConfig) -> Result<String> {
    // 1. CLI flag takes precedence
    if let Some(backend) = flag_override {
        validate_backend_name(backend)?;
        return Ok(backend.to_string());
    }

    // 2. Check config (if not "auto")
    if config.cli.backend != "auto" {
        return Ok(config.cli.backend.clone());
    }

    // 3. Auto-detect
    detect_backend_default().map_err(|e| anyhow::anyhow!("{}", e))
}

/// Validates a backend name.
fn validate_backend_name(name: &str) -> Result<()> {
    if !backend_support::is_known_backend(name) {
        return Err(anyhow::anyhow!(
            "{}",
            backend_support::unknown_backend_message(name)
        ));
    }

    Ok(())
}

/// Builds the prompt for diagram generation.
fn build_diagram_prompt(registry: &HatRegistry) -> String {
    let mut prompt = String::from(
        "Generate an ASCII diagram showing this directed acyclic graph.\n\
         Use simple box-drawing characters that work in any terminal.\n\
         Show clear arrows between nodes.\n\n\
         Nodes and edges:\n",
    );

    prompt.push_str("- task.start → Ralph\n");

    // Collect all hats sorted for deterministic output
    let mut hats: Vec<_> = registry.all().collect();
    hats.sort_by(|a, b| a.name.cmp(&b.name));

    // Ralph -> Hats (based on subscriptions)
    for hat in &hats {
        for sub in &hat.subscriptions {
            prompt.push_str(&format!(
                "- Ralph → {} (triggers on: {})\n",
                hat.name,
                sub.as_str()
            ));
        }
    }

    // Hats -> Ralph (based on publishes)
    for hat in &hats {
        for pub_event in &hat.publishes {
            prompt.push_str(&format!(
                "- {} → Ralph (publishes: {})\n",
                hat.name,
                pub_event.as_str()
            ));
        }
    }

    // Hat -> Hat (direct flows)
    for source in &hats {
        for pub_event in &source.publishes {
            for target in &hats {
                if target.id == source.id {
                    continue;
                }
                if target
                    .subscriptions
                    .iter()
                    .any(|s| s.as_str() == pub_event.as_str())
                {
                    prompt.push_str(&format!(
                        "- {} → {} (via event: {})\n",
                        source.name,
                        target.name,
                        pub_event.as_str()
                    ));
                }
            }
        }
    }

    prompt.push_str("\nOutput ONLY the ASCII diagram, no explanation or markdown fences.");
    prompt
}

/// Extracts the ASCII diagram from the AI response.
/// Removes any markdown fences or explanatory text.
fn extract_diagram(response: &str) -> String {
    let mut lines: Vec<&str> = response.lines().collect();

    // Remove leading/trailing markdown fences
    if lines.first().is_some_and(|l| l.starts_with("```")) {
        lines.remove(0);
    }
    if lines.last().is_some_and(|l| l.starts_with("```")) {
        lines.pop();
    }

    // Remove any leading blank lines or "Here is" type intros
    while lines
        .first()
        .is_some_and(|l| l.trim().is_empty() || l.to_lowercase().starts_with("here"))
    {
        lines.remove(0);
    }

    let result = lines.join("\n");
    if result.ends_with('\n') {
        result
    } else {
        format!("{}\n", result)
    }
}

#[derive(Clone, Copy)]
enum BoxStyle {
    Unicode,
    Ascii,
}

impl BoxStyle {
    fn chars(self) -> BoxChars {
        match self {
            BoxStyle::Unicode => BoxChars {
                tl: '┌',
                tr: '┐',
                bl: '└',
                br: '┘',
                h: '─',
                v: '│',
                tee: '┬',
                down_arrow: '▼',
                arrow: "→",
                branch_mid: "├─",
                branch_end: "└─",
                pipe: "│ ",
                cycle_tag: "↺ cycle",
            },
            BoxStyle::Ascii => BoxChars {
                tl: '+',
                tr: '+',
                bl: '+',
                br: '+',
                h: '-',
                v: '|',
                tee: '+',
                down_arrow: 'v',
                arrow: "->",
                branch_mid: "+-",
                branch_end: "\\-",
                pipe: "| ",
                cycle_tag: "cycle",
            },
        }
    }
}

struct BoxChars {
    tl: char,
    tr: char,
    bl: char,
    br: char,
    h: char,
    v: char,
    tee: char,
    down_arrow: char,
    arrow: &'static str,
    branch_mid: &'static str,
    branch_end: &'static str,
    pipe: &'static str,
    cycle_tag: &'static str,
}

fn sorted_hats(registry: &HatRegistry) -> Vec<&ralph_proto::Hat> {
    let mut hats: Vec<_> = registry.all().collect();
    hats.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| a.id.as_str().cmp(b.id.as_str()))
    });
    hats
}

fn sorted_topics(topics: &[ralph_proto::Topic]) -> Vec<&str> {
    let mut list: Vec<&str> = topics.iter().map(|t| t.as_str()).collect();
    list.sort_unstable();
    list
}

fn format_box(lines: &[String], chars: &BoxChars) -> Vec<String> {
    let width = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0);
    let inner = width + 2;
    let mut out = Vec::with_capacity(lines.len() + 2);
    out.push(format!(
        "{}{}{}",
        chars.tl,
        std::iter::repeat_n(chars.h, inner).collect::<String>(),
        chars.tr
    ));
    for line in lines {
        let pad = width - line.chars().count();
        out.push(format!(
            "{} {}{} {}",
            chars.v,
            line,
            " ".repeat(pad),
            chars.v
        ));
    }
    out.push(format!(
        "{}{}{}",
        chars.bl,
        std::iter::repeat_n(chars.h, inner).collect::<String>(),
        chars.br
    ));
    out
}

/// Assign deterministic BFS layers to hats for DAG display, handling cycles
/// and disconnected/sub-hat components without recursing infinitely.
fn assign_hat_layers(hats: &[&ralph_proto::Hat], starting_event: &str) -> BTreeMap<usize, usize> {
    use std::collections::VecDeque;

    let mut adjacency: Vec<Vec<usize>> = vec![Vec::new(); hats.len()];
    for (src_idx, src) in hats.iter().enumerate() {
        for pub_event in sorted_topics(&src.publishes) {
            for (dst_idx, dst) in hats.iter().enumerate() {
                if dst_idx == src_idx {
                    continue;
                }
                if dst.subscriptions.iter().any(|s| s.as_str() == pub_event)
                    && !adjacency[src_idx].contains(&dst_idx)
                {
                    adjacency[src_idx].push(dst_idx);
                }
            }
        }
    }

    let mut has_incoming = vec![false; hats.len()];
    for targets in &adjacency {
        for &dst in targets {
            has_incoming[dst] = true;
        }
    }

    let mut layers: BTreeMap<usize, usize> = BTreeMap::new();
    let mut queue: VecDeque<usize> = VecDeque::new();

    // Seed from starting_event subscribers first, then roots with no incoming
    // hat-to-hat edges, falling back to index 0 when the entire graph is cyclic.
    for (idx, hat) in hats.iter().enumerate() {
        if hat
            .subscriptions
            .iter()
            .any(|s| s.as_str() == starting_event)
        {
            layers.insert(idx, 0);
            queue.push_back(idx);
        }
    }
    for (idx, &incoming) in has_incoming.iter().enumerate() {
        if !incoming && !layers.contains_key(&idx) {
            layers.insert(idx, 0);
            queue.push_back(idx);
        }
    }
    if queue.is_empty() && !hats.is_empty() {
        layers.insert(0, 0);
        queue.push_back(0);
    }

    loop {
        while let Some(src_idx) = queue.pop_front() {
            let next_layer = layers[&src_idx] + 1;
            for &dst_idx in &adjacency[src_idx] {
                if let std::collections::btree_map::Entry::Vacant(entry) = layers.entry(dst_idx) {
                    entry.insert(next_layer);
                    queue.push_back(dst_idx);
                }
            }
        }
        // Handle disconnected cyclic components deterministically.
        if let Some(unvisited) = (0..hats.len()).find(|i| !layers.contains_key(i)) {
            layers.insert(unvisited, 0);
            queue.push_back(unvisited);
        } else {
            break;
        }
    }

    layers
}

fn generate_box_graph(
    registry: &HatRegistry,
    starting_event: Option<&str>,
    style: BoxStyle,
) -> String {
    if registry.is_empty() {
        return "No hats configured.\n".to_string();
    }

    let start_label = starting_event
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("task.start");
    let chars = style.chars();
    let hats = sorted_hats(registry);
    let layers = assign_hat_layers(&hats, start_label);

    let mut out = String::new();
    for line in format_box(&[start_label.to_string()], &chars) {
        out.push_str(&line);
        out.push('\n');
    }
    out.push_str(&format!("     {}\n", chars.v));
    out.push_str(&format!("     {}\n", chars.down_arrow));
    for line in format_box(&["Ralph".to_string()], &chars) {
        out.push_str(&line);
        out.push('\n');
    }
    out.push_str(&format!("     {}\n", chars.tee));

    let mut by_layer: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (idx, &layer) in &layers {
        by_layer.entry(layer).or_default().push(*idx);
    }

    let total_layers = by_layer.len();
    for (pos, (layer_idx, indices)) in by_layer.iter().enumerate() {
        let is_last_layer = pos + 1 == total_layers;
        let label = format!("Layer {}", layer_idx + 1);
        let branch = if is_last_layer {
            chars.branch_end
        } else {
            chars.branch_mid
        };
        let cont = if is_last_layer { "  " } else { chars.pipe };
        out.push_str(&format!("     {branch} {label}\n"));
        for &idx in indices {
            let hat = hats[idx];
            let subs = sorted_topics(&hat.subscriptions);
            let pubs = sorted_topics(&hat.publishes);
            let mut box_lines = vec![hat.name.clone()];
            box_lines.push(format!(
                "in:  {}",
                if subs.is_empty() {
                    "(none)".to_string()
                } else {
                    subs.join(", ")
                }
            ));
            box_lines.push(format!(
                "out: {}",
                if pubs.is_empty() {
                    "(none)".to_string()
                } else {
                    pubs.join(", ")
                }
            ));
            for bline in format_box(&box_lines, &chars) {
                out.push_str(&format!("     {cont}  {bline}\n"));
            }
        }
    }

    // Collect deterministic hat-to-hat edges (marking cycle/back-edges).
    let mut edges: Vec<String> = Vec::new();
    for (src_idx, src) in hats.iter().enumerate() {
        let src_layer = layers[&src_idx];
        for pub_event in sorted_topics(&src.publishes) {
            for (dst_idx, dst) in hats.iter().enumerate() {
                if dst_idx == src_idx {
                    if dst.subscriptions.iter().any(|s| s.as_str() == pub_event) {
                        edges.push(format!(
                            "  {} {} {} [{}] ({})",
                            src.name, chars.arrow, dst.name, pub_event, chars.cycle_tag
                        ));
                    }
                    continue;
                }
                if dst.subscriptions.iter().any(|s| s.as_str() == pub_event) {
                    let dst_layer = layers[&dst_idx];
                    if dst_layer <= src_layer {
                        edges.push(format!(
                            "  {} {} {} [{}] ({})",
                            src.name, chars.arrow, dst.name, pub_event, chars.cycle_tag
                        ));
                    } else {
                        edges.push(format!(
                            "  {} {} {} [{}]",
                            src.name, chars.arrow, dst.name, pub_event
                        ));
                    }
                }
            }
        }
    }

    if !edges.is_empty() {
        out.push_str("\nFlows:\n");
        for edge in edges {
            out.push_str(&edge);
            out.push('\n');
        }
    }

    out
}

fn generate_compact_graph(registry: &HatRegistry) -> String {
    if registry.is_empty() {
        return "No hats configured.\n".to_string();
    }

    let mut output = String::new();
    output.push_str("Graph:\n");
    output.push_str("  task.start -> Ralph\n");

    // Sort hats and topics for deterministic output
    let hats = sorted_hats(registry);

    for hat in &hats {
        output.push_str(&format!("  Ralph -> {}\n", hat.name));

        for publish in sorted_topics(&hat.publishes) {
            output.push_str(&format!("    {} => {}\n", hat.name, publish));
        }

        for subscription in sorted_topics(&hat.subscriptions) {
            output.push_str(&format!("    {} <= {}\n", hat.name, subscription));
        }
    }

    if !output.ends_with('\n') {
        output.push('\n');
    }

    output
}

/// Generate Mermaid flowchart syntax for the hat topology.
fn generate_mermaid_string(registry: &HatRegistry) -> String {
    let mut output = String::new();
    output.push_str("flowchart LR\n");
    output.push_str("    Start[task.start] --> Ralph\n");

    let hats = sorted_hats(registry);

    // Ralph -> Hats
    for hat in &hats {
        let node_id = sanitize_id(&hat.name);
        for sub in sorted_topics(&hat.subscriptions) {
            output.push_str(&format!("    Ralph -->|{}| {}\n", sub, node_id));
        }
    }

    // Hats -> Ralph
    for hat in &hats {
        let node_id = sanitize_id(&hat.name);
        for pub_event in sorted_topics(&hat.publishes) {
            output.push_str(&format!("    {} -->|{}| Ralph\n", node_id, pub_event));
        }
    }

    // Hat -> Hat (direct flow visualization)
    // Even though everything goes through Ralph, it's useful to see A -> B
    for source in &hats {
        let source_id = sanitize_id(&source.name);
        for pub_event in sorted_topics(&source.publishes) {
            // Find hats that subscribe to this
            for target in &hats {
                if target.id == source.id {
                    continue;
                }
                if target.subscriptions.iter().any(|s| s.as_str() == pub_event) {
                    let target_id = sanitize_id(&target.name);
                    output.push_str(&format!(
                        "    {} -.->|{}| {}\n",
                        source_id, pub_event, target_id
                    ));
                }
            }
        }
    }

    output
}

fn sanitize_id(name: &str) -> String {
    name.chars().filter(|c| c.is_alphanumeric()).collect()
}

fn show_hat<W: Write>(
    writer: &mut W,
    registry: &HatRegistry,
    name: &str,
    use_colors: bool,
) -> Result<()> {
    // Try to find by ID first, then by display name
    let hat = registry
        .all()
        .find(|h| h.id.as_str() == name || h.name == name);

    let hat = hat.context(format!("Hat '{}' not found", name))?;

    writeln!(writer, "{}", Styled(use_colors, colors::BOLD, &hat.name))?;

    if !hat.description.is_empty() {
        writeln!(writer, "{}", hat.description)?;
    }
    writeln!(writer)?;

    writeln!(writer, "ID: {}", hat.id)?;

    writeln!(writer, "\nTriggers On:")?;
    if hat.subscriptions.is_empty() {
        writeln!(writer, "  (none)")?;
    } else {
        for trigger in &hat.subscriptions {
            writeln!(writer, "  - {}", trigger.as_str())?;
        }
    }

    writeln!(writer, "\nPublishes:")?;
    if hat.publishes.is_empty() {
        writeln!(writer, "  (none)")?;
    } else {
        for topic in &hat.publishes {
            writeln!(writer, "  - {}", topic.as_str())?;
        }
    }

    if !hat.instructions.is_empty() {
        writeln!(writer, "\nInstructions:")?;
        for line in hat.instructions.lines() {
            writeln!(writer, "  {}", line)?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ralph_proto::Hat;

    fn mock_hat(name: &str, subs: &[&str], pubs: &[&str]) -> Hat {
        let mut hat = Hat::new(sanitize_id(name), name);
        hat.description = format!("Description for {}", name);
        hat.subscriptions = subs.iter().map(|s| (*s).into()).collect();
        hat.publishes = pubs.iter().map(|s| (*s).into()).collect();
        hat
    }

    #[test]
    fn test_sanitize_id() {
        assert_eq!(sanitize_id("My Hat"), "MyHat");
        assert_eq!(sanitize_id("cool-hat"), "coolhat");
        assert_eq!(sanitize_id("Hat!@#"), "Hat");
        assert_eq!(sanitize_id("123"), "123");
    }

    #[test]
    fn test_list_hats_empty() {
        let registry = HatRegistry::new();
        let mut buf = Vec::new();
        list_hats(&mut buf, &registry, false).unwrap();
        let output = String::from_utf8(buf).unwrap();
        assert!(output.contains("No custom hats configured"));
    }

    #[test]
    fn test_list_hats_with_entries() {
        let mut registry = HatRegistry::new();
        registry.register(mock_hat("Builder", &["build.task"], &["build.done"]));
        registry.register(mock_hat("Planner", &["plan.start"], &["build.task"]));

        let mut buf = Vec::new();
        list_hats(&mut buf, &registry, false).unwrap();
        let output = String::from_utf8(buf).unwrap();

        assert!(output.contains("HAT                  DESCRIPTION"));
        assert!(output.contains("Builder"));
        assert!(output.contains("Planner"));
    }

    #[test]
    fn test_validate_hats_orphan() {
        let mut registry = HatRegistry::new();
        // Builder publishes build.done, but no one listens
        registry.register(mock_hat("Builder", &["build.task"], &["build.done"]));

        let config = RalphConfig::default();
        let mut buf = Vec::new();

        // Validation might exit process on error, so we test warning scenario
        validate_hats(&mut buf, &config, &registry, false, None).unwrap();
        let output = String::from_utf8(buf).unwrap();

        // Should warn about build.done having no subscribers
        assert!(
            output.contains("Event 'build.done' published by 'Builder' has no hat subscribers")
        );
        assert!(output.contains("Result: Valid (1 warnings)"));
    }

    #[test]
    fn test_validate_hats_ignores_cancellation_and_required_events() {
        let mut registry = HatRegistry::new();
        registry.register(mock_hat(
            "Builder",
            &["build.start"],
            &["review.passed", "loop.cancel", "LOOP_COMPLETE"],
        ));

        let mut config = RalphConfig::default();
        config.event_loop.starting_event = Some("build.start".to_string());
        config.event_loop.completion_promise = "LOOP_COMPLETE".to_string();
        config.event_loop.cancellation_promise = "loop.cancel".to_string();
        config.event_loop.required_events = vec!["review.passed".to_string()];

        let mut buf = Vec::new();
        validate_hats(&mut buf, &config, &registry, false, None).unwrap();
        let output = String::from_utf8(buf).unwrap();

        assert!(
            output.contains("Result: Valid (0 warnings)")
                || (output.contains("Result: Valid") && !output.contains("[warn]")),
            "expected 0 warnings for terminal/required events, got:\n{output}"
        );
    }

    #[test]
    fn test_graph_hats_compact() {
        let mut registry = HatRegistry::new();
        registry.register(mock_hat("Builder", &["build.task"], &["build.done"]));
        registry.register(mock_hat("Planner", &["planner.start"], &["planner.done"]));

        let config = RalphConfig::default();
        let mut buf = Vec::new();

        graph_hats(&mut buf, &config, &registry, GraphFormat::Compact, None).unwrap();
        let output = String::from_utf8(buf).unwrap();

        assert!(output.contains("Graph:"));
        assert!(output.contains("task.start -> Ralph"));
        assert!(output.contains("Ralph -> Builder"));
        assert!(
            output.contains("Builder => build.task") || output.contains("Builder <= build.task")
        );
    }

    #[test]
    fn test_graph_hats_ascii() {
        let mut registry = HatRegistry::new();
        registry.register(mock_hat("Builder", &["build.task"], &["build.done"]));

        let mut config = RalphConfig::default();
        config.cli.backend = "nonexistent-backend-must-not-spawn".to_string();
        let mut buf = Vec::new();

        graph_hats(&mut buf, &config, &registry, GraphFormat::Ascii, None).unwrap();
        let output = String::from_utf8(buf).unwrap();

        assert!(
            output.is_ascii(),
            "ascii format must emit pure ASCII: {output}"
        );
        assert!(output.contains("Ralph"));
        assert!(output.contains("Builder"));
        assert!(output.contains("build.task"));
        assert!(output.contains("build.done"));
        assert!(output.contains('+') && output.contains('|'));
    }

    #[test]
    fn test_graph_hats_unicode() {
        let mut registry = HatRegistry::new();
        registry.register(mock_hat("Coder", &["code.task"], &["code.done"]));

        let mut config = RalphConfig::default();
        config.cli.backend = "nonexistent-backend-must-not-spawn".to_string();
        let mut buf = Vec::new();

        graph_hats(&mut buf, &config, &registry, GraphFormat::Unicode, None).unwrap();
        let output = String::from_utf8(buf).unwrap();

        assert!(output.contains("Ralph"));
        assert!(output.contains("Coder"));
        assert!(output.contains("code.task"));
        assert!(output.contains("code.done"));
        assert!(output.contains('┌') && output.contains('│') && output.contains('└'));
    }

    #[test]
    fn test_graph_hats_builtin_formats_are_offline_and_deterministic() {
        let mut registry = HatRegistry::new();
        registry.register(mock_hat("Planner", &["task.start"], &["plan.ready"]));
        registry.register(mock_hat(
            "Builder",
            &["plan.ready", "review.changes"],
            &["build.done"],
        ));
        registry.register(mock_hat(
            "Reviewer",
            &["build.done"],
            &["review.changes", "review.approved"],
        ));
        registry.register(mock_hat("Auditor", &["audit.manual"], &["audit.done"]));

        let mut config = RalphConfig::default();
        config.cli.backend = "nonexistent-backend-must-not-spawn".to_string();

        for format in [
            GraphFormat::Unicode,
            GraphFormat::Ascii,
            GraphFormat::Compact,
            GraphFormat::Mermaid,
        ] {
            let mut first = Vec::new();
            let mut second = Vec::new();
            graph_hats(
                &mut first,
                &config,
                &registry,
                format.clone(),
                Some("nonexistent-backend-must-not-spawn"),
            )
            .unwrap();
            graph_hats(
                &mut second,
                &config,
                &registry,
                format.clone(),
                Some("nonexistent-backend-must-not-spawn"),
            )
            .unwrap();
            assert_eq!(
                first, second,
                "{format:?} must be byte-identical across runs"
            );
            let text = String::from_utf8(first).unwrap();
            for name in ["Ralph", "Planner", "Builder", "Reviewer", "Auditor"] {
                assert!(
                    text.contains(name),
                    "{format:?} missing node {name}:\n{text}"
                );
            }
        }
    }

    #[test]
    fn test_graph_hats_help_documents_local_vs_ai_formats() {
        use clap::CommandFactory;
        let mut cmd = crate::Cli::command();
        let hats_cmd = cmd.find_subcommand_mut("hats").unwrap();
        let graph_cmd = hats_cmd.find_subcommand_mut("graph").unwrap();
        let mut help_buf = Vec::new();
        graph_cmd.write_long_help(&mut help_buf).unwrap();
        let help = String::from_utf8(help_buf).unwrap();
        assert!(help.contains("unicode"));
        assert!(help.contains("ascii"));
        assert!(help.contains("compact"));
        assert!(help.contains("mermaid"));
        assert!(
            help.contains("local"),
            "help must indicate local rendering:\n{help}"
        );
        assert!(
            help.contains("ai") && help.to_lowercase().contains("model"),
            "help must indicate explicit ai format calls a model:\n{help}"
        );
    }

    #[test]
    fn test_graph_hats_handles_empty_and_cycles_and_back_edges() {
        let empty = HatRegistry::new();
        let mut config = RalphConfig::default();
        config.cli.backend = "nonexistent-backend-must-not-spawn".to_string();
        for format in [
            GraphFormat::Unicode,
            GraphFormat::Ascii,
            GraphFormat::Compact,
        ] {
            let mut buf = Vec::new();
            graph_hats(&mut buf, &config, &empty, format, None).unwrap();
            assert_eq!(String::from_utf8(buf).unwrap(), "No hats configured.\n");
        }

        let mut cyclic = HatRegistry::new();
        cyclic.register(mock_hat(
            "Builder",
            &["review.reject", "plan.ready"],
            &["build.done"],
        ));
        cyclic.register(mock_hat("Planner", &["build.start"], &["plan.ready"]));
        cyclic.register(mock_hat("Reviewer", &["build.done"], &["review.reject"]));
        config.event_loop.starting_event = Some("build.start".to_string());
        let mut buf = Vec::new();
        graph_hats(&mut buf, &config, &cyclic, GraphFormat::Ascii, None).unwrap();
        let ascii = String::from_utf8(buf).unwrap();
        assert!(ascii.is_ascii());
        assert!(ascii.contains("build.start"));
        assert!(ascii.contains("Builder"));
        assert!(ascii.contains("Planner"));
        assert!(ascii.contains("Reviewer"));
        assert!(ascii.contains("build.done"));
        assert!(ascii.contains("review.reject"));
        assert!(ascii.contains("->"));
        assert!(ascii.contains("(cycle)"));
        let layer1_pos = ascii.find("Layer 1").unwrap();
        let layer2_pos = ascii.find("Layer 2").unwrap();
        let planner_pos = ascii.find("| Planner").unwrap();
        assert!(
            planner_pos > layer1_pos && planner_pos < layer2_pos,
            "starting_event subscriber Planner must appear in Layer 1:\n{ascii}"
        );
    }

    #[test]
    fn test_generate_mermaid_string() {
        let mut registry = HatRegistry::new();
        registry.register(mock_hat("A", &["start"], &["mid"]));
        registry.register(mock_hat("B", &["mid"], &["end"]));

        let output = generate_mermaid_string(&registry);

        assert!(output.contains("flowchart LR"));
        assert!(output.contains("Ralph -->|start| A"));
        assert!(output.contains("A -->|mid| Ralph"));
        assert!(output.contains("Ralph -->|mid| B"));
        // Hat-to-hat connection (A publishes mid, B subscribes to mid)
        assert!(output.contains("A -.->|mid| B"));
    }

    #[test]
    fn test_show_hat_found() {
        let mut registry = HatRegistry::new();
        registry.register(mock_hat("Builder", &["build.task"], &["build.done"]));

        let mut buf = Vec::new();
        show_hat(&mut buf, &registry, "Builder", false).unwrap();
        let output = String::from_utf8(buf).unwrap();

        assert!(output.contains("Builder"));
        assert!(output.contains("Triggers On:"));
        assert!(output.contains("build.task"));
        assert!(output.contains("Publishes:"));
        assert!(output.contains("build.done"));
    }

    #[test]
    fn test_show_hat_not_found() {
        let registry = HatRegistry::new();
        let mut buf = Vec::new();
        let result = show_hat(&mut buf, &registry, "Nonexistent", false);

        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("not found"));
    }

    #[test]
    fn test_validate_hats_empty_registry() {
        let registry = HatRegistry::new();
        let config = RalphConfig::default();
        let mut buf = Vec::new();

        validate_hats(&mut buf, &config, &registry, false, None).unwrap();
        let output = String::from_utf8(buf).unwrap();

        assert!(output.contains("No hats configured"));
    }

    #[test]
    fn test_validate_hats_valid_topology() {
        let mut registry = HatRegistry::new();
        // Create a closed loop: A subscribes to start, publishes mid; B subscribes to mid
        registry.register(mock_hat("A", &["start"], &["mid"]));
        registry.register(mock_hat("B", &["mid"], &[]));

        let config = RalphConfig::default();
        let mut buf = Vec::new();

        validate_hats(&mut buf, &config, &registry, false, None).unwrap();
        let output = String::from_utf8(buf).unwrap();

        assert!(output.contains("No dead-end hats") || output.contains("Result: Valid"));
    }

    fn hat_with_instructions(name: &str, subs: &[&str], pubs: &[&str], instructions: &str) -> Hat {
        let mut hat = mock_hat(name, subs, pubs);
        hat.instructions = instructions.to_string();
        hat
    }

    /// Runs instruction checks against a directory that has no files in it, so
    /// only inline instructions are scanned.
    fn validate_with_instructions(registry: &HatRegistry) -> String {
        let config = RalphConfig::default();
        let mut buf = Vec::new();
        let dir = tempfile::tempdir().unwrap();
        let _ = validate_hats(&mut buf, &config, registry, false, Some(dir.path()));
        String::from_utf8(buf).unwrap()
    }

    #[test]
    fn test_is_topic_like() {
        assert!(is_topic_like("plan.done"));
        assert!(is_topic_like("wave.review.file"));
        assert!(is_topic_like("build.*"));
        assert!(!is_topic_like("plan"));
        assert!(!is_topic_like("Cargo.toml")); // uppercase: not a topic
        assert!(!is_topic_like("plan..done"));
    }

    #[test]
    fn test_extract_instruction_topics() {
        let text = "Run `ralph tools emit plan.done` when finished.\n\
                    Do not touch `review.done`; it is owned by the reviewer.\n\
                    Memories live in .ralph/agent/memories.md and plan.other in prose.";
        let (emits, mentions) = extract_instruction_topics(text);
        assert_eq!(emits, vec!["plan.done"]);
        assert_eq!(mentions, vec!["review.done"]);
    }

    #[test]
    fn test_validate_instructions_consistent() {
        let mut registry = HatRegistry::new();
        registry.register(hat_with_instructions(
            "Planner",
            &["plan.start"],
            &["plan.done"],
            "Plan the work, then run `ralph tools emit plan.done`.",
        ));
        registry.register(hat_with_instructions(
            "Builder",
            &["plan.done"],
            &[],
            "Build what `plan.done` describes.",
        ));

        let output = validate_with_instructions(&registry);
        assert!(
            output.contains("Instructions consistent with topology"),
            "{output}"
        );
    }

    #[test]
    fn test_validate_instructions_emit_not_in_publishes() {
        let mut registry = HatRegistry::new();
        registry.register(hat_with_instructions(
            "Planner",
            &["plan.start"],
            &["plan.done"],
            "When done: `ralph tools emit plan.complete`",
        ));

        let output = validate_with_instructions(&registry);
        assert!(
            output.contains("instructions emit 'plan.complete' which is not in its publishes"),
            "{output}"
        );
    }

    #[test]
    fn test_validate_instructions_foreign_topic_mention() {
        let mut registry = HatRegistry::new();
        registry.register(hat_with_instructions(
            "Planner",
            &["plan.start"],
            &["plan.done"],
            "Emit `plan.done`. Also mentions `review.done` by mistake.",
        ));
        registry.register(hat_with_instructions(
            "Reviewer",
            &["plan.done"],
            &["review.done"],
            "Review, then `ralph tools emit review.done`.",
        ));

        let output = validate_with_instructions(&registry);
        assert!(
            output.contains("Planner' instructions reference 'review.done'"),
            "{output}"
        );
        assert!(!output.contains("Reviewer' instructions"), "{output}");
    }

    #[test]
    fn test_validate_instructions_missing_instructions() {
        let mut registry = HatRegistry::new();
        registry.register(mock_hat("Planner", &["plan.start"], &["plan.done"]));

        let output = validate_with_instructions(&registry);
        assert!(
            output.contains("Hat 'Planner' has no instructions"),
            "{output}"
        );
    }

    #[test]
    fn test_validate_instructions_skips_script_hats() {
        let config: RalphConfig = serde_yaml::from_str(
            r#"
hats:
  advance:
    name: "Queue keeper"
    description: "Script step"
    triggers: ["queue.start"]
    publishes: ["queue.advance"]
    run: "sh scripts/advance.sh"
  worker:
    name: "Worker"
    description: "Model step"
    triggers: ["queue.advance"]
    publishes: ["queue.done"]
"#,
        )
        .unwrap();
        let registry = HatRegistry::from_config(&config);
        let mut buf = Vec::new();
        let dir = tempfile::tempdir().unwrap();
        let _ = validate_hats(&mut buf, &config, &registry, false, Some(dir.path()));
        let output = String::from_utf8(buf).unwrap();

        assert!(
            !output.contains("Queue keeper' has no instructions"),
            "{output}"
        );
        assert!(
            output.contains("Hat 'Worker' has no instructions"),
            "{output}"
        );
    }

    #[test]
    fn test_validate_instructions_reads_agent_markdown_file() {
        let mut registry = HatRegistry::new();
        registry.register(hat_with_instructions(
            "Planner",
            &["plan.start"],
            &["plan.done"],
            "See the agent doc.",
        ));

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("Planner.md"),
            "Finish with `ralph tools emit plan.finished`.",
        )
        .unwrap();

        let config = RalphConfig::default();
        let mut buf = Vec::new();
        validate_hats(&mut buf, &config, &registry, false, Some(dir.path())).unwrap();
        let output = String::from_utf8(buf).unwrap();

        assert!(
            output.contains("instructions emit 'plan.finished' which is not in its publishes"),
            "{output}"
        );
    }

    #[test]
    fn test_validate_instructions_off_by_default() {
        let mut registry = HatRegistry::new();
        registry.register(mock_hat("Planner", &["plan.start"], &["plan.done"]));

        let config = RalphConfig::default();
        let mut buf = Vec::new();
        validate_hats(&mut buf, &config, &registry, false, None).unwrap();
        let output = String::from_utf8(buf).unwrap();

        assert!(!output.contains("no instructions"), "{output}");
    }

    #[test]
    fn test_list_hats_json() {
        let mut registry = HatRegistry::new();
        registry.register(mock_hat("Builder", &["build.task"], &["build.done"]));

        let mut buf = Vec::new();
        list_hats_json(&mut buf, &registry).unwrap();
        let output = String::from_utf8(buf).unwrap();

        // Should be valid JSON
        let parsed: serde_json::Value = serde_json::from_str(&output).unwrap();
        assert!(parsed.is_array());
        assert_eq!(parsed.as_array().unwrap().len(), 1);
    }

    #[test]
    fn test_print_check_ok() {
        let mut buf = Vec::new();
        print_check(&mut buf, CheckResult::Ok, "Test passed", false).unwrap();
        let output = String::from_utf8(buf).unwrap();
        assert!(output.contains("[ok]"));
        assert!(output.contains("Test passed"));
    }

    #[test]
    fn test_print_check_warn() {
        let mut buf = Vec::new();
        print_check(&mut buf, CheckResult::Warn, "Warning message", false).unwrap();
        let output = String::from_utf8(buf).unwrap();
        assert!(output.contains("[warn]"));
        assert!(output.contains("Warning message"));
    }

    #[test]
    fn test_print_check_error() {
        let mut buf = Vec::new();
        print_check(&mut buf, CheckResult::Error, "Error message", false).unwrap();
        let output = String::from_utf8(buf).unwrap();
        assert!(output.contains("[err]"));
        assert!(output.contains("Error message"));
    }

    #[test]
    fn test_print_check_colored() {
        let mut buf = Vec::new();
        print_check(&mut buf, CheckResult::Ok, "Color test", true).unwrap();
        let output = String::from_utf8(buf).unwrap();
        // Should contain ANSI color codes
        assert!(output.contains("\x1b["));
    }

    #[test]
    fn test_list_hats_truncates_long_description() {
        let mut registry = HatRegistry::new();
        let mut hat = mock_hat("LongDesc", &["start"], &["end"]);
        hat.description = "A".repeat(100); // Very long description
        registry.register(hat);

        let mut buf = Vec::new();
        list_hats(&mut buf, &registry, false).unwrap();
        let output = String::from_utf8(buf).unwrap();

        // Description should be truncated with "..."
        assert!(output.contains("..."));
    }

    #[test]
    fn test_build_diagram_prompt() {
        let mut registry = HatRegistry::new();
        registry.register(mock_hat("Builder", &["build.task"], &["build.done"]));
        registry.register(mock_hat("Tester", &["test.task"], &["test.done"]));

        let prompt = build_diagram_prompt(&registry);

        // Should contain the key elements
        assert!(prompt.contains("task.start → Ralph"));
        assert!(prompt.contains("Ralph → Builder"));
        assert!(prompt.contains("build.task"));
        assert!(prompt.contains("build.done"));
        assert!(prompt.contains("Ralph → Tester"));
        assert!(prompt.contains("Output ONLY the ASCII diagram"));
    }

    #[test]
    fn test_extract_diagram_plain() {
        let response = "┌─────┐\n│Ralph│\n└─────┘";
        let diagram = extract_diagram(response);
        assert!(diagram.contains("Ralph"));
        assert!(diagram.ends_with('\n'));
    }

    #[test]
    fn test_extract_diagram_with_markdown_fences() {
        let response = "```\n┌─────┐\n│Ralph│\n└─────┘\n```";
        let diagram = extract_diagram(response);
        assert!(diagram.contains("Ralph"));
        assert!(!diagram.contains("```"));
    }

    #[test]
    fn test_extract_diagram_with_intro() {
        let response = "Here is the diagram:\n\n┌─────┐\n│Ralph│\n└─────┘";
        let diagram = extract_diagram(response);
        assert!(diagram.contains("Ralph"));
        assert!(!diagram.to_lowercase().contains("here"));
    }

    #[test]
    fn test_validate_backend_name_valid() {
        assert!(validate_backend_name("claude").is_ok());
        assert!(validate_backend_name("kiro").is_ok());
        assert!(validate_backend_name("gemini").is_ok());
        assert!(validate_backend_name("codex").is_ok());
        assert!(validate_backend_name("amp").is_ok());
        assert!(validate_backend_name("custom").is_ok());
    }

    #[test]
    fn test_validate_backend_name_invalid() {
        let result = validate_backend_name("unknown-backend");
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("Unknown backend"));
        assert!(err.contains("Valid backends"));
    }

    #[test]
    fn test_resolve_backend_flag_override() {
        let config = RalphConfig::default();
        let result = resolve_backend(Some("kiro"), &config);
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), "kiro");
    }

    #[test]
    fn test_resolve_backend_from_config() {
        let mut config = RalphConfig::default();
        config.cli.backend = "gemini".to_string();

        let result = resolve_backend(None, &config);
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), "gemini");
    }

    /// Write a minimal autoloop preset skeleton under `parent/<name>/`.
    fn write_preset_skeleton(parent: &std::path::Path, name: &str, readme: Option<&str>) {
        let dir = parent.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("autoloops.toml"), "# test preset\n").unwrap();
        std::fs::write(dir.join("topology.toml"), "name = \"test\"\n").unwrap();
        if let Some(body) = readme {
            std::fs::write(dir.join("README.md"), body).unwrap();
        }
    }

    #[test]
    fn test_discover_in_roots_finds_presets_and_skips_nonpresets() {
        let tmp = tempfile::tempdir().unwrap();
        write_preset_skeleton(
            tmp.path(),
            "autotest-fixture",
            Some("Fixture preset for tests.\n"),
        );
        write_preset_skeleton(tmp.path(), "another-fixture", None);
        // Non-preset dir should be skipped.
        std::fs::create_dir_all(tmp.path().join("not-a-preset")).unwrap();

        let roots: Vec<(&'static str, PathBuf)> = vec![("env", tmp.path().to_path_buf())];
        let presets = discover_in_roots(&roots);
        let names: Vec<_> = presets.iter().map(|p| p.name.as_str()).collect();
        assert!(names.contains(&"autotest-fixture"), "got {:?}", names);
        assert!(names.contains(&"another-fixture"), "got {:?}", names);
        assert!(!names.contains(&"not-a-preset"), "got {:?}", names);

        let with_readme = presets
            .iter()
            .find(|p| p.name == "autotest-fixture")
            .unwrap();
        assert_eq!(with_readme.source, "env");
        assert_eq!(
            with_readme.description.as_deref(),
            Some("Fixture preset for tests.")
        );

        let without_readme = presets
            .iter()
            .find(|p| p.name == "another-fixture")
            .unwrap();
        // Fixture's autoloops.toml starts with `# test preset` — description should
        // fall back to that when there's no README.md.
        assert_eq!(without_readme.description.as_deref(), Some("test preset"));
    }

    #[test]
    fn test_discover_in_roots_respects_first_wins_across_roots() {
        let root_a = tempfile::tempdir().unwrap();
        let root_b = tempfile::tempdir().unwrap();
        write_preset_skeleton(root_a.path(), "shared", Some("From root A.\n"));
        write_preset_skeleton(root_b.path(), "shared", Some("From root B.\n"));
        write_preset_skeleton(root_b.path(), "b-only", None);

        let roots: Vec<(&'static str, PathBuf)> = vec![
            ("project", root_a.path().to_path_buf()),
            ("env", root_b.path().to_path_buf()),
        ];
        let presets = discover_in_roots(&roots);
        let shared = presets.iter().find(|p| p.name == "shared").unwrap();
        assert_eq!(shared.source, "project", "first-wins should pick root A");
        assert_eq!(shared.description.as_deref(), Some("From root A."));
        assert!(presets.iter().any(|p| p.name == "b-only"));
    }

    #[test]
    fn test_discover_in_roots_missing_roots_are_ignored() {
        let roots: Vec<(&'static str, PathBuf)> = vec![
            ("project", PathBuf::from("/nonexistent/ralph/presets-a")),
            ("env", PathBuf::from("/nonexistent/ralph/presets-b")),
        ];
        let presets = discover_in_roots(&roots);
        assert!(presets.is_empty());
    }

    #[test]
    fn test_list_presets_table_empty_prints_search_paths() {
        let mut buf = Vec::new();
        list_presets_table(&mut buf, &[], false).unwrap();
        let output = String::from_utf8(buf).unwrap();
        assert!(output.contains("No presets found"));
        assert!(output.contains("./presets/"));
        assert!(output.contains("XDG_CONFIG_HOME"));
        assert!(output.contains("RALPH_PRESETS_DIR"));
        assert!(output.contains("AUTOLOOP_PRESETS_DIR"));
    }

    #[test]
    fn test_list_presets_json_is_valid_array() {
        let sample = vec![DiscoveredPreset {
            name: "demo".into(),
            path: PathBuf::from("/tmp/demo"),
            source: "env",
            format: PresetFormat::Toml,
            description: Some("demo preset".into()),
        }];
        let mut buf = Vec::new();
        list_presets_json(&mut buf, &sample).unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&buf).unwrap();
        assert!(parsed.is_array());
        let arr = parsed.as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["name"], "demo");
        assert_eq!(arr[0]["source"], "env");
        assert_eq!(arr[0]["format"], "toml");
    }

    #[test]
    fn test_read_toml_preset_description_falls_back_to_toml_comment() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("p");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("autoloops.toml"),
            "# This preset does a thing.\nevent_loop.max_iterations = 10\n",
        )
        .unwrap();
        std::fs::write(dir.join("topology.toml"), "name = \"p\"\n").unwrap();
        let desc = read_toml_preset_description(&dir);
        assert_eq!(desc.as_deref(), Some("This preset does a thing."));
    }

    #[test]
    fn test_discover_in_roots_finds_yaml_presets_alongside_toml() {
        let tmp = tempfile::tempdir().unwrap();
        // TOML preset dir
        write_preset_skeleton(tmp.path(), "toml-preset", Some("A TOML preset.\n"));
        // YAML file preset
        std::fs::write(
            tmp.path().join("yaml-preset.yml"),
            "# A YAML preset for tests.\nhats: {}\n",
        )
        .unwrap();
        // Random file that isn't a preset
        std::fs::write(tmp.path().join("random.txt"), "ignore me").unwrap();

        let roots: Vec<(&'static str, PathBuf)> = vec![("env", tmp.path().to_path_buf())];
        let presets = discover_in_roots(&roots);

        let toml_p = presets.iter().find(|p| p.name == "toml-preset").unwrap();
        assert_eq!(toml_p.format, PresetFormat::Toml);
        assert_eq!(toml_p.description.as_deref(), Some("A TOML preset."));

        let yaml_p = presets.iter().find(|p| p.name == "yaml-preset").unwrap();
        assert_eq!(yaml_p.format, PresetFormat::Yaml);
        assert_eq!(
            yaml_p.description.as_deref(),
            Some("A YAML preset for tests.")
        );

        assert!(!presets.iter().any(|p| p.name == "random"));
    }
}

#[cfg(test)]
mod fragment_report_tests {
    use super::*;

    /// Loads YAML the way `ralph hats validate` does (parse, normalize,
    /// validate) and returns the captured validate output.
    fn validate_yaml(yaml: &str) -> String {
        let mut config = RalphConfig::parse_yaml(yaml).expect("parse");
        config.normalize();
        config.validate().expect("valid config");
        let registry = HatRegistry::from_config(&config);
        let mut buf = Vec::new();
        validate_hats(&mut buf, &config, &registry, false, None).expect("validate");
        String::from_utf8(buf).unwrap()
    }

    /// The fragment report line for one target (`planner`, `ralph`, ...).
    fn report_line<'a>(output: &'a str, target: &str) -> &'a str {
        let section = output
            .split_once("Fragments:\n")
            .unwrap_or_else(|| panic!("no Fragments section:\n{output}"))
            .1;
        section
            .lines()
            .take_while(|l| !l.trim().is_empty())
            .find(|l| l.split_whitespace().next() == Some(target))
            .unwrap_or_else(|| panic!("no report line for {target}:\n{output}"))
    }

    const YAML: &str = r#"
cli:
  backend: claude
hats:
  planner:
    name: Planner
    description: Plans
    triggers: ["plan.start"]
    publishes: ["plan.ready"]
    model: claude-fable-5-2
  builder:
    name: Builder
    description: Builds
    triggers: ["plan.ready"]
    publishes: ["build.done"]
    model: claude-opus-5-5
  critic:
    name: Critic
    description: Reviews
    triggers: ["build.done"]
fragments:
  - models: ["claude-fable-*"]
    text: "FABLE"
  - models: ["claude-opus-*"]
    hats: [builder, ralph]
    text: "OPUS"
  - models: ["claude-fabel-*", "gpt-?"]
    hats: [planner]
    text: "TYPO"
"#;

    #[test]
    fn matching_fragments_are_reported_against_the_right_hat() {
        let output = validate_yaml(YAML);
        let planner = report_line(&output, "planner");
        assert!(planner.contains("claude-fable-5-2"), "{planner}");
        assert!(planner.contains("fragments[0]"), "{planner}");
        assert!(!planner.contains("fragments[1]") && !planner.contains("fragments[2]"));

        let builder = report_line(&output, "builder");
        assert!(builder.contains("claude-opus-5-5"), "{builder}");
        assert!(builder.contains("fragments[1]"), "{builder}");
        assert!(!builder.contains("fragments[0]"), "{builder}");

        // No cli.model, so the coordinator (targeted by fragments[1]) has
        // no model and matches nothing.
        let coordinator = report_line(&output, "ralph");
        assert!(coordinator.contains("(no model)"), "{coordinator}");
        assert!(!coordinator.contains("fragments["), "{coordinator}");
    }

    #[test]
    fn hat_with_no_model_has_nothing_reported_as_matched() {
        // AC6: neither the critic nor `cli` sets a model.
        let output = validate_yaml(YAML);
        let critic = report_line(&output, "critic");
        assert!(critic.contains("no model"), "{critic}");
        assert!(!critic.contains("fragments["), "{critic}");
    }

    #[test]
    fn unmatched_fragment_warns_with_its_index_and_patterns() {
        // AC9
        let output = validate_yaml(YAML);
        let warning = output
            .lines()
            .find(|l| l.contains("[warn]") && l.contains("fragments[2]"))
            .unwrap_or_else(|| panic!("no warning for fragments[2]:\n{output}"));
        assert!(warning.contains("claude-fabel-*"), "{warning}");
        assert!(warning.contains("gpt-?"), "{warning}");
        assert!(
            !output
                .lines()
                .any(|l| l.contains("[warn]") && l.contains("fragments[0]")),
            "{output}"
        );
        assert!(output.contains("Result: Valid (1 warnings)"), "{output}");
    }

    #[test]
    fn fragment_naming_an_unknown_hat_warns() {
        let yaml = YAML
            .replace("hats: [planner]", "hats: [plannr]")
            .replace(r#"["claude-fabel-*", "gpt-?"]"#, r#"["claude-fable-*"]"#);
        let output = validate_yaml(&yaml);
        let warning = output
            .lines()
            .find(|l| l.contains("[warn]") && l.contains("fragments[2]"))
            .unwrap_or_else(|| panic!("no warning for fragments[2]:\n{output}"));
        assert!(warning.contains("plannr"), "{warning}");
    }

    #[test]
    fn config_without_fragments_prints_no_fragment_report() {
        let yaml = YAML.split("fragments:").next().unwrap();
        let output = validate_yaml(yaml);
        assert!(!output.contains("Fragments:"), "{output}");
        assert!(output.contains("Result: Valid\n"), "{output}");
    }

    #[test]
    fn config_that_run_rejects_fails_validate() {
        // A fragment naming a script hat fails `ralph run` at load (AC8);
        // validate must not call that config valid.
        let advance = "  advance:\n    name: Advance\n    description: Script\n    triggers: [\"x\"]\n    run: \"true\"\nfragments:\n";
        let yaml = YAML
            .replacen("fragments:\n", advance, 1)
            .replace("hats: [builder, ralph]", "hats: [advance]");
        let mut config = RalphConfig::parse_yaml(&yaml).expect("parse");
        config.normalize();
        assert!(config.validate().is_err(), "fixture must be invalid");
        let registry = HatRegistry::from_config(&config);
        let mut buf = Vec::new();
        let result = validate_hats(&mut buf, &config, &registry, false, None);
        let output = String::from_utf8(buf).unwrap();
        assert!(result.is_err(), "{output}");
        let error = output
            .lines()
            .find(|l| l.contains("[err]"))
            .unwrap_or_else(|| panic!("no [err] line:\n{output}"));
        assert!(
            error.contains("advance") && error.contains("fragments"),
            "{error}"
        );
        assert!(output.contains("Result: Invalid (1 errors"), "{output}");
    }

    #[test]
    fn solo_mode_still_reports_coordinator_fragments() {
        let yaml = r#"
cli:
  backend: claude
  model: claude-fable-5-2
fragments:
  - models: ["claude-fable-*"]
    hats: [ralph]
    text: "COORD"
  - models: ["claude-opus-*"]
    text: "NEVER"
"#;
        let output = validate_yaml(yaml);
        assert!(output.contains("No hats configured"), "{output}");
        assert!(
            report_line(&output, "ralph").contains("fragments[0]"),
            "{output}"
        );
        assert!(
            output
                .lines()
                .any(|l| l.contains("[warn]") && l.contains("fragments[1]")),
            "{output}"
        );
    }
}
