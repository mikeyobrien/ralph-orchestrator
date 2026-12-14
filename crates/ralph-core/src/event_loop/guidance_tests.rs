use super::*;
use std::io::Write;

fn emit(path: &Path, topic: &str, payload: &str) {
    let mut journal = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    writeln!(journal, "{}", serde_json::json!({"topic": topic, "payload": payload, "ts": chrono::Utc::now().to_rfc3339()})).unwrap();
}

fn configured_loop(root: &Path, multi_hat: bool) -> EventLoop {
    let mut config: RalphConfig = if multi_hat {
        serde_yaml::from_str("hats:\n  builder:\n    name: Builder\n    description: Build\n    triggers: [work.next]\n    publishes: [work.done]\n").unwrap()
    } else {
        RalphConfig::default()
    };
    config.core.workspace_root = root.to_path_buf();
    let ctx = crate::LoopContext::primary(root.to_path_buf());
    ctx.ensure_directories().unwrap();
    let mut event_loop = EventLoop::with_context(config, ctx);
    event_loop.initialize("Finish the existing implementation");
    event_loop
}

#[test]
fn acknowledged_guidance_returns_to_work_without_an_acknowledgment_cycle() {
    for multi_hat in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let mut event_loop = configured_loop(root.path(), multi_hat);
        let journal = event_loop.event_reader.path().to_path_buf();
        let ralph = HatId::new("ralph");
        emit(&journal, "human.guidance", "Keep questions concise");
        event_loop.process_events_from_jsonl().unwrap();
        let first = event_loop.build_prompt(&ralph).unwrap();
        assert!(first.contains("## ROBOT GUIDANCE"));
        assert!(first.contains("human.guidance.ack"));
        emit(&journal, "human.guidance.ack", "Applied concise questions");
        event_loop.process_events_from_jsonl().unwrap();
        assert!(event_loop.state.unacknowledged_guidance.is_empty());
        let next_hat = event_loop
            .next_hat()
            .cloned()
            .expect("unfinished work must resume");
        let resumed = event_loop.build_prompt(&next_hat).unwrap();
        assert!(resumed.contains("Finish the existing implementation"));
        assert!(
            !resumed.contains("## ROBOT GUIDANCE"),
            "acknowledged guidance must not demand another acknowledgment"
        );
        assert!(
            !resumed.contains("Event: human.guidance.ack"),
            "acknowledgment is not a new human request"
        );
        // A downstream event must still dispatch after the control handoff.
        emit(&journal, "work.next", "Continue the implementation");
        event_loop.process_events_from_jsonl().unwrap();
        let work = event_loop.build_prompt(&ralph).unwrap();
        assert!(work.contains("Continue the implementation"));
        assert!(!work.contains("## ROBOT GUIDANCE"));
        emit(&journal, "human.guidance.ack", "Duplicate acknowledgment");
        let duplicate = event_loop.process_events_from_jsonl().unwrap();
        assert!(
            !duplicate.had_events,
            "duplicate acknowledgments must not dispatch more work"
        );
        assert!(!event_loop.has_pending_events());
        // Later guidance still requires acknowledgment before completion.
        emit(&journal, "human.guidance", "Preserve the existing API");
        event_loop.process_events_from_jsonl().unwrap();
        let later = event_loop.build_prompt(&ralph).unwrap();
        assert!(later.contains("## ROBOT GUIDANCE"));
        assert!(later.contains("Preserve the existing API"));
        emit(&journal, "LOOP_COMPLETE", "done");
        event_loop.process_events_from_jsonl().unwrap();
        assert_eq!(event_loop.check_completion_event(), None);
    }
}

#[test]
fn acknowledgment_preserves_downstream_work_and_same_batch_new_guidance() {
    let root = tempfile::tempdir().unwrap();
    let mut event_loop = configured_loop(root.path(), true);
    let journal = event_loop.event_reader.path().to_path_buf();
    let ralph = HatId::new("ralph");
    let _ = event_loop.build_prompt(&ralph);
    emit(&journal, "human.guidance", "First direction");
    emit(&journal, "human.guidance.ack", "First direction applied");
    emit(
        &journal,
        "human.guidance",
        "New direction after acknowledgment",
    );
    emit(&journal, "work.next", "Ready implementation task");
    event_loop.process_events_from_jsonl().unwrap();
    let prompt = event_loop.build_prompt(&ralph).unwrap();
    assert!(prompt.contains("Ready implementation task"));
    assert!(prompt.contains("New direction after acknowledgment"));
    assert!(
        !prompt
            .split("## ROBOT GUIDANCE")
            .nth(1)
            .unwrap()
            .contains("First direction\n")
    );
    assert!(!prompt.contains("Event: human.guidance.ack"));
    assert_eq!(
        event_loop.state.unacknowledged_guidance,
        vec!["New direction after acknowledgment"]
    );
    let durable = std::fs::read_to_string(root.path().join(".ralph/agent/scratchpad.md")).unwrap();
    assert!(durable.contains("First direction"));
}

struct GuidanceDuringWait;

impl ralph_proto::RobotService for GuidanceDuringWait {
    fn send_question(&self, _: &str) -> anyhow::Result<i32> {
        Ok(1)
    }
    fn wait_for_response(&self, journal: &Path) -> anyhow::Result<Option<String>> {
        emit(journal, "human.guidance", "Guidance before acknowledgment");
        emit(journal, "human.guidance.ack", "Applied during wait");
        emit(journal, "human.guidance", "New guidance during wait");
        Ok(Some("Proceed with the existing task".into()))
    }
    fn send_checkin(
        &self,
        _: u32,
        _: Duration,
        _: Option<&ralph_proto::CheckinContext>,
    ) -> anyhow::Result<i32> {
        Ok(0)
    }
    fn timeout_secs(&self) -> u64 {
        1
    }
    fn shutdown_flag(&self) -> Arc<AtomicBool> {
        Arc::new(AtomicBool::new(false))
    }
    fn stop(self: Box<Self>) {}
}

#[test]
fn guidance_acknowledged_during_robot_wait_does_not_reactivate_older_guidance() {
    let root = tempfile::tempdir().unwrap();
    let mut event_loop = configured_loop(root.path(), false);
    let journal = event_loop.event_reader.path().to_path_buf();
    let ralph = HatId::new("ralph");
    let _ = event_loop.build_prompt(&ralph);
    event_loop.set_robot_service(Box::new(GuidanceDuringWait));
    emit(&journal, "human.interact", "Should I continue?");
    event_loop.process_events_from_jsonl().unwrap();
    let prompt = event_loop.build_prompt(&ralph).unwrap();
    assert!(prompt.contains("Proceed with the existing task"));
    assert!(prompt.contains("New guidance during wait"));
    assert!(
        !prompt
            .split("## ROBOT GUIDANCE")
            .nth(1)
            .unwrap()
            .contains("Guidance before acknowledgment")
    );
    assert!(!prompt.contains("Event: human.guidance.ack"));
    assert_eq!(
        event_loop.state.unacknowledged_guidance,
        vec!["New guidance during wait"]
    );
    let durable = std::fs::read_to_string(root.path().join(".ralph/agent/scratchpad.md")).unwrap();
    assert!(durable.contains("Guidance before acknowledgment"));
    emit(&journal, "human.guidance.ack", "New guidance applied");
    event_loop.process_events_from_jsonl().unwrap();
    let resumed = event_loop.build_prompt(&ralph).unwrap();
    assert!(!resumed.contains("## ROBOT GUIDANCE"));
    assert!(!resumed.contains("Event: human.guidance.ack"));
    emit(&journal, "LOOP_COMPLETE", "Done after applying guidance");
    event_loop.process_events_from_jsonl().unwrap();
    assert_eq!(
        event_loop.check_completion_event(),
        Some(TerminationReason::CompletionPromise)
    );
}

#[test]
fn acknowledgment_retires_guidance_queued_by_an_earlier_journal_read() {
    for during_wait in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let mut event_loop = configured_loop(root.path(), true);
        let journal = event_loop.event_reader.path().to_path_buf();
        let ralph = HatId::new("ralph");
        let _ = event_loop.build_prompt(&ralph);
        emit(&journal, "human.guidance", "Queued before acknowledgment");
        event_loop.process_events_from_jsonl().unwrap();
        // Another read arrives before a prompt has consumed the guidance.
        emit(&journal, "human.response", "Preserve this unrelated reply");
        emit(&journal, "work.next", "Preserve this downstream work");
        if during_wait {
            event_loop.set_robot_service(Box::new(GuidanceDuringWait));
            emit(&journal, "human.interact", "Continue?");
        } else {
            emit(&journal, "human.guidance.ack", "Queued guidance applied");
        }
        event_loop.process_events_from_jsonl().unwrap();
        let prompt = event_loop.build_prompt(&ralph).unwrap();
        let active = prompt.split("## ROBOT GUIDANCE").nth(1).unwrap_or("");
        assert!(!active.contains("Queued before acknowledgment"));
        assert!(prompt.contains("Preserve this unrelated reply"));
        assert!(prompt.contains("Preserve this downstream work"));
        let durable =
            std::fs::read_to_string(root.path().join(".ralph/agent/scratchpad.md")).unwrap();
        assert!(durable.contains("Queued before acknowledgment"));
        if during_wait {
            assert_eq!(
                event_loop.state.unacknowledged_guidance,
                vec!["New guidance during wait"]
            );
        } else {
            assert!(!prompt.contains("## ROBOT GUIDANCE"));
            assert!(event_loop.state.unacknowledged_guidance.is_empty());
        }
    }
}
