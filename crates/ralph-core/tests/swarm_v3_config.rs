use ralph_core::{
    AggregateMode, ConfigError, EventLoop, IsolationMode, RalphConfig, TerminationReason,
    effective_worker_limit,
};

#[test]
fn test_swarm_caps_defaults_and_legacy_concurrency_compat() {
    // Legacy v2.x config with concurrency: 3 and no event_loop.swarm still validates cleanly.
    let legacy = r#"
hats:
  reviewer:
    name: Reviewer
    description: Parallel reviewer
    triggers: ["review.file"]
    publishes: ["review.done"]
    instructions: "Review."
    concurrency: 3
"#;
    let cfg = RalphConfig::parse_yaml(legacy).unwrap();
    assert_eq!(cfg.event_loop.swarm.max_parallel_workers, 2);
    assert!(!cfg.event_loop.swarm.max_parallel_workers_is_explicit());
    assert_eq!(cfg.event_loop.swarm.trail_ttl_secs, 600);
    assert!(!cfg.event_loop.swarm.allow_parallel_hats);
    assert_eq!(cfg.event_loop.swarm.effective_max_parallel_workers(3), 3);
    let warnings = cfg
        .validate()
        .expect("legacy concurrency: 3 must remain valid");
    assert!(
        !warnings.is_empty(),
        "should warn about isolation: auto on writer"
    );
}

#[test]
fn test_explicit_swarm_cap_enforced_against_concurrency_and_scale() {
    let bad_conc = r#"
event_loop:
  swarm:
    max_parallel_workers: 2
hats:
  worker:
    name: Worker
    description: Worker
    triggers: ["work.item"]
    publishes: ["work.done"]
    instructions: "Do work."
    concurrency: 3
    isolation: worktree
"#;
    let err = RalphConfig::parse_yaml(bad_conc)
        .unwrap()
        .validate()
        .unwrap_err();
    assert!(
        matches!(err, ConfigError::InvalidSwarmConfig { .. }),
        "{err:?}"
    );

    let bad_scale = r#"
event_loop:
  swarm:
    max_parallel_workers: 3
hats:
  worker:
    name: Worker
    description: Worker
    triggers: ["work.item"]
    publishes: ["work.done"]
    instructions: "Do work."
    concurrency: 2
    isolation: worktree
    scale:
      min: 2
      max: 1
"#;
    let err = RalphConfig::parse_yaml(bad_scale)
        .unwrap()
        .validate()
        .unwrap_err();
    assert!(
        matches!(err, ConfigError::InvalidSwarmConfig { .. }),
        "{err:?}"
    );
}

#[test]
fn test_tier3_adaptive_scale_thresholds() {
    let yaml = r#"
event_loop:
  swarm:
    max_parallel_workers: 3
hats:
  builder:
    name: Builder
    description: Adaptive builder
    triggers: ["plan.build"]
    publishes: ["verify.ready"]
    instructions: "Build."
    concurrency: 2
    isolation: worktree
    scale:
      min: 1
      max: 2
      recruit_on:
        pending_items: 2
        failures: 1
"#;
    let cfg = RalphConfig::parse_yaml(yaml).unwrap();
    cfg.validate().unwrap();
    let builder = &cfg.hats["builder"];
    assert_eq!(effective_worker_limit(builder, 1, 0, 3), 1);
    assert_eq!(effective_worker_limit(builder, 2, 0, 3), 2);
    assert_eq!(effective_worker_limit(builder, 1, 1, 3), 2);
    assert_eq!(effective_worker_limit(builder, 5, 2, 1), 1);
}

#[test]
fn test_all_aggregate_modes_parse_and_validate() {
    let yaml = r#"
hats:
  a1:
    name: A1
    description: Wait for all
    triggers: ["t.1"]
    publishes: ["o.1"]
    aggregate: { mode: wait_for_all, timeout: 120 }
  a2:
    name: A2
    description: Quorum
    triggers: ["t.2"]
    publishes: ["o.2"]
    aggregate: { mode: quorum, min: 2, timeout: 120 }
  a3:
    name: A3
    description: First verified
    triggers: ["t.3"]
    publishes: ["o.3"]
    aggregate: { mode: first_verified, gate: ["ralph", "factory", "verify"], timeout: 120 }
  a4:
    name: A4
    description: Veto on fail
    triggers: ["t.4"]
    publishes: ["o.4"]
    aggregate: { mode: veto_on_fail, cancel_remaining: false, timeout: 120 }
"#;
    let cfg = RalphConfig::parse_yaml(yaml).unwrap();
    cfg.validate().unwrap();
    assert!(matches!(
        cfg.hats["a1"].aggregate.as_ref().unwrap().mode,
        AggregateMode::WaitForAll
    ));
    assert!(matches!(
        cfg.hats["a2"].aggregate.as_ref().unwrap().mode,
        AggregateMode::Quorum {
            min: 2,
            cancel_remaining: true
        }
    ));
    assert!(matches!(
        &cfg.hats["a3"].aggregate.as_ref().unwrap().mode,
        AggregateMode::FirstVerified { gate, cancel_remaining: true } if gate == &["ralph", "factory", "verify"]
    ));
    assert!(matches!(
        cfg.hats["a4"].aggregate.as_ref().unwrap().mode,
        AggregateMode::VetoOnFail {
            cancel_remaining: false
        }
    ));

    let empty_gate = r#"
hats:
  a:
    name: A
    description: Bad gate
    triggers: ["t.1"]
    publishes: ["o.1"]
    aggregate: { mode: first_verified, gate: [], timeout: 60 }
"#;
    assert!(matches!(
        RalphConfig::parse_yaml(empty_gate)
            .unwrap()
            .validate()
            .unwrap_err(),
        ConfigError::InvalidSwarmConfig { .. }
    ));
}

#[test]
fn test_read_only_concurrent_writer_rejected() {
    let yaml = r#"
hats:
  writer:
    name: Writer
    description: Unsafe read_only concurrent writer
    triggers: ["work.item"]
    publishes: ["work.done"]
    instructions: "Write files."
    concurrency: 2
    isolation: read_only
"#;
    assert!(matches!(
        RalphConfig::parse_yaml(yaml)
            .unwrap()
            .validate()
            .unwrap_err(),
        ConfigError::ReadOnlyConcurrentWriter { .. }
    ));
}

#[test]
fn test_allow_parallel_hats_overlap_safety_and_barrier_batch() {
    let unsafe_yaml = r#"
event_loop:
  swarm:
    allow_parallel_hats: true
hats:
  w1:
    name: Writer 1
    description: Shared writer 1
    triggers: ["go"]
    publishes: ["done.1"]
    instructions: "Write."
  w2:
    name: Writer 2
    description: Shared writer 2
    triggers: ["go"]
    publishes: ["done.2"]
    instructions: "Write."
"#;
    assert!(matches!(
        RalphConfig::parse_yaml(unsafe_yaml)
            .unwrap()
            .validate()
            .unwrap_err(),
        ConfigError::UnsafeParallelHatOverlap { .. }
    ));

    let safe_yaml = r#"
event_loop:
  starting_event: upgrade.passed
  swarm:
    max_parallel_workers: 2
    allow_parallel_hats: true
hats:
  build_planner:
    name: Planner
    description: Read-only planner
    triggers: ["upgrade.passed"]
    publishes: ["plan.build"]
    isolation: read_only
    disallowed_tools: [Edit, Write]
    instructions: "Plan."
  invariant_author:
    name: Invariant Author
    description: Single writer
    triggers: ["upgrade.passed"]
    publishes: ["invariants.written"]
    instructions: "Write invariants."
  red_gate:
    name: Red Gate
    description: Locks invariants
    triggers: ["invariants.written"]
    publishes: ["invariants.locked"]
    run: ["true"]
  builder:
    name: Builder
    description: Waits for invariants.locked before consuming plan.build
    triggers: ["plan.build", "invariants.locked"]
    requires_seen: ["invariants.locked"]
    publishes: ["verify.ready"]
    instructions: "Build."
"#;
    let cfg = RalphConfig::parse_yaml(safe_yaml).unwrap();
    cfg.validate().unwrap();
    assert_eq!(
        cfg.hats["build_planner"].effective_isolation(),
        IsolationMode::ReadOnly
    );

    let mut event_loop = EventLoop::new(cfg);
    event_loop.initialize("prompt");
    let batch = event_loop
        .take_parallel_hat_batch()
        .expect("should dispatch build_planner and invariant_author together");
    let ids: Vec<&str> = batch.iter().map(|d| d.hat_id.as_str()).collect();
    assert_eq!(ids, vec!["build_planner", "invariant_author"]);

    // Verify requires_seen barrier keeps plan.build parked until invariants.locked arrives.
    event_loop.publish_system_event("plan.build", "my plan");
    event_loop.publish_system_event("invariants.written", "inv");
    assert_eq!(event_loop.next_hat().map(|h| h.as_str()), Some("ralph"));
    assert_eq!(event_loop.get_active_hat_id().as_str(), "red_gate");

    event_loop.publish_system_event("invariants.locked", "locked");
    let prompt = event_loop
        .build_prompt(&ralph_proto::HatId::new("ralph"))
        .expect("builder should now be unblocked");
    assert!(
        prompt.contains("my plan"),
        "parked plan.build must reach builder"
    );
    assert!(
        prompt.contains("locked"),
        "invariants.locked must reach builder"
    );
}

#[test]
fn test_global_max_tokens_terminates_cleanly() {
    let yaml = r#"
event_loop:
  swarm:
    max_tokens: 100
hats:
  worker:
    name: Worker
    description: Worker
    triggers: ["go"]
    publishes: ["done"]
    instructions: "Work."
"#;
    let cfg = RalphConfig::parse_yaml(yaml).unwrap();
    cfg.validate().unwrap();
    let mut event_loop = EventLoop::new(cfg);
    event_loop.record_tokens(&ralph_proto::HatId::new("worker"), 99);
    assert_eq!(event_loop.check_termination(), None);
    event_loop.record_tokens(&ralph_proto::HatId::new("worker"), 1);
    assert_eq!(
        event_loop.check_termination(),
        Some(TerminationReason::MaxTokens)
    );
}
