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
        description: "Software Factory v3.0 lean closed-loop (H1, no build_planner): probe, upgrade, build, verify_gate, and verifier",
        content: include_str!("../presets/software-factory.yml"),
        public: true,
    },
    EmbeddedPreset {
        name: "software-factory-invariants",
        description: "Software Factory v3.0 Invariants (H2 + immutable _helpers.mjs): adds delta-only pre-build black-box invariants, 1-shot dispute gate, and safe lock promotion",
        content: include_str!("../presets/software-factory-invariants.yml"),
        public: true,
    },
    EmbeddedPreset {
        name: "software-factory-swarm",
        description: "Opt-in v3.0 bounded swarm software factory: parallel read_only verifier (veto_on_fail) and adaptive worktree-isolated builder",
        content: include_str!("../presets/software-factory-swarm.yml"),
        public: true,
    },
    EmbeddedPreset {
        name: "software-factory-invariants-swarm",
        description: "Opt-in v3.0 high-assurance factory (H3 + immutable _helpers.mjs): 2x parallel read_only aspect verifiers + Live Board + veto_on_fail verdict",
        content: include_str!("../presets/software-factory-invariants-swarm.yml"),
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
        assert_eq!(presets.len(), 12, "Expected 12 public presets");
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
        assert_eq!(names.len(), 12);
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
        assert!(names.contains(&"software-factory-swarm"));
        assert!(names.contains(&"software-factory-invariants-swarm"));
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
        assert_eq!(config.event_loop.max_iterations, 14);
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

        assert_eq!(config.hats.len(), 5);
        assert!(
            !config.hats.contains_key("build_planner"),
            "promoted H1 software-factory must omit build_planner"
        );
        assert!(config.event_loop.stall_detection.enabled);
        assert_eq!(config.event_loop.stall_detection.max_identical_reads, 2);
        assert_eq!(
            config.event_loop.stall_detection.max_no_progress_tool_calls,
            8
        );
        assert_eq!(
            config.event_loop.stall_detection.no_progress_timeout_secs,
            120
        );
        assert_eq!(config.event_loop.stall_detection.max_stalls, 2);
        assert_eq!(config.core.guardrails.len(), 3);
        assert!(
            config
                .core
                .guardrails
                .iter()
                .all(|g| !g.contains("Progress-Token Stall Detector")),
            "mechanical stall detection belongs in the engine, not core.guardrails prose"
        );
        assert!(
            config
                .core
                .guardrails
                .iter()
                .any(|g| g.contains("verifiable first"))
        );
        assert!(
            config
                .core
                .guardrails
                .iter()
                .any(|g| g.contains("Fix root causes"))
        );
        assert!(
            config
                .core
                .guardrails
                .iter()
                .any(|g| g.contains("loop.cancel"))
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
        assert!(builder.triggers.contains(&"upgrade.passed".to_string()));
        assert!(builder.triggers.contains(&"slice.passed".to_string()));
        assert!(builder.triggers.contains(&"builder.timeout".to_string()));
        assert!(builder.triggers.contains(&"upgrader.timeout".to_string()));
        assert!(builder.triggers.contains(&"verifier.timeout".to_string()));
        assert!(builder.instructions.contains("3-bullet plan"));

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

    #[test]
    fn test_software_factory_v25_line_budget_and_native_commands() {
        let preset = get_preset("software-factory").expect("software-factory should exist");
        let lines = preset.content.lines().count();
        assert!(
            lines <= 105,
            "software-factory.yml must be <= 105 lines, got {lines}"
        );
        assert!(
            !preset.content.contains("<<"),
            "must not contain inline heredocs"
        );
        assert!(
            !preset.content.contains("sparks"),
            "must not mention sparks"
        );

        let config =
            RalphConfig::parse_yaml(preset.content).expect("embedded preset YAML should parse");
        assert_eq!(
            config.hats["probe"]
                .run
                .as_ref()
                .map(ralph_core::HatRun::argv),
            Some(strings(&["ralph", "factory", "probe"]))
        );
        assert_eq!(
            config.hats["verify_gate"]
                .run
                .as_ref()
                .map(ralph_core::HatRun::argv),
            Some(strings(&["ralph", "factory", "verify"]))
        );
        let gate_cmd = config
            .gates
            .iter()
            .find(|g| g.event == "LOOP_COMPLETE")
            .and_then(|g| g.requires.first())
            .and_then(|r| match r {
                ralph_core::GateRequirement::Command(cmd) => Some(cmd.command.clone()),
                ralph_core::GateRequirement::Field(_) => None,
            });
        assert_eq!(gate_cmd, Some(strings(&["ralph", "factory", "gate"])));
    }

    #[test]
    fn test_software_factory_swarm_presets_topology_sync_and_line_caps() {
        for (name, max_lines) in [
            ("software-factory-swarm", 155usize),
            ("software-factory-invariants-swarm", 160usize),
        ] {
            let preset = get_preset(name).unwrap_or_else(|| panic!("{name} should exist"));
            let lines = preset.content.lines().count();
            assert!(
                lines <= max_lines,
                "{name}.yml must be <= {max_lines} lines, got {lines}"
            );
            assert!(
                !preset.content.contains("<<"),
                "{name} must not contain inline heredocs"
            );
            assert!(
                !preset.content.contains("sparks"),
                "{name} must not mention sparks"
            );

            let canonical_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join(format!("../../presets/{name}.yml"));
            let canonical = std::fs::read_to_string(&canonical_path)
                .unwrap_or_else(|_| panic!("canonical {name}.yml"));
            assert_eq!(
                preset.content, canonical,
                "embedded {name}.yml must stay byte-for-byte synced with presets/"
            );

            let config = RalphConfig::parse_yaml(preset.content)
                .unwrap_or_else(|e| panic!("{name} YAML parse failed: {e}"));
            let warnings = config
                .validate()
                .unwrap_or_else(|e| panic!("{name} validation failed: {e}"));
            assert!(
                warnings.is_empty(),
                "{name} should validate with 0 warnings, got: {warnings:?}"
            );
            assert_no_catch_all_and_all_events_routed(&config);
        }
    }

    #[test]
    fn test_software_factory_invariants_v25_topology_sync_and_native_commands() {
        let preset = get_preset("software-factory-invariants")
            .expect("software-factory-invariants should exist");
        let lines = preset.content.lines().count();
        assert!(
            lines <= 185,
            "software-factory-invariants.yml must be <= 185 lines, got {lines}"
        );
        assert!(
            !preset.content.contains("/home/"),
            "software-factory-invariants preset must not embed personal machine paths"
        );
        assert!(
            !preset.content.contains("<<"),
            "must not contain inline heredocs"
        );
        assert!(
            !preset.content.contains("sparks"),
            "must not mention sparks"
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
        assert!(config.event_loop.stall_detection.enabled);
        assert_eq!(config.event_loop.stall_detection.max_identical_reads, 2);
        assert_eq!(
            config.event_loop.stall_detection.max_no_progress_tool_calls,
            8
        );
        assert_eq!(
            config.event_loop.stall_detection.no_progress_timeout_secs,
            120
        );
        assert_eq!(config.event_loop.stall_detection.max_stalls, 2);
        assert_eq!(config.core.guardrails.len(), 3);
        assert!(
            config
                .core
                .guardrails
                .iter()
                .all(|g| !g.contains("Progress-Token Stall Detector")),
            "mechanical stall detection belongs in the engine, not core.guardrails prose"
        );
        assert_eq!(config.hats.len(), 8);
        assert!(!config.hats.contains_key("build_planner"));
        assert!(config.hats.contains_key("invariant_author"));
        assert!(config.hats.contains_key("invariant_red_gate"));
        assert!(config.hats.contains_key("invariant_dispute_gate"));
        assert!(
            config.hats["invariant_author"]
                .instructions
                .contains("<=180")
        );
        assert!(
            config.hats["invariant_author"]
                .instructions
                .contains("50-90 LOC")
        );
        assert!(
            config.hats["invariant_author"]
                .instructions
                .contains("./_helpers.mjs")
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
        assert_eq!(
            config.hats["probe"]
                .run
                .as_ref()
                .map(ralph_core::HatRun::argv),
            Some(strings(&["ralph", "factory", "probe", "--invariants"]))
        );
        assert_eq!(
            config.hats["invariant_red_gate"]
                .run
                .as_ref()
                .map(ralph_core::HatRun::argv),
            Some(strings(&["ralph", "factory", "invariants", "red-gate"]))
        );
        assert_eq!(
            config.hats["invariant_dispute_gate"]
                .run
                .as_ref()
                .map(ralph_core::HatRun::argv),
            Some(strings(&["ralph", "factory", "invariants", "dispute-gate"]))
        );
        assert_eq!(
            config.hats["verify_gate"]
                .run
                .as_ref()
                .map(ralph_core::HatRun::argv),
            Some(strings(&["ralph", "factory", "verify", "--invariants"]))
        );
        let gate_cmd = config
            .gates
            .iter()
            .find(|g| g.event == "LOOP_COMPLETE")
            .and_then(|g| g.requires.first())
            .and_then(|r| match r {
                ralph_core::GateRequirement::Command(cmd) => Some(cmd.command.clone()),
                ralph_core::GateRequirement::Field(_) => None,
            });
        assert_eq!(
            gate_cmd,
            Some(strings(&["ralph", "factory", "gate", "--invariants"]))
        );
        assert_no_catch_all_and_all_events_routed(&config);
    }
}
