//! Embedded presets for ralph init command.
//!
//! This module embeds all preset YAML files at compile time, making the
//! binary self-contained. Users can initialize projects with presets
//! without needing access to the source repository.
//!
//! Canonical presets live in the shared `presets/` directory at the repo root.
//! The sync script (`scripts/sync-embedded-files.sh`) mirrors them into
//! `crates/ralph-cli/presets/` for `include_str!` to work with crates.io publishing.

/// An embedded preset with its name, description, and full content.
#[derive(Debug, Clone)]
pub struct EmbeddedPreset {
    /// The preset name (e.g., "feature")
    pub name: &'static str,
    /// Short description extracted from the preset's header comment
    pub description: &'static str,
    /// Full YAML content of the preset
    pub content: &'static str,
    /// Whether this preset should be shown in normal user-facing listings.
    pub public: bool,
}

/// All embedded presets, compiled into the binary.
const PRESETS: &[EmbeddedPreset] = &[
    EmbeddedPreset {
        name: "autoresearch",
        description: "Autonomous experiment loop: try ideas, measure, keep what works, discard what doesn't",
        content: include_str!("../presets/autoresearch.yml"),
        public: true,
    },
    EmbeddedPreset {
        name: "code-assist",
        description: "Lean two-hat implementation workflow with independent read-only review",
        content: include_str!("../presets/code-assist.yml"),
        public: true,
    },
    EmbeddedPreset {
        name: "code-assist-astra",
        description: "Astra High builds and Neon High signs off, with Astra Medium finalization for full reviews",
        content: include_str!("../presets/code-assist-astra.yml"),
        public: true,
    },
    EmbeddedPreset {
        name: "code-assist-multimodel",
        description: "code-assist with per-role models: Fable 5.2 plans, Opus 5.5 builds, reviews, and gates",
        content: include_str!("../presets/code-assist-multimodel.yml"),
        public: true,
    },
    EmbeddedPreset {
        name: "debug",
        description: "Bug investigation, root-cause analysis, and adversarial fix verification",
        content: include_str!("../presets/debug.yml"),
        public: true,
    },
    EmbeddedPreset {
        name: "hatless-baseline",
        description: "Baseline hatless mode for comparison",
        content: include_str!("../presets/hatless-baseline.yml"),
        public: false,
    },
    EmbeddedPreset {
        name: "merge-loop",
        description: "Merges completed parallel loop from worktree back to main branch",
        content: include_str!("../presets/merge-loop.yml"),
        public: false,
    },
    EmbeddedPreset {
        name: "pdd-to-code-assist",
        description: "Advanced end-to-end idea-to-code workflow; powerful, slower, and best treated as a fun example",
        content: include_str!("../presets/pdd-to-code-assist.yml"),
        public: true,
    },
    EmbeddedPreset {
        name: "research",
        description: "Read-only codebase and architecture exploration with evidence-first synthesis",
        content: include_str!("../presets/research.yml"),
        public: true,
    },
    EmbeddedPreset {
        name: "review",
        description: "Adversarial code review without making modifications",
        content: include_str!("../presets/review.yml"),
        public: true,
    },
    EmbeddedPreset {
        name: "software-factory",
        description: "Two-phase empirical factory v2.4 (Fences + optional COMPASS.md): probe and upgrade baseline hygiene/security/tests, plan, build, and verify",
        content: include_str!("../presets/software-factory.yml"),
        public: true,
    },
    EmbeddedPreset {
        name: "software-factory-invariants",
        description: "Risk-tiered software factory v2.4-invariants: adds pre-build black-box invariant verifiers, 1-shot dispute gate, and safe lock promotion",
        content: include_str!("../presets/software-factory-invariants.yml"),
        public: true,
    },
];

/// Returns all embedded presets.
pub fn list_presets() -> Vec<&'static EmbeddedPreset> {
    PRESETS.iter().filter(|preset| preset.public).collect()
}

/// Looks up a preset by name.
///
/// Returns `None` if the preset doesn't exist.
pub fn get_preset(name: &str) -> Option<&'static EmbeddedPreset> {
    PRESETS.iter().find(|p| p.name == name)
}

/// Returns a formatted list of preset names for error messages.
pub fn preset_names() -> Vec<&'static str> {
    PRESETS
        .iter()
        .filter(|preset| preset.public)
        .map(|preset| preset.name)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ralph_core::RalphConfig;

    fn assert_public_preset_has_completion_path(preset: &EmbeddedPreset) {
        let config =
            RalphConfig::parse_yaml(preset.content).expect("embedded preset YAML should parse");
        let promise = config.event_loop.completion_promise.trim();
        assert!(
            !promise.is_empty(),
            "Preset '{}' must define a non-empty completion promise",
            preset.name
        );

        let has_completion_path = config.hats.values().any(|hat| {
            hat.publishes.iter().any(|topic| topic == promise)
                || hat.default_publishes.as_deref() == Some(promise)
        });

        assert!(
            has_completion_path,
            "Preset '{}' must expose its completion promise '{}' via publishes/default_publishes",
            preset.name, promise
        );
    }

    fn assert_public_preset_has_required_events(preset: &EmbeddedPreset) {
        let config =
            RalphConfig::parse_yaml(preset.content).expect("embedded preset YAML should parse");
        assert!(
            !config.event_loop.required_events.is_empty(),
            "Preset '{}' should define required_events to block premature completion",
            preset.name
        );
    }

    #[test]
    fn test_list_presets_returns_all() {
        let presets = list_presets();
        assert_eq!(presets.len(), 10, "Expected 10 public presets");
    }

    #[test]
    fn test_get_preset_by_name() {
        let preset = get_preset("code-assist");
        assert!(preset.is_some(), "code-assist preset should exist");
        let preset = preset.unwrap();
        assert_eq!(preset.name, "code-assist");
        assert_ne!(preset.description, "");
        assert_ne!(preset.content, "");
    }

    #[test]
    fn test_merge_loop_preset_is_embedded() {
        let preset = get_preset("merge-loop").expect("merge-loop preset should exist");
        assert_eq!(
            preset.description,
            "Merges completed parallel loop from worktree back to main branch"
        );
        // Verify key merge-related content
        assert!(preset.content.contains("RALPH_MERGE_LOOP_ID"));
        assert!(preset.content.contains("merge.start"));
        assert!(preset.content.contains("MERGE_COMPLETE"));
        assert!(preset.content.contains("conflict.detected"));
        assert!(preset.content.contains("conflict.resolved"));
        assert!(preset.content.contains("git merge"));
        assert!(preset.content.contains("git worktree remove"));
    }

    #[test]
    fn test_get_preset_invalid_name() {
        let preset = get_preset("nonexistent-preset");
        assert!(preset.is_none(), "Nonexistent preset should return None");
    }

    #[test]
    fn test_all_presets_have_description() {
        for preset in PRESETS {
            assert!(
                !preset.description.is_empty(),
                "Preset '{}' should have a description",
                preset.name
            );
        }
    }

    #[test]
    fn test_all_presets_have_content() {
        for preset in PRESETS {
            assert!(
                !preset.content.is_empty(),
                "Preset '{}' should have content",
                preset.name
            );
        }
    }

    #[test]
    fn test_preset_content_is_valid_yaml() {
        for preset in PRESETS {
            let result: Result<serde_yaml::Value, _> = serde_yaml::from_str(preset.content);
            assert!(
                result.is_ok(),
                "Preset '{}' should be valid YAML: {:?}",
                preset.name,
                result.err()
            );
        }
    }

    #[test]
    fn test_preset_names_returns_all_names() {
        let names = preset_names();
        assert_eq!(names.len(), 10);
        assert!(names.contains(&"code-assist-astra"));
        assert!(names.contains(&"code-assist-multimodel"));
        assert!(names.contains(&"autoresearch"));
        assert!(names.contains(&"debug"));
        assert!(names.contains(&"code-assist"));
        assert!(names.contains(&"research"));
        assert!(names.contains(&"review"));
        assert!(names.contains(&"pdd-to-code-assist"));
        assert!(names.contains(&"software-factory"));
        assert!(names.contains(&"software-factory-invariants"));
    }

    #[test]
    fn test_public_presets_have_completion_path() {
        for preset in PRESETS.iter().filter(|preset| preset.public) {
            assert_public_preset_has_completion_path(preset);
        }
    }

    #[test]
    fn test_public_presets_have_required_events() {
        for preset in PRESETS.iter().filter(|preset| preset.public) {
            assert_public_preset_has_required_events(preset);
        }
    }

    #[test]
    fn test_embedded_presets_use_canonical_artifact_boundary() {
        for preset in PRESETS {
            let config =
                RalphConfig::parse_yaml(preset.content).expect("embedded preset YAML should parse");

            assert_eq!(
                config.core.specs_dir, ".ralph/specs/",
                "Preset '{}' should use the canonical committed specs boundary",
                preset.name
            );
            assert!(
                !preset.content.contains(".agents/scratchpad"),
                "Preset '{}' should not direct artifacts to the legacy agents scratchpad",
                preset.name
            );
            assert!(
                !preset.content.contains("./specs/"),
                "Preset '{}' should not direct artifacts to the legacy top-level specs directory",
                preset.name
            );
        }
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_string()).collect()
    }

    #[test]
    fn test_pdd_to_code_assist_uses_reviewed_increment_loop() {
        let preset = get_preset("pdd-to-code-assist").expect("pdd-to-code-assist should exist");
        let config =
            RalphConfig::parse_yaml(preset.content).expect("embedded preset YAML should parse");

        assert_eq!(config.core.specs_dir, ".ralph/specs/");
        assert!(preset.content.contains(".ralph/specs/{spec_name}/"));
        assert!(preset.content.contains("idea-honing.md"));
        assert!(!preset.content.contains("requirements-interview.md"));

        assert_eq!(
            config.event_loop.required_events,
            strings(&[
                "design.approved",
                "plan.ready",
                "tasks.ready",
                "implementation.ready",
                "validation.passed",
            ])
        );

        let builder = config
            .hats
            .get("builder")
            .expect("builder hat should exist");
        assert_eq!(
            builder.triggers,
            strings(&["tasks.ready", "review.rejected", "validation.failed"])
        );
        assert_eq!(
            builder.publishes,
            strings(&["review.ready", "build.blocked", "plan.revise"])
        );
        assert_eq!(builder.default_publishes.as_deref(), Some("build.blocked"));
        assert!(builder.instructions.contains("`task_id`"));
        assert!(builder.instructions.contains("`task_key`"));
        assert!(
            builder
                .instructions
                .contains("ralph tools task show <task_id> --format json")
        );
        assert!(
            builder
                .instructions
                .contains("ralph tools task start <task_id>")
        );

        let critic = config.hats.get("critic").expect("critic hat should exist");
        assert_eq!(critic.triggers, strings(&["review.ready"]));
        // The Critic advances the queue on a pass: next task, plan revision,
        // or hand-off to the Validator once every implementation task is closed.
        assert_eq!(
            critic.publishes,
            strings(&[
                "review.rejected",
                "tasks.ready",
                "plan.revise",
                "implementation.ready"
            ])
        );
        assert_eq!(critic.default_publishes.as_deref(), Some("review.rejected"));
        assert!(critic.instructions.contains("`task_id`"));
        assert!(critic.instructions.contains("`task_key`"));
        assert!(
            critic
                .instructions
                .contains("ralph tools task show <task_id> --format json")
        );
        assert!(critic.instructions.contains("ralph tools memory add"));

        assert!(
            critic
                .instructions
                .contains("ralph tools task close <task_id>")
        );
        assert!(critic.instructions.contains("ralph tools task ready"));
        // No per-task finalizer: the Validator is the whole-implementation gate.
        assert!(!config.hats.contains_key("finalizer"));

        let task_writer = config
            .hats
            .get("task_writer")
            .expect("task_writer hat should exist");
        assert_eq!(
            task_writer.triggers,
            strings(&["plan.ready", "plan.revise"])
        );
        assert!(
            task_writer
                .instructions
                .contains("`pdd:{spec_name}:step-NN:{task_slug}`")
        );
        assert!(task_writer.instructions.contains("--blocked-by"));

        let validator = config
            .hats
            .get("validator")
            .expect("validator hat should exist");
        assert_eq!(
            validator.default_publishes.as_deref(),
            Some("validation.failed")
        );
        assert!(
            validator
                .instructions
                .contains("`pdd:{spec_name}:validation`")
        );

        let committer = config
            .hats
            .get("committer")
            .expect("committer hat should exist");
        assert_eq!(committer.default_publishes, None);
        assert_eq!(committer.publishes, strings(&["LOOP_COMPLETE"]));
        assert!(committer.instructions.contains("`pdd:{spec_name}:commit`"));
    }

    #[test]
    fn test_code_assist_uses_lean_two_hat_fail_closed_workflow() {
        let preset = get_preset("code-assist").expect("code-assist should exist");
        assert!(
            !preset.content.contains("/home/"),
            "code-assist preset must not embed personal machine paths"
        );

        let config =
            RalphConfig::parse_yaml(preset.content).expect("embedded preset YAML should parse");
        config
            .validate()
            .expect("code-assist preset should pass validation");

        assert_eq!(config.core.specs_dir, ".ralph/specs/");
        assert!(!config.core.scratchpad.enabled);
        assert!(
            config
                .core
                .guardrails
                .iter()
                .any(|g| g.contains("over-deliberating"))
        );
        assert_eq!(
            config.event_loop.required_events,
            strings(&["review.passed"])
        );
        assert_eq!(
            config.event_loop.starting_event.as_deref(),
            Some("build.start")
        );
        assert_eq!(config.event_loop.completion_promise, "LOOP_COMPLETE");
        assert_eq!(config.event_loop.max_iterations, 12);
        assert_eq!(config.event_loop.max_runtime_seconds, 1800);
        assert_eq!(config.cli.backend, "claude");
        assert_eq!(config.hats.len(), 2);
        assert!(!config.hats.contains_key("planner"));
        assert!(!config.hats.contains_key("critic"));
        assert!(!config.hats.contains_key("finalizer"));

        let builder = config
            .hats
            .get("builder")
            .expect("builder hat should exist");
        assert_eq!(
            builder.triggers,
            strings(&["build.start", "review.blocked", "review.rejected"])
        );
        assert_eq!(builder.publishes, strings(&["review.ready"]));
        assert_eq!(builder.default_publishes.as_deref(), Some("review.ready"));
        assert_eq!(builder.max_activations, Some(3));
        assert_eq!(builder.timeout, Some(240));
        assert_eq!(builder.scratchpad.as_ref().map(|s| s.enabled), Some(false));

        let reviewer = config
            .hats
            .get("reviewer")
            .expect("reviewer hat should exist");
        assert_eq!(reviewer.triggers, strings(&["review.ready"]));
        assert_eq!(
            reviewer.publishes,
            strings(&["review.rejected", "review.passed", "LOOP_COMPLETE"])
        );
        assert_eq!(
            reviewer.default_publishes.as_deref(),
            Some("review.rejected"),
            "reviewer must fail closed on non-emitting or aborted runs"
        );
        assert_eq!(reviewer.max_activations, Some(2));
        assert_eq!(reviewer.timeout, Some(120));
        assert_eq!(reviewer.scratchpad.as_ref().map(|s| s.enabled), Some(false));
        assert_eq!(reviewer.disallowed_tools, strings(&["Edit", "Write"]));
        assert!(
            reviewer
                .instructions
                .contains("never repeat long digit/character literals")
        );
    }

    #[test]
    fn test_code_assist_multimodel_uses_four_hat_workflow_with_per_hat_backends() {
        use ralph_core::{EffortLevel, HatBackend};
        let multi =
            RalphConfig::parse_yaml(get_preset("code-assist-multimodel").unwrap().content).unwrap();

        assert_eq!(
            multi.event_loop.required_events,
            strings(&["review.passed"])
        );
        assert_eq!(
            multi.event_loop.starting_event.as_deref(),
            Some("build.start")
        );
        assert_eq!(multi.hats.len(), 4);
        assert_eq!(
            multi.hats["planner"].triggers,
            strings(&["build.start", "plan.revise"])
        );
        assert_eq!(
            multi.hats["builder"].triggers,
            strings(&["tasks.ready", "review.rejected", "finalization.failed"])
        );
        assert_eq!(multi.hats["critic"].triggers, strings(&["review.ready"]));
        assert_eq!(
            multi.hats["critic"].default_publishes.as_deref(),
            Some("review.rejected")
        );
        assert_eq!(
            multi.hats["finalizer"].triggers,
            strings(&["review.passed"])
        );
        assert_eq!(
            multi.hats["finalizer"].default_publishes.as_deref(),
            Some("finalization.failed")
        );

        // Each hat pins the claude backend and names its model with `model:`,
        // and that model is what reaches the hat's command line.
        let global = ralph_adapters::CliBackend::from_config(&multi.cli).unwrap();
        for (id, model) in [
            ("planner", "claude-fable-5-2"),
            ("builder", "claude-opus-5-5"),
            ("critic", "claude-opus-5-5"),
            ("finalizer", "claude-opus-5-5"),
        ] {
            let hat = &multi.hats[id];
            assert!(
                matches!(&hat.backend, Some(HatBackend::Named(name)) if name == "claude"),
                "{id} backend: {:?}",
                hat.backend
            );
            assert_eq!(hat.model.as_deref(), Some(model), "{id} model");
            let (backend, _) =
                crate::loop_runner::resolve_hat_backend(id, Some(hat), &multi.cli, &global)
                    .unwrap();
            let args = backend.build_command("prompt", false).1;
            let at = args.iter().position(|a| a == "--model");
            assert_eq!(
                at.and_then(|i| args.get(i + 1)).map(String::as_str),
                Some(model),
                "{id}: {args:?}"
            );
            assert_eq!(
                args.iter().filter(|a| *a == "--model").count(),
                1,
                "{id}: {args:?}"
            );
        }

        for id in ["planner", "builder", "critic", "finalizer"] {
            assert_eq!(
                multi.hats[id].effort,
                Some(EffortLevel::High),
                "{id} effort"
            );
        }
        // The Critic only rejects for blocking findings and tracks minor ones as follow-ups.
        assert!(multi.hats["critic"].instructions.contains("## Follow-ups"));
    }

    #[test]
    fn test_review_uses_staged_adversarial_completion_contract() {
        let preset = get_preset("review").expect("review preset should exist");
        let config =
            RalphConfig::parse_yaml(preset.content).expect("embedded preset YAML should parse");

        assert_eq!(
            config.event_loop.required_events,
            strings(&["review.section", "analysis.complete"])
        );

        let reviewer = config
            .hats
            .get("reviewer")
            .expect("reviewer hat should exist");
        assert_eq!(
            reviewer.triggers,
            strings(&["review.start", "review.followup"])
        );
        assert_eq!(reviewer.publishes, strings(&["review.section"]));
        assert_eq!(
            reviewer.default_publishes.as_deref(),
            Some("review.section")
        );
        assert!(reviewer.instructions.contains("On `review.start`:"));
        assert!(reviewer.instructions.contains("On `review.followup`:"));
        assert!(reviewer.instructions.contains("`review:step-01:primary`"));
        assert!(reviewer.instructions.contains("`review:step-02:{slug}`"));
        assert!(reviewer.instructions.contains("`task_id` and `task_key`"));
        assert!(reviewer.instructions.contains(".ralph/review/"));
        assert!(reviewer.instructions.contains("findings.md"));

        let analyzer = config
            .hats
            .get("analyzer")
            .expect("analyzer hat should exist");
        assert_eq!(analyzer.triggers, strings(&["review.section"]));
        assert_eq!(analyzer.publishes, strings(&["analysis.complete"]));
        assert_eq!(
            analyzer.default_publishes.as_deref(),
            Some("analysis.complete")
        );
        assert!(
            analyzer
                .instructions
                .contains("ralph tools task start <analysis_task_id>")
        );
        assert!(
            analyzer
                .instructions
                .contains("ralph tools task close <analysis_task_id>")
        );
        assert!(analyzer.instructions.contains("adversarial"));
        // The Closer reads primary_task_id from the analyzer payload.
        assert!(analyzer.instructions.contains("`primary_task_id`"));

        let closer = config.hats.get("closer").expect("closer hat should exist");
        assert_eq!(closer.triggers, strings(&["analysis.complete"]));
        assert_eq!(
            closer.publishes,
            strings(&["review.followup", "REVIEW_COMPLETE"])
        );
        assert_eq!(closer.default_publishes, None);
        assert!(
            closer
                .instructions
                .contains("\"$RALPH_BIN\" tools task close <primary_task_id>")
        );
        // The Reviewer opens each wave's task; the Closer must not create tasks.
        assert!(!closer.instructions.contains("tools task ensure"));
    }

    #[test]
    fn test_research_uses_runtime_tasks_and_memory_discipline() {
        let preset = get_preset("research").expect("research preset should exist");
        let config =
            RalphConfig::parse_yaml(preset.content).expect("embedded preset YAML should parse");

        assert_eq!(config.core.specs_dir, ".ralph/specs/");
        assert_eq!(
            config.event_loop.required_events,
            strings(&["research.finding"])
        );

        let researcher = config
            .hats
            .get("researcher")
            .expect("researcher hat should exist");
        assert_eq!(researcher.publishes, strings(&["research.finding"]));
        assert_eq!(
            researcher.default_publishes.as_deref(),
            Some("research.finding")
        );
        assert!(researcher.instructions.contains(".ralph/research/"));
        assert!(researcher.instructions.contains("plan.md"));
        assert!(researcher.instructions.contains("summary.md"));
        assert!(
            researcher
                .instructions
                .contains("`research:step-01:primary`")
        );
        assert!(
            researcher
                .instructions
                .contains("`research:step-02:{slug}`")
        );
        assert!(
            researcher
                .instructions
                .contains("ralph tools task start <task_id>")
        );
        assert!(researcher.instructions.contains("ralph tools memory add"));
        assert!(researcher.instructions.contains("`task_id`"));
        assert!(researcher.instructions.contains("`task_key`"));

        let synthesizer = config
            .hats
            .get("synthesizer")
            .expect("synthesizer hat should exist");
        assert!(
            synthesizer
                .instructions
                .contains("ralph tools task show <task_id> --format json")
        );
        assert!(
            synthesizer
                .instructions
                .contains("ralph tools task close <task_id>")
        );
        assert!(
            synthesizer
                .instructions
                .contains("`research:step-02:{slug}`")
        );
    }

    #[test]
    fn test_debug_uses_staged_adversarial_fix_contract() {
        let preset = get_preset("debug").expect("debug preset should exist");
        let config =
            RalphConfig::parse_yaml(preset.content).expect("embedded preset YAML should parse");

        assert_eq!(
            config.event_loop.required_events,
            strings(&[
                "hypothesis.test",
                "hypothesis.confirmed",
                "fix.applied",
                "fix.verified",
            ])
        );

        let investigator = config
            .hats
            .get("investigator")
            .expect("investigator hat should exist");
        assert_eq!(
            investigator.triggers,
            strings(&[
                "debug.start",
                "hypothesis.rejected",
                "hypothesis.confirmed",
                "fix.verified",
            ])
        );
        assert_eq!(
            investigator.publishes,
            strings(&["hypothesis.test", "fix.propose", "DEBUG_COMPLETE"])
        );
        assert!(
            investigator
                .instructions
                .contains("On `debug.start` or `hypothesis.rejected`:")
        );
        assert!(
            investigator
                .instructions
                .contains("ralph emit \"hypothesis.test\"")
        );
        assert!(
            investigator
                .instructions
                .contains("ralph tools task start <task_id>")
        );
        assert!(investigator.instructions.contains("`task_id`, `task_key`"));
        assert!(
            investigator
                .instructions
                .contains("On `hypothesis.confirmed`:")
        );
        assert!(investigator.instructions.contains("emit `fix.propose`"));
        assert!(investigator.instructions.contains("On `fix.verified`:"));

        let tester = config.hats.get("tester").expect("tester hat should exist");
        assert_eq!(tester.triggers, strings(&["hypothesis.test"]));
        assert_eq!(
            tester.publishes,
            strings(&["hypothesis.confirmed", "hypothesis.rejected"])
        );
        assert!(
            tester
                .instructions
                .contains("ralph tools task start <task_id>")
        );
        assert!(tester.instructions.contains("adversarial"));

        let fixer = config.hats.get("fixer").expect("fixer hat should exist");
        assert_eq!(fixer.publishes, strings(&["fix.applied", "fix.blocked"]));
        assert_eq!(fixer.default_publishes.as_deref(), Some("fix.blocked"));
        assert!(!fixer.instructions.contains("git commit"));
        assert!(
            fixer
                .instructions
                .contains("ralph tools task start <task_id>")
        );
        assert!(fixer.instructions.contains("ralph tools memory add"));

        let verifier = config
            .hats
            .get("verifier")
            .expect("verifier hat should exist");
        assert_eq!(verifier.publishes, strings(&["fix.verified", "fix.failed"]));
        assert_eq!(verifier.default_publishes.as_deref(), Some("fix.failed"));
        assert!(verifier.instructions.contains("adversarial"));
        assert!(
            verifier
                .instructions
                .contains("ralph tools task start <task_id>")
        );
        assert!(verifier.instructions.contains("`task_id`/`task_key`"));
    }

    #[test]
    fn test_software_factory_uses_gated_two_phase_script_hat_workflow() {
        let preset = get_preset("software-factory").expect("software-factory should exist");
        assert!(
            !preset.content.contains("/home/"),
            "software-factory preset must not embed personal machine paths"
        );

        let canonical_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../presets/software-factory.yml");
        let canonical =
            std::fs::read_to_string(&canonical_path).expect("canonical software-factory.yml");
        assert_eq!(
            preset.content, canonical,
            "embedded software-factory.yml must stay byte-for-byte synced with presets/"
        );

        let config =
            RalphConfig::parse_yaml(preset.content).expect("embedded preset YAML should parse");
        config
            .validate()
            .expect("software-factory preset should pass validation");

        assert_eq!(config.cli.backend, "claude");
        assert!(config.event_loop.enforce_hat_scope);
        assert_eq!(
            config.event_loop.required_events,
            strings(&["review.passed"])
        );
        assert_eq!(
            config.event_loop.starting_event.as_deref(),
            Some("factory.start")
        );
        assert_eq!(config.event_loop.completion_promise, "LOOP_COMPLETE");
        assert_eq!(config.event_loop.max_iterations, 16);
        assert_eq!(config.event_loop.max_runtime_seconds, 1800);
        assert!(!config.core.scratchpad.enabled);

        assert!(
            config.gates.iter().any(|g| g.event == "LOOP_COMPLETE"),
            "software-factory must gate LOOP_COMPLETE"
        );

        let probe = config.hats.get("probe").expect("probe hat should exist");
        assert!(probe.run.is_some(), "probe must be a script hat");

        let upgrader = config
            .hats
            .get("upgrader")
            .expect("upgrader hat should exist");
        assert_eq!(upgrader.timeout, Some(300));
        assert_eq!(upgrader.max_activations, Some(3));

        let build_planner = config
            .hats
            .get("build_planner")
            .expect("build_planner hat should exist");
        assert_eq!(build_planner.disallowed_tools, strings(&["Edit", "Write"]));
        assert_eq!(
            build_planner.default_publishes.as_deref(),
            Some("plan.build")
        );
        assert!(build_planner.instructions.contains("COMPASS.md"));
        assert!(
            config
                .core
                .guardrails
                .iter()
                .any(|g| g.contains("Progress-Token Stall Detector"))
        );

        let verify_gate = config
            .hats
            .get("verify_gate")
            .expect("verify_gate hat should exist");
        assert!(
            verify_gate.run.is_some(),
            "verify_gate must be a script hat"
        );
        assert_eq!(verify_gate.max_activations, Some(12));

        let builder = config
            .hats
            .get("builder")
            .expect("builder hat should exist");
        assert_eq!(builder.max_activations, Some(8));
        assert_eq!(builder.timeout, Some(720));
        assert!(
            verify_gate.max_activations.unwrap() > builder.max_activations.unwrap(),
            "verify_gate.max_activations must exceed builder.max_activations to prevent catch-all fallback"
        );
        assert!(builder.triggers.contains(&"slice.passed".to_string()));
        assert!(builder.triggers.contains(&"builder.timeout".to_string()));
        assert!(builder.triggers.contains(&"upgrader.timeout".to_string()));
        assert!(builder.triggers.contains(&"verifier.timeout".to_string()));

        let verifier = config
            .hats
            .get("verifier")
            .expect("verifier hat should exist");
        assert_eq!(verifier.max_activations, Some(4));
        assert_eq!(verifier.timeout, Some(300));
        assert_eq!(
            verifier.default_publishes.as_deref(),
            Some("verify.rejected"),
            "verifier must fail closed"
        );
        assert_eq!(verifier.disallowed_tools, strings(&["Edit", "Write"]));
        assert!(verifier.publishes.contains(&"slice.passed".to_string()));
        assert!(verifier.publishes.contains(&"review.passed".to_string()));
        assert!(verifier.publishes.contains(&"LOOP_COMPLETE".to_string()));

        assert_no_catch_all_and_all_events_routed(&config);
    }

    fn assert_no_catch_all_and_all_events_routed(config: &RalphConfig) {
        for (hat_id, hat_cfg) in &config.hats {
            for trig in &hat_cfg.triggers {
                assert!(
                    !trig.contains('*'),
                    "hat '{hat_id}' must not declare catch-all trigger '{trig}'"
                );
            }
        }
        let registry = ralph_core::HatRegistry::from_config(config);
        let starting = config
            .event_loop
            .starting_event
            .as_deref()
            .expect("starting_event");
        let start_target = registry.find_by_trigger(starting).map(|id| id.as_str());
        assert!(
            start_target.is_some() && start_target != Some("ralph"),
            "starting_event '{starting}' must route to an explicit scoped hat, got {start_target:?}"
        );
        for gate in &config.gates {
            if let Some(blocked) = gate.blocked.as_deref() {
                let target = registry.find_by_trigger(blocked).map(|id| id.as_str());
                assert!(
                    target.is_some() && target != Some("ralph"),
                    "gate.blocked '{blocked}' must route to an explicit scoped hat, got {target:?}"
                );
            }
        }
        let terminal_or_required = |topic: &str| {
            topic == config.event_loop.completion_promise
                || config.event_loop.cancellation_promise == topic
                || config.event_loop.required_events.iter().any(|e| e == topic)
        };
        for (hat_id, hat_cfg) in &config.hats {
            for topic in &hat_cfg.publishes {
                if terminal_or_required(topic) {
                    continue;
                }
                let target = registry.find_by_trigger(topic).map(|id| id.as_str());
                assert!(
                    target.is_some() && target != Some("ralph"),
                    "published event '{hat_id} -> {topic}' must route to an explicit scoped hat, got {target:?}"
                );
            }
            if let Some(default_topic) = hat_cfg.default_publishes.as_deref()
                && !terminal_or_required(default_topic)
            {
                let target = registry
                    .find_by_trigger(default_topic)
                    .map(|id| id.as_str());
                assert!(
                    target.is_some() && target != Some("ralph"),
                    "default_publishes '{hat_id} -> {default_topic}' must route to an explicit scoped hat, got {target:?}"
                );
            }
            for suffix in ["timeout", "exhausted", "scope_violation"] {
                let topic = format!("{hat_id}.{suffix}");
                let target = registry.find_by_trigger(&topic).map(|id| id.as_str());
                assert!(
                    target.is_some() && target != Some("ralph"),
                    "synthetic event '{topic}' must route to an explicit scoped hat, got {target:?}"
                );
            }
            if hat_cfg.run.is_some() {
                let topic = format!("{hat_id}.failed");
                let target = registry.find_by_trigger(&topic).map(|id| id.as_str());
                assert!(
                    target.is_some() && target != Some("ralph"),
                    "script failure event '{topic}' must route to an explicit scoped hat, got {target:?}"
                );
            }
        }
    }

    #[cfg(unix)]
    fn extract_software_factory_scripts(config: &RalphConfig) -> (&str, &str, &str) {
        let probe_script = match config.hats["probe"].run.as_ref() {
            Some(ralph_core::HatRun::Shell(s)) => s.as_str(),
            other => panic!("expected probe shell script, got {other:?}"),
        };
        let verify_gate_script = match config.hats["verify_gate"].run.as_ref() {
            Some(ralph_core::HatRun::Shell(s)) => s.as_str(),
            other => panic!("expected verify_gate shell script, got {other:?}"),
        };
        let gate_script = config
            .gates
            .iter()
            .find(|g| g.event == "LOOP_COMPLETE")
            .and_then(|g| g.requires.first())
            .and_then(|r| match r {
                ralph_core::GateRequirement::Command(cmd) => cmd.command.last().map(String::as_str),
                ralph_core::GateRequirement::Field(_) => None,
            })
            .expect("LOOP_COMPLETE gate script");
        (probe_script, verify_gate_script, gate_script)
    }

    #[cfg(unix)]
    #[test]
    fn test_software_factory_shell_scripts_are_posix_sh_valid() {
        let preset = get_preset("software-factory").expect("software-factory should exist");
        let config =
            RalphConfig::parse_yaml(preset.content).expect("embedded preset YAML should parse");
        let (probe_script, verify_gate_script, gate_script) =
            extract_software_factory_scripts(&config);

        for (name, script) in [
            ("probe", probe_script),
            ("verify_gate", verify_gate_script),
            ("gates.LOOP_COMPLETE", gate_script),
        ] {
            let out = std::process::Command::new("sh")
                .arg("-n")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .and_then(|mut child| {
                    use std::io::Write;
                    child
                        .stdin
                        .as_mut()
                        .expect("stdin")
                        .write_all(script.as_bytes())?;
                    child.wait_with_output()
                })
                .expect("run sh -n");
            assert!(
                out.status.success(),
                "{name} script failed POSIX sh -n check: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn test_software_factory_mode_detection_across_fixtures() {
        use std::os::unix::fs::PermissionsExt;

        let preset = get_preset("software-factory").expect("software-factory should exist");
        let config =
            RalphConfig::parse_yaml(preset.content).expect("embedded preset YAML should parse");
        let (probe_script, verify_gate_script, gate_script) =
            extract_software_factory_scripts(&config);

        let stub_dir = tempfile::tempdir().expect("stub dir");
        let fake_ralph = stub_dir.path().join("fake-ralph.sh");
        std::fs::write(
            &fake_ralph,
            "#!/bin/sh\nset -eu\nprintf '%s\\t%s\\n' \"$2\" \"$3\" >> \"$FAKE_EMIT_LOG\"\n",
        )
        .expect("write fake ralph");
        let mut perms = std::fs::metadata(&fake_ralph).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_ralph, perms).unwrap();

        let run_hat_script =
            |dir: &std::path::Path, script: &str, verify_script: Option<&std::path::Path>| {
                let emit_log = dir.join(".emit-log");
                let _ = std::fs::remove_file(&emit_log);
                let mut cmd = std::process::Command::new("sh");
                cmd.args(["-eu", "-c", script])
                    .current_dir(dir)
                    .env_remove("RALPH_FACTORY_MODE")
                    .env("RALPH_BIN", &fake_ralph)
                    .env("FAKE_EMIT_LOG", &emit_log);
                if let Some(vs) = verify_script {
                    cmd.env("RALPH_FACTORY_VERIFY_SCRIPT", vs);
                }
                let out = cmd.output().expect("run script");
                let stdout = String::from_utf8_lossy(&out.stdout).to_string();
                let stderr = String::from_utf8_lossy(&out.stderr).to_string();
                assert!(
                    out.status.success(),
                    "script exited {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
                    out.status.code()
                );
                let emitted = std::fs::read_to_string(&emit_log).unwrap_or_default();
                let _ = std::fs::remove_file(&emit_log);
                let (topic, payload) = emitted
                    .trim()
                    .split_once('\t')
                    .expect("expected emitted topic and payload");
                let json: serde_json::Value =
                    serde_json::from_str(payload).expect("emitted payload should be valid JSON");
                (topic.to_string(), json)
            };

        let run_gate_script = |dir: &std::path::Path, verify_script: &std::path::Path| {
            std::process::Command::new("sh")
                .args(["-eu", "-c", gate_script])
                .current_dir(dir)
                .env_remove("RALPH_FACTORY_MODE")
                .env("RALPH_FACTORY_VERIFY_SCRIPT", verify_script)
                .output()
                .expect("run gate script")
        };

        let make_passing_verify_script = |dir: &std::path::Path| {
            let p = dir.join("factory-verify.sh");
            std::fs::write(&p, "#!/bin/sh\nset -eu\necho 'verify ok'\n").expect("write verify");
            let mut perms = std::fs::metadata(&p).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&p, perms).unwrap();
            p
        };

        // 1. Bare container fixture: no .git, no manifest.
        {
            let dir = tempfile::tempdir().expect("bare container");
            std::fs::write(dir.path().join("input.txt"), "hello\n").unwrap();
            std::fs::write(dir.path().join("PROMPT.md"), "Process input.txt\n").unwrap();

            let (topic, report) = run_hat_script(dir.path(), probe_script, None);
            assert_eq!(topic, "upgrade.passed");
            assert_eq!(report["mode"], "container");
            assert_eq!(report["status"], "FAST_PATH");

            let verify_sh = make_passing_verify_script(stub_dir.path());
            let (vg_topic, vg_report) =
                run_hat_script(dir.path(), verify_gate_script, Some(&verify_sh));
            assert_eq!(vg_topic, "checks.green");
            assert_eq!(vg_report["mode"], "container");

            let gate_out = run_gate_script(dir.path(), &verify_sh);
            assert!(
                gate_out.status.success(),
                "gate failed: {}",
                String::from_utf8_lossy(&gate_out.stderr)
            );
            assert!(String::from_utf8_lossy(&gate_out.stdout).contains("GATE PASS (container)"));
        }

        // 2. Nested-repo container fixture (e.g. /app holding ./dclm/.git + ML tests):
        // must stay in container mode and never chase AGENTS.md or missing kenlm/yaml.
        {
            let dir = tempfile::tempdir().expect("nested repo container");
            let nested = dir.path().join("dclm");
            std::fs::create_dir_all(nested.join(".git")).unwrap();
            std::fs::create_dir_all(nested.join("tests")).unwrap();
            std::fs::write(nested.join("pyproject.toml"), "[project]\nname='dclm'\n").unwrap();
            std::fs::write(
                nested.join("tests/test_ml.py"),
                "import yaml, kenlm\ndef test_ml(): assert True\n",
            )
            .unwrap();
            std::fs::write(
                dir.path().join("PROMPT.md"),
                "Remove leaked AWS and HuggingFace API keys from /app/dclm and its git history.\n",
            )
            .unwrap();

            let (topic, report) = run_hat_script(dir.path(), probe_script, None);
            assert_eq!(topic, "upgrade.passed");
            assert_eq!(report["mode"], "container");

            let verify_sh = make_passing_verify_script(stub_dir.path());
            let (vg_topic, vg_report) =
                run_hat_script(dir.path(), verify_gate_script, Some(&verify_sh));
            assert_eq!(vg_topic, "checks.green");
            assert_eq!(vg_report["mode"], "container");

            let gate_out = run_gate_script(dir.path(), &verify_sh);
            assert!(gate_out.status.success());
        }

        // 3. Existing-repo single-task maintenance/sanitization fixture (root .git +
        // pyproject.toml + broken ML test deps, no AGENTS.md): must stay in container mode.
        {
            let dir = tempfile::tempdir().expect("maintenance repo container");
            std::fs::create_dir_all(dir.path().join(".git")).unwrap();
            std::fs::create_dir_all(dir.path().join("tests")).unwrap();
            std::fs::write(
                dir.path().join("pyproject.toml"),
                "[project]\nname='dclm'\n",
            )
            .unwrap();
            std::fs::write(
                dir.path().join("tests/test_ml.py"),
                "import nonexistent_kenlm_pkg\ndef test_ml(): assert True\n",
            )
            .unwrap();
            std::fs::write(
                dir.path().join("PROMPT.md"),
                "# Sanitize Git Repository\nRemove all leaked AWS and HuggingFace API keys from tracked files and rewrite git history so no credentials remain.\n",
            )
            .unwrap();

            let (topic, report) = run_hat_script(dir.path(), probe_script, None);
            assert_eq!(
                topic, "upgrade.passed",
                "maintenance repo should fast-path in container mode, got: {report}"
            );
            assert_eq!(report["mode"], "container");

            let verify_sh = make_passing_verify_script(stub_dir.path());
            let (vg_topic, vg_report) =
                run_hat_script(dir.path(), verify_gate_script, Some(&verify_sh));
            assert_eq!(vg_topic, "checks.green");
            assert_eq!(vg_report["mode"], "container");

            let gate_out = run_gate_script(dir.path(), &verify_sh);
            assert!(
                gate_out.status.success(),
                "gate failed: {}",
                String::from_utf8_lossy(&gate_out.stderr)
            );
            assert!(String::from_utf8_lossy(&gate_out.stdout).contains("GATE PASS (container)"));
        }

        // 4. Real JS repo (M1/M2 style, even mentioning API_KEY/SQLi/XSS in PROMPT.md):
        // must preserve codebase mode and full Phase 1 empirical upgrades.
        {
            let dir = tempfile::tempdir().expect("js repo");
            std::fs::create_dir_all(dir.path().join(".git")).unwrap();
            std::fs::create_dir_all(dir.path().join("src")).unwrap();
            std::fs::write(
                dir.path().join("package.json"),
                r#"{"name":"bookmarks","scripts":{"test":"node --test"}}"#,
            )
            .unwrap();
            std::fs::write(dir.path().join("src/app.js"), "console.log('ok');\n").unwrap();
            std::fs::write(
                dir.path().join("PROMPT.md"),
                "Remove hardcoded API_KEY from this repository, fix SQL injection and XSS, add tag endpoints, and ensure all tests pass.\n",
            )
            .unwrap();

            let (topic, report) = run_hat_script(dir.path(), probe_script, None);
            assert_eq!(topic, "upgrade.needed");
            assert_eq!(report["mode"], "codebase");
        }

        // 5. Real Python repo fixture: must preserve codebase mode.
        {
            let dir = tempfile::tempdir().expect("python repo");
            std::fs::create_dir_all(dir.path().join("src")).unwrap();
            std::fs::create_dir_all(dir.path().join("tests")).unwrap();
            std::fs::write(dir.path().join("pyproject.toml"), "[project]\nname='app'\n").unwrap();
            std::fs::write(
                dir.path().join("src/app.py"),
                "def add(a, b): return a + b\n",
            )
            .unwrap();
            std::fs::write(
                dir.path().join("tests/test_app.py"),
                "def test_ok(): assert 1 + 1 == 2\n",
            )
            .unwrap();
            std::fs::write(
                dir.path().join("PROMPT.md"),
                "Implement CSV export in src/app.py and add pytest unit tests.\n",
            )
            .unwrap();

            let (topic, report) = run_hat_script(dir.path(), probe_script, None);
            assert_eq!(topic, "upgrade.needed");
            assert_eq!(report["mode"], "codebase");
        }

        // 6. Real Rust crate fixture: must preserve codebase mode.
        {
            let dir = tempfile::tempdir().expect("rust repo");
            std::fs::create_dir_all(dir.path().join("src")).unwrap();
            std::fs::write(
                dir.path().join("Cargo.toml"),
                "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            )
            .unwrap();
            std::fs::write(dir.path().join("src/lib.rs"), "pub fn f() -> u32 { 1 }\n").unwrap();
            std::fs::write(
                dir.path().join("PROMPT.md"),
                "Fix the parser bug and add unit tests verified with cargo test.\n",
            )
            .unwrap();

            let (topic, report) = run_hat_script(dir.path(), probe_script, None);
            assert_eq!(topic, "upgrade.needed");
            assert_eq!(report["mode"], "codebase");
        }

        // 7. Real repo with AGENTS.md whose prompt mentions sanitize-git-repo (dogfood case):
        // must stay in codebase mode.
        {
            let dir = tempfile::tempdir().expect("dogfood repo");
            std::fs::create_dir_all(dir.path().join(".git")).unwrap();
            std::fs::write(dir.path().join("AGENTS.md"), "# AGENTS\nConcise map.\n").unwrap();
            std::fs::write(
                dir.path().join("Cargo.toml"),
                "[package]\nname='x'\nversion='0.1.0'\nedition='2021'\n",
            )
            .unwrap();
            std::fs::create_dir_all(dir.path().join("src")).unwrap();
            std::fs::write(dir.path().join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
            std::fs::write(
                dir.path().join("PROMPT.md"),
                "Fix sanitize-git-repo handling when removing leaked API keys from a git repository.\n",
            )
            .unwrap();

            let (topic, report) = run_hat_script(dir.path(), probe_script, None);
            assert_eq!(topic, "upgrade.needed");
            assert_eq!(report["mode"], "codebase");
        }
    }

    #[cfg(unix)]
    #[test]
    fn test_software_factory_v22_mature_repo_polish_fixtures() {
        use std::os::unix::fs::PermissionsExt;

        let preset = get_preset("software-factory").expect("software-factory should exist");
        let config =
            RalphConfig::parse_yaml(preset.content).expect("embedded preset YAML should parse");
        let (probe_script, verify_gate_script, gate_script) =
            extract_software_factory_scripts(&config);

        let stub_dir = tempfile::tempdir().expect("stub dir");
        let fake_ralph = stub_dir.path().join("fake-ralph.sh");
        std::fs::write(
            &fake_ralph,
            "#!/bin/sh\nset -eu\nprintf '%s\\t%s\\n' \"$2\" \"$3\" >> \"$FAKE_EMIT_LOG\"\n",
        )
        .expect("write fake ralph");
        let mut perms = std::fs::metadata(&fake_ralph).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_ralph, perms).unwrap();

        let make_exec = |path: &std::path::Path, body: &str| {
            std::fs::write(path, body).expect("write script");
            let mut p = std::fs::metadata(path).unwrap().permissions();
            p.set_mode(0o755);
            std::fs::set_permissions(path, p).unwrap();
        };

        let git_init_commit = |dir: &std::path::Path| {
            for args in [
                vec!["init", "-q"],
                vec!["config", "user.email", "test@example.com"],
                vec!["config", "user.name", "Test User"],
                vec!["add", "."],
                vec!["commit", "-q", "-m", "initial"],
            ] {
                let status = std::process::Command::new("git")
                    .args(args)
                    .current_dir(dir)
                    .status()
                    .expect("run git");
                assert!(status.success(), "git setup failed");
            }
        };

        let run_hat_script = |dir: &std::path::Path, script: &str| {
            let emit_log = dir.join(".emit-log");
            let _ = std::fs::remove_file(&emit_log);
            let out = std::process::Command::new("sh")
                .args(["-eu", "-c", script])
                .current_dir(dir)
                .env_remove("RALPH_FACTORY_MODE")
                .env("RALPH_BIN", &fake_ralph)
                .env("FAKE_EMIT_LOG", &emit_log)
                .output()
                .expect("run script");
            assert!(
                out.status.success(),
                "script exited {:?}\nstdout:\n{}\nstderr:\n{}",
                out.status.code(),
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            let emitted = std::fs::read_to_string(&emit_log).unwrap_or_default();
            let _ = std::fs::remove_file(&emit_log);
            let (topic, payload) = emitted
                .trim()
                .split_once('\t')
                .expect("expected emitted topic and payload");
            let json: serde_json::Value =
                serde_json::from_str(payload).expect("emitted payload should be valid JSON");
            (topic.to_string(), json)
        };

        let run_gate_script = |dir: &std::path::Path| {
            std::process::Command::new("sh")
                .args(["-eu", "-c", gate_script])
                .current_dir(dir)
                .env_remove("RALPH_FACTORY_MODE")
                .output()
                .expect("run gate script")
        };

        // 1. Polyglot Rust + auxiliary package.json + pre-existing #[ignore] + mature AGENTS.md (>50 lines):
        // must run cargo (never shadow with npm), tolerate pre-existing ignored test, warn on HEAD AGENTS.md.
        {
            let dir = tempfile::tempdir().expect("polyglot rust");
            std::fs::create_dir_all(dir.path().join("src")).unwrap();
            std::fs::create_dir_all(dir.path().join("tests")).unwrap();
            std::fs::write(dir.path().join(".gitignore"), "target/\n").unwrap();
            let mature_agents = "line\n".repeat(65);
            std::fs::write(dir.path().join("AGENTS.md"), &mature_agents).unwrap();
            std::fs::write(
                dir.path().join("Cargo.toml"),
                "[package]\nname = \"poly\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            )
            .unwrap();
            std::fs::write(
                dir.path().join("package.json"),
                r#"{"name":"aux-web","scripts":{"test":"missing_vitest_runner"}}"#,
            )
            .unwrap();
            std::fs::write(
                dir.path().join("src/lib.rs"),
                "pub fn add(a: i32, b: i32) -> i32 { a + b }\n",
            )
            .unwrap();
            std::fs::write(
                dir.path().join("tests/live.rs"),
                "#[test]\n#[ignore = \"requires live API\"]\nfn live_check() {}\n#[test]\nfn unit_ok() { assert_eq!(poly::add(1, 2), 3); }\n",
            )
            .unwrap();
            git_init_commit(dir.path());

            let (topic, report) = run_hat_script(dir.path(), probe_script);
            assert_eq!(
                topic, "upgrade.passed",
                "probe should pass polyglot rust fixture: {report}"
            );
            assert!(
                report["warnings"].as_array().is_some_and(|w| !w.is_empty()),
                "expected mature-repo AGENTS.md warning: {report}"
            );

            let (vg_topic, vg_report) = run_hat_script(dir.path(), verify_gate_script);
            assert_eq!(
                vg_topic, "checks.green",
                "verify_gate should pass polyglot rust fixture: {vg_report}"
            );
            let gate_out = run_gate_script(dir.path());
            assert!(
                gate_out.status.success(),
                "gate failed: {}",
                String::from_utf8_lossy(&gate_out.stderr)
            );

            // Adding a NEW #[ignore] inside git diff MUST fail closed.
            std::fs::write(
                dir.path().join("tests/live.rs"),
                "#[test]\n#[ignore = \"requires live API\"]\nfn live_check() {}\n#[test]\n#[ignore]\nfn new_skip() {}\n#[test]\nfn unit_ok() { assert_eq!(poly::add(1, 2), 3); }\n",
            )
            .unwrap();
            let (vg_topic, vg_report) = run_hat_script(dir.path(), verify_gate_script);
            assert_eq!(
                vg_topic, "verify.blocked",
                "new #[ignore] in diff must fail: {vg_report}"
            );
            assert!(
                vg_report["failures"]
                    .to_string()
                    .contains("newly added skipped/focused test marker"),
                "expected diff-scoped skip failure: {vg_report}"
            );

            // Revert tracked file and drop an untracked test file containing #[ignore]: MUST fail closed.
            let _ = std::process::Command::new("git")
                .args(["checkout", "--", "tests/live.rs"])
                .current_dir(dir.path())
                .status()
                .expect("git checkout");
            std::fs::write(
                dir.path().join("tests/new_skipped.rs"),
                "#[test]\n#[ignore]\nfn sneak() {}\n",
            )
            .unwrap();
            let (vg_topic, vg_report) = run_hat_script(dir.path(), verify_gate_script);
            assert_eq!(
                vg_topic, "verify.blocked",
                "untracked #[ignore] test must fail: {vg_report}"
            );
            let _ = std::fs::remove_file(dir.path().join("tests/new_skipped.rs"));

            // Growing mature AGENTS.md far past HEAD (+25 lines) MUST fail closed.
            let bloated_agents = "line\n".repeat(90);
            std::fs::write(dir.path().join("AGENTS.md"), &bloated_agents).unwrap();
            let (vg_topic, vg_report) = run_hat_script(dir.path(), verify_gate_script);
            assert_eq!(
                vg_topic, "verify.blocked",
                "runaway AGENTS.md growth must fail: {vg_report}"
            );
        }

        // 2. Greenfield/new repo with >50-line AGENTS.md MUST still fail.
        {
            let dir = tempfile::tempdir().expect("greenfield agents");
            std::fs::create_dir_all(dir.path().join("src")).unwrap();
            std::fs::create_dir_all(dir.path().join("test")).unwrap();
            std::fs::write(dir.path().join(".gitignore"), "node_modules/\n").unwrap();
            let long_agents = "line\n".repeat(55);
            std::fs::write(dir.path().join("AGENTS.md"), &long_agents).unwrap();
            std::fs::write(
                dir.path().join("package.json"),
                r#"{"type":"module","scripts":{"test":"node --test"}}"#,
            )
            .unwrap();
            std::fs::write(dir.path().join("src/app.js"), "export const x = 1;\n").unwrap();
            std::fs::write(
                dir.path().join("test/app.test.js"),
                "import test from 'node:test'; import assert from 'node:assert/strict'; test('ok', () => assert.equal(1, 1));\n",
            )
            .unwrap();
            let (topic, report) = run_hat_script(dir.path(), probe_script);
            assert_eq!(
                topic, "upgrade.needed",
                "greenfield >50 AGENTS.md must fail: {report}"
            );
            assert!(
                report["failures"]
                    .to_string()
                    .contains("AGENTS.md has 55 lines")
            );
        }

        // 3. Static-ternary HTML exclusion passes safe static ternaries while failing real XSS.
        {
            let dir = tempfile::tempdir().expect("html ternary");
            std::fs::create_dir_all(dir.path().join("src")).unwrap();
            std::fs::create_dir_all(dir.path().join("test")).unwrap();
            std::fs::write(dir.path().join(".gitignore"), "node_modules/\n").unwrap();
            std::fs::write(dir.path().join("AGENTS.md"), "# app\n").unwrap();
            std::fs::write(
                dir.path().join("package.json"),
                r#"{"type":"module","scripts":{"test":"node --test"}}"#,
            )
            .unwrap();
            std::fs::write(
                dir.path().join("test/app.test.js"),
                "import test from 'node:test'; import assert from 'node:assert/strict'; test('ok', () => assert.equal(1, 1));\n",
            )
            .unwrap();
            std::fs::write(
                dir.path().join("src/view.js"),
                "export const view = (cond, i) => `<p ${i === 0 ? 'open' : ''} ${cond ? 'a' : 'b'}>ok</p>`;\n",
            )
            .unwrap();
            let (topic, report) = run_hat_script(dir.path(), probe_script);
            assert_eq!(
                topic, "upgrade.passed",
                "static ternary should not false-positive: {report}"
            );

            std::fs::write(
                dir.path().join("src/view.js"),
                "export const view = (cond, userInput) => `<p ${cond ? userInput : 'b'}>ok</p>`;\n",
            )
            .unwrap();
            let (topic, report) = run_hat_script(dir.path(), verify_gate_script);
            assert_eq!(
                topic, "verify.blocked",
                "dynamic ternary XSS must fail closed: {report}"
            );

            std::fs::write(
                dir.path().join("src/view.js"),
                "export const view = (userInput) => `<p>${userInput}</p>`;\n",
            )
            .unwrap();
            let (topic, report) = run_hat_script(dir.path(), verify_gate_script);
            assert_eq!(
                topic, "verify.blocked",
                "direct userInput XSS must fail closed: {report}"
            );
        }

        // 4. TypeScript/Node/Pi-Roam plugin support: `.ts` test files + local `tsc` + `esbuild` build script.
        {
            let dir = tempfile::tempdir().expect("ts plugin");
            std::fs::create_dir_all(dir.path().join("node_modules/.bin")).unwrap();
            std::fs::create_dir_all(dir.path().join("test")).unwrap();
            std::fs::write(dir.path().join(".gitignore"), "node_modules/\n").unwrap();
            std::fs::write(dir.path().join("AGENTS.md"), "# ts-plugin\n").unwrap();
            std::fs::write(dir.path().join("tsconfig.json"), "{}\n").unwrap();
            std::fs::write(
                dir.path().join("plugin.ts"),
                "export const name = 'demo';\n",
            )
            .unwrap();
            std::fs::write(
                dir.path().join("test/smoke.test.mjs"),
                "import test from 'node:test'; import assert from 'node:assert/strict'; test('ok', () => assert.equal(1, 1));\n",
            )
            .unwrap();
            std::fs::write(
                dir.path().join("test/server.test.ts"),
                "// ts test file recognized by node_test_exts\n",
            )
            .unwrap();
            std::fs::write(
                dir.path().join("package.json"),
                r#"{"type":"module","scripts":{"build":"esbuild plugin.ts --outfile=dist/plugin.js","test":"node --disable-warning=ExperimentalWarning --test \"test/*.test.mjs\""}}"#,
            )
            .unwrap();
            let tsc_marker = dir.path().join(".tsc-ran");
            let esbuild_marker = dir.path().join(".esbuild-ran");
            make_exec(
                &dir.path().join("node_modules/.bin/tsc"),
                &format!(
                    "#!/bin/sh\nset -eu\necho \"$*\" > '{}'\n",
                    tsc_marker.display()
                ),
            );
            make_exec(
                &dir.path().join("node_modules/.bin/esbuild"),
                &format!(
                    "#!/bin/sh\nset -eu\necho \"$*\" > '{}'\n",
                    esbuild_marker.display()
                ),
            );
            let (topic, report) = run_hat_script(dir.path(), probe_script);
            assert_eq!(
                topic, "upgrade.passed",
                "ts plugin fixture should pass: {report}"
            );
            assert!(tsc_marker.is_file(), "expected local tsc --noEmit to run");
            assert!(
                esbuild_marker.is_file(),
                "expected esbuild build script to run"
            );

            // Failing tsc must block verify_gate.
            make_exec(
                &dir.path().join("node_modules/.bin/tsc"),
                "#!/bin/sh\necho 'TS2322 type mismatch' >&2\nexit 2\n",
            );
            let (vg_topic, vg_report) = run_hat_script(dir.path(), verify_gate_script);
            assert_eq!(
                vg_topic, "verify.blocked",
                "failing tsc must fail closed: {vg_report}"
            );
            assert!(
                vg_report["failures"]
                    .to_string()
                    .contains("tsc --noEmit failed")
            );
        }
    }

    #[test]
    fn test_software_factory_invariants_topology_sync_and_scripts() {
        let preset = get_preset("software-factory-invariants")
            .expect("software-factory-invariants should exist");
        assert!(
            !preset.content.contains("/home/"),
            "software-factory-invariants preset must not embed personal machine paths"
        );

        let canonical_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../presets/software-factory-invariants.yml");
        let canonical = std::fs::read_to_string(&canonical_path)
            .expect("canonical software-factory-invariants.yml");
        assert_eq!(
            preset.content, canonical,
            "embedded software-factory-invariants.yml must stay byte-for-byte synced with presets/"
        );

        let config =
            RalphConfig::parse_yaml(preset.content).expect("embedded preset YAML should parse");
        config
            .validate()
            .expect("software-factory-invariants preset should pass validation");

        assert!(config.event_loop.enforce_hat_scope);
        assert_eq!(config.hats.len(), 9);
        assert!(config.hats.contains_key("build_planner"));
        assert!(config.hats.contains_key("invariant_author"));
        assert!(config.hats.contains_key("invariant_red_gate"));
        assert!(config.hats.contains_key("invariant_dispute_gate"));
        assert!(
            config.hats["invariant_author"]
                .instructions
                .contains("<= 240")
        );
        assert!(
            config.hats["invariant_author"]
                .instructions
                .contains("Object.keys(mod).sort()")
        );
        assert!(
            config.hats["builder"]
                .publishes
                .contains(&"invariants.dispute".to_string())
        );
        assert!(
            config.hats["verify_gate"].max_activations.unwrap()
                > config.hats["builder"].max_activations.unwrap()
        );
        assert_no_catch_all_and_all_events_routed(&config);

        #[cfg(unix)]
        {
            let gate_script = config
                .gates
                .iter()
                .find(|g| g.event == "LOOP_COMPLETE")
                .and_then(|g| g.requires.first())
                .and_then(|r| match r {
                    ralph_core::GateRequirement::Command(cmd) => {
                        cmd.command.last().map(String::as_str)
                    }
                    ralph_core::GateRequirement::Field(_) => None,
                })
                .expect("LOOP_COMPLETE gate script");
            for (name, hat_id) in [
                ("probe", "probe"),
                ("invariant_red_gate", "invariant_red_gate"),
                ("invariant_dispute_gate", "invariant_dispute_gate"),
                ("verify_gate", "verify_gate"),
            ] {
                let script = match config.hats[hat_id].run.as_ref() {
                    Some(ralph_core::HatRun::Shell(s)) => s.as_str(),
                    other => panic!("expected {name} shell script, got {other:?}"),
                };
                let out = std::process::Command::new("sh")
                    .arg("-n")
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .and_then(|mut child| {
                        use std::io::Write;
                        child
                            .stdin
                            .as_mut()
                            .expect("stdin")
                            .write_all(script.as_bytes())?;
                        child.wait_with_output()
                    })
                    .expect("run sh -n");
                assert!(
                    out.status.success(),
                    "{name} script failed POSIX sh -n check: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
            }
            let out = std::process::Command::new("sh")
                .arg("-n")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .and_then(|mut child| {
                    use std::io::Write;
                    child
                        .stdin
                        .as_mut()
                        .expect("stdin")
                        .write_all(gate_script.as_bytes())?;
                    child.wait_with_output()
                })
                .expect("run sh -n");
            assert!(
                out.status.success(),
                "LOOP_COMPLETE gate script failed POSIX sh -n check: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn test_software_factory_v24_compass_optional_detection() {
        use std::os::unix::fs::PermissionsExt;

        let preset = get_preset("software-factory").expect("software-factory should exist");
        let config =
            RalphConfig::parse_yaml(preset.content).expect("embedded preset YAML should parse");
        let (probe_script, _, _) = extract_software_factory_scripts(&config);

        let stub_dir = tempfile::tempdir().expect("stub dir");
        let fake_ralph = stub_dir.path().join("fake-ralph.sh");
        std::fs::write(
            &fake_ralph,
            "#!/bin/sh\nset -eu\nprintf '%s\\t%s\\n' \"$2\" \"$3\" >> \"$FAKE_EMIT_LOG\"\n",
        )
        .unwrap();
        let mut perms = std::fs::metadata(&fake_ralph).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_ralph, perms).unwrap();

        let run_probe = |dir: &std::path::Path| {
            let emit_log = dir.join(".emit-log");
            let _ = std::fs::remove_file(&emit_log);
            let out = std::process::Command::new("sh")
                .args(["-eu", "-c", probe_script])
                .current_dir(dir)
                .env_remove("RALPH_FACTORY_MODE")
                .env("RALPH_BIN", &fake_ralph)
                .env("FAKE_EMIT_LOG", &emit_log)
                .output()
                .expect("run probe");
            assert!(out.status.success());
            let emitted = std::fs::read_to_string(&emit_log).unwrap();
            let _ = std::fs::remove_file(&emit_log);
            let (topic, payload) = emitted.trim().split_once('\t').unwrap();
            (
                topic.to_string(),
                serde_json::from_str::<serde_json::Value>(payload).unwrap(),
            )
        };

        let dir = tempfile::tempdir().expect("js app");
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::create_dir_all(dir.path().join("test")).unwrap();
        std::fs::write(dir.path().join(".gitignore"), "node_modules/\n").unwrap();
        std::fs::write(dir.path().join("AGENTS.md"), "# app\n").unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"type":"module","scripts":{"test":"node --test"}}"#,
        )
        .unwrap();
        std::fs::write(dir.path().join("src/app.js"), "export const v = 1;\n").unwrap();
        std::fs::write(
            dir.path().join("test/app.test.js"),
            "import test from 'node:test'; import assert from 'node:assert/strict'; test('ok', () => assert.equal(1, 1));\n",
        )
        .unwrap();

        let (topic, report) = run_probe(dir.path());
        assert_eq!(topic, "upgrade.passed");
        assert_eq!(report["compass_present"], false);

        std::fs::write(
            dir.path().join("COMPASS.md"),
            "## Protected Seams\nKeep src/app.js pure.\n",
        )
        .unwrap();
        let (topic, report) = run_probe(dir.path());
        assert_eq!(topic, "upgrade.passed");
        assert_eq!(report["compass_present"], true);
    }

    #[cfg(unix)]
    #[test]
    fn test_software_factory_invariants_offline_smoke_fixtures() {
        use std::os::unix::fs::PermissionsExt;

        let preset = get_preset("software-factory-invariants")
            .expect("software-factory-invariants should exist");
        let config =
            RalphConfig::parse_yaml(preset.content).expect("embedded preset YAML should parse");
        let red_gate = match config.hats["invariant_red_gate"].run.as_ref() {
            Some(ralph_core::HatRun::Shell(s)) => s.as_str(),
            other => panic!("expected invariant_red_gate script, got {other:?}"),
        };
        let dispute_gate = match config.hats["invariant_dispute_gate"].run.as_ref() {
            Some(ralph_core::HatRun::Shell(s)) => s.as_str(),
            other => panic!("expected invariant_dispute_gate script, got {other:?}"),
        };
        let (_, verify_gate, gate_script) = extract_software_factory_scripts(&config);

        let stub_dir = tempfile::tempdir().expect("stub dir");
        let fake_ralph = stub_dir.path().join("fake-ralph.sh");
        std::fs::write(
            &fake_ralph,
            "#!/bin/sh\nset -eu\nprintf '%s\\t%s\\n' \"$2\" \"$3\" >> \"$FAKE_EMIT_LOG\"\n",
        )
        .unwrap();
        let mut perms = std::fs::metadata(&fake_ralph).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_ralph, perms).unwrap();

        let run_script = |dir: &std::path::Path, script: &str, payload_env: Option<&str>| {
            let emit_log = dir.join(".emit-log");
            let _ = std::fs::remove_file(&emit_log);
            let mut cmd = std::process::Command::new("sh");
            cmd.args(["-eu", "-c", script])
                .current_dir(dir)
                .env_remove("RALPH_FACTORY_MODE")
                .env("RALPH_BIN", &fake_ralph)
                .env("FAKE_EMIT_LOG", &emit_log);
            if let Some(p) = payload_env {
                cmd.env("RALPH_TRIGGER_PAYLOAD", p);
            }
            let out = cmd.output().expect("run script");
            assert!(
                out.status.success(),
                "script failed {:?}\nstdout:\n{}\nstderr:\n{}",
                out.status.code(),
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            let emitted = std::fs::read_to_string(&emit_log).unwrap();
            let _ = std::fs::remove_file(&emit_log);
            let (topic, payload) = emitted.trim().split_once('\t').unwrap();
            (
                topic.to_string(),
                serde_json::from_str::<serde_json::Value>(payload).unwrap(),
            )
        };

        let dir = tempfile::tempdir().expect("inv fixture");
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::create_dir_all(dir.path().join("test")).unwrap();
        std::fs::create_dir_all(dir.path().join(".ralph-invariants")).unwrap();
        std::fs::write(dir.path().join(".gitignore"), "node_modules/\n").unwrap();
        std::fs::write(dir.path().join("AGENTS.md"), "# app\n").unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"type":"module","scripts":{"test":"node --test"}}"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/mod.mjs"),
            "export const add = (a, b) => 0;\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("test/mod.test.mjs"),
            "import test from 'node:test'; import assert from 'node:assert/strict'; test('ok', () => assert.equal(1, 1));\n",
        )
        .unwrap();

        let inv_path = dir.path().join(".ralph-invariants/verify_invariants.mjs");

        // 1. Rubber-stamp 0-exit script rejected on attempt 1 -> invariants.invalid.
        std::fs::write(
            &inv_path,
            "import assert from 'node:assert/strict';\nimport { pathToFileURL } from 'node:url';\nimport path from 'node:path';\nconst mod = await import(pathToFileURL(path.resolve('src/mod.mjs')).href);\nassert.equal(typeof mod.add, 'function');\n",
        )
        .unwrap();
        let (topic, report) = run_script(dir.path(), red_gate, None);
        assert_eq!(topic, "invariants.invalid", "{report}");
        assert_eq!(report["promotable"], false);
        assert!(!dir.path().join(".ralph/invariants.sha256").exists());

        // 2. Closed exact-export equality rejected; attempt 2 -> loop.cancel.
        std::fs::write(
            &inv_path,
            "import assert from 'node:assert/strict';\nimport * as mod from '../src/mod.mjs';\nassert.deepEqual(Object.keys(mod).sort(), ['add']);\nassert.equal(mod.add(1, 2), 3);\nawait import('../src/mod.mjs');\n",
        )
        .unwrap();
        let (topic, report) = run_script(dir.path(), red_gate, None);
        assert_eq!(topic, "loop.cancel", "{report}");
        assert!(
            report["failures"]
                .to_string()
                .contains("closed exact-export equality")
        );

        // 3. Reset attempts and verify >250 lines rejected.
        std::fs::write(dir.path().join(".ralph/invariant-red-attempts"), "0\n").unwrap();
        std::fs::write(&inv_path, "// filler\n".repeat(255)).unwrap();
        let (topic, report) = run_script(dir.path(), red_gate, None);
        assert_eq!(topic, "invariants.invalid", "{report}");
        assert!(report["failures"].to_string().contains("255 lines > 250"));

        // 4. Genuine red-before-green invariant passes red gate and locks SHA-256 (promotable=false).
        std::fs::write(dir.path().join(".ralph/invariant-red-attempts"), "0\n").unwrap();
        std::fs::write(
            &inv_path,
            "import assert from 'node:assert/strict';\nimport { pathToFileURL } from 'node:url';\nimport path from 'node:path';\nconst mod = await import(pathToFileURL(path.resolve('src/mod.mjs')).href);\nassert.equal(typeof mod.add, 'function');\nassert.equal(mod.add(2, 3), 5);\n",
        )
        .unwrap();
        let (topic, report) = run_script(dir.path(), red_gate, None);
        assert_eq!(topic, "invariants.locked", "{report}");
        assert_eq!(report["status"], "RED_VERIFIED");
        assert_eq!(report["promotable"], false);
        let locked_sha = std::fs::read_to_string(dir.path().join(".ralph/invariants.sha256"))
            .unwrap()
            .trim()
            .to_string();
        assert_eq!(locked_sha.len(), 64);

        // 5. Tampered invariant before dispute is rejected -> loop.cancel.
        let orig_inv = std::fs::read_to_string(&inv_path).unwrap();
        std::fs::write(&inv_path, format!("{orig_inv}// tamper\n")).unwrap();
        let (topic, report) = run_script(dir.path(), dispute_gate, Some("bad repro"));
        assert_eq!(topic, "loop.cancel", "{report}");
        assert_eq!(report["status"], "DISPUTE_REJECTED_TAMPER");
        std::fs::write(&inv_path, &orig_inv).unwrap();

        // 6. 1st legitimate dispute accepted -> count=1, unlocks invariants.sha256.
        let (topic, report) = run_script(
            dir.path(),
            dispute_gate,
            Some("line 6 contradicts PROMPT.md"),
        );
        assert_eq!(topic, "invariants.dispute.accepted", "{report}");
        assert_eq!(report["dispute_count"], 1);
        assert!(!dir.path().join(".ralph/invariants.sha256").exists());
        assert_eq!(
            std::fs::read_to_string(dir.path().join(".ralph/invariant-dispute-count"))
                .unwrap()
                .trim(),
            "1"
        );

        // Re-lock invariant after accepted dispute.
        let (topic, report) = run_script(dir.path(), red_gate, None);
        assert_eq!(topic, "invariants.locked", "{report}");

        // 7. 2nd dispute rejected -> loop.cancel (max 1).
        let (topic, report) = run_script(dir.path(), dispute_gate, Some("second dispute"));
        assert_eq!(topic, "loop.cancel", "{report}");
        assert_eq!(report["status"], "DISPUTE_EXHAUSTED");

        // 8. Implement app cleanly, verify_gate marks PENDING_LOOP_COMPLETE (promotable=false),
        // then gates.LOOP_COMPLETE promotes to PROMOTABLE (promotable=true).
        std::fs::write(
            dir.path().join("src/mod.mjs"),
            "export const add = (a, b) => a + b;\n",
        )
        .unwrap();

        // Gate must FAIL if verify_gate never emitted checks.green (no promotion record).
        let gate_no_promo = std::process::Command::new("sh")
            .args(["-eu", "-c", gate_script])
            .current_dir(dir.path())
            .env_remove("RALPH_FACTORY_MODE")
            .output()
            .unwrap();
        assert!(!gate_no_promo.status.success());

        // Run verify_gate -> checks.green + promotable=false.
        let (topic, report) = run_script(dir.path(), verify_gate, None);
        assert_eq!(topic, "checks.green", "{report}");
        let promo_mid: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(dir.path().join(".ralph/invariant-promotion.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(promo_mid["checks_green"], true);
        assert_eq!(promo_mid["loop_complete"], false);
        assert_eq!(promo_mid["promotable"], false);

        // Run LOOP_COMPLETE gate -> promotes to PROMOTABLE.
        let gate_ok = std::process::Command::new("sh")
            .args(["-eu", "-c", gate_script])
            .current_dir(dir.path())
            .env_remove("RALPH_FACTORY_MODE")
            .output()
            .unwrap();
        assert!(
            gate_ok.status.success(),
            "{}",
            String::from_utf8_lossy(&gate_ok.stderr)
        );
        let promo_final: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(dir.path().join(".ralph/invariant-promotion.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(promo_final["status"], "PROMOTABLE");
        assert_eq!(promo_final["promotable"], true);
        assert_eq!(promo_final["checks_green"], true);
        assert_eq!(promo_final["loop_complete"], true);

        // Tampering with verify_invariants.mjs fails verify_gate (verify.rejected) and clears promotion.
        std::fs::write(&inv_path, format!("{orig_inv}// tampered\n")).unwrap();
        let (topic, report) = run_script(dir.path(), verify_gate, None);
        assert_eq!(topic, "verify.rejected", "{report}");
        assert_eq!(report["status"], "TAMPER_FAIL");
        assert!(!dir.path().join(".ralph/invariant-promotion.json").exists());
    }
}
