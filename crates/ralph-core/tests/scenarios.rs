//! Validate the scripted responses in the scenario fixtures. ScenarioRunner
//! drives a mock backend, so this checks the script rather than hat routing.

use ralph_core::testing::{MockBackend, Scenario, ScenarioRunner};
use ralph_core::{EventParser, RalphConfig};
use serde::Deserialize;
use std::fs;

#[derive(Debug, Deserialize)]
struct ScenarioYaml {
    name: String,
    description: String,
    config: ConfigYaml,
    mock_responses: Vec<String>,
    expected: ExpectedYaml,
}

#[derive(Debug, Deserialize)]
struct ConfigYaml {
    prompt_file: String,
    max_iterations: u32,
}

#[derive(Debug, Deserialize)]
struct ExpectedYaml {
    iterations: usize,
    events: Vec<EventYaml>,
    completion: bool,
    #[serde(default)]
    injected_events: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct EventYaml {
    topic: String,
}

fn load_scenario(path: &str) -> ScenarioYaml {
    let content =
        fs::read_to_string(path).unwrap_or_else(|e| panic!("Failed to read {}: {}", path, e));
    serde_yaml::from_str(&content).unwrap_or_else(|e| panic!("Failed to parse {}: {}", path, e))
}

#[test]
fn scenario_fixtures_replay_the_declared_events() {
    let parser = EventParser::new();
    for name in [
        "solo_mode",
        "multi_hat",
        "orphaned_events",
        "default_publishes",
        "mixed_backends",
    ] {
        let yaml = load_scenario(&format!("tests/scenarios/{name}.yml"));
        assert_eq!(yaml.name, name);
        assert!(!yaml.description.is_empty(), "{name}");
        let turns = yaml.mock_responses.len();
        assert!(
            turns > 0 && turns <= yaml.config.max_iterations as usize,
            "{name}"
        );

        let mut config = RalphConfig::default();
        config.max_iterations = Some(yaml.config.max_iterations);
        config.prompt_file = Some(yaml.config.prompt_file);
        let scenario = Scenario::new(name, config).with_iterations(turns);
        let backend = MockBackend::new(yaml.mock_responses);
        let trace = ScenarioRunner::new(backend.clone()).run(&scenario);
        assert_eq!(trace.iterations, yaml.expected.iterations, "{name}");
        assert_eq!(backend.execution_count(), turns, "{name}");

        // Injected events come from the orchestrator, not the scripted backend.
        let expected: Vec<_> = yaml
            .expected
            .events
            .into_iter()
            .map(|event| event.topic)
            .filter(|topic| !yaml.expected.injected_events.contains(topic))
            .collect();
        let topics: Vec<_> = backend
            .executions()
            .iter()
            .flat_map(|call| parser.parse(&call.response))
            .map(|event| event.topic.as_str().to_owned())
            .collect();
        assert_eq!(topics, expected, "{name}");
        assert_eq!(
            topics.last().is_some_and(|topic| topic == "LOOP_COMPLETE"),
            yaml.expected.completion,
            "{name}"
        );
    }
}
