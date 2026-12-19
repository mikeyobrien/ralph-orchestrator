pub mod common;

use anyhow::Result;
use common::{TestServer, recv_mixed_events, recv_topic_event, rpc_request};
use futures::StreamExt;
use ralph_api::ApiConfig;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;

#[tokio::test]
async fn cold_subscribe_delivers_live_filtered_events() -> Result<()> {
    let server = TestServer::start(ApiConfig::default()).await;

    let task_id = "task-stream-cold-1";
    let subscribe = rpc_request(
        "req-stream-subscribe-cold-1",
        "stream.subscribe",
        json!({
            "topics": ["task.status.changed"],
            "filters": { "resourceIds": [task_id] }
        }),
        None,
    );
    let (status, subscribe_payload) = server.post_rpc(&subscribe).await?;
    assert_eq!(status, 200);

    let subscription_id = subscribe_payload["result"]["subscriptionId"]
        .as_str()
        .expect("subscription id should be present")
        .to_string();

    let mut stream = server.open_stream(&subscription_id).await?;

    let create = rpc_request(
        "req-stream-task-create-1",
        "task.create",
        json!({
            "id": task_id,
            "title": "Streaming task",
            "autoExecute": false
        }),
        Some("idem-stream-task-create-1"),
    );
    let (status, _) = server.post_rpc(&create).await?;
    assert_eq!(status, 200);

    let event = recv_topic_event(&mut stream, "task.status.changed").await;
    assert_eq!(event["resource"]["id"], task_id);
    assert_eq!(event["resource"]["type"], "task");
    assert_eq!(event["payload"]["to"], "open");
    assert_eq!(event["replay"]["mode"], "live");

    stream.close(None).await?;
    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn resume_with_cursor_replays_ordered_without_duplicates() -> Result<()> {
    let server = TestServer::start(ApiConfig::default()).await;

    let task_id = "task-stream-resume-1";
    let subscribe_live = rpc_request(
        "req-stream-subscribe-live-1",
        "stream.subscribe",
        json!({
            "topics": ["task.status.changed"],
            "filters": { "resourceIds": [task_id] }
        }),
        None,
    );
    let (_, live_subscribe_payload) = server.post_rpc(&subscribe_live).await?;
    let live_subscription_id = live_subscribe_payload["result"]["subscriptionId"]
        .as_str()
        .expect("subscription id should be present")
        .to_string();

    let mut live_stream = server.open_stream(&live_subscription_id).await?;

    let create = rpc_request(
        "req-stream-resume-create-1",
        "task.create",
        json!({
            "id": task_id,
            "title": "Resume task",
            "autoExecute": false
        }),
        Some("idem-stream-resume-create-1"),
    );
    let (status, _) = server.post_rpc(&create).await?;
    assert_eq!(status, 200);

    let first_event = recv_topic_event(&mut live_stream, "task.status.changed").await;
    let first_cursor = first_event["cursor"]
        .as_str()
        .expect("cursor should be present")
        .to_string();

    live_stream.close(None).await?;

    let update = rpc_request(
        "req-stream-resume-update-1",
        "task.update",
        json!({ "id": task_id, "status": "running" }),
        Some("idem-stream-resume-update-1"),
    );
    let (status, _) = server.post_rpc(&update).await?;
    assert_eq!(status, 200);

    let close = rpc_request(
        "req-stream-resume-close-1",
        "task.close",
        json!({ "id": task_id }),
        Some("idem-stream-resume-close-1"),
    );
    let (status, _) = server.post_rpc(&close).await?;
    assert_eq!(status, 200);

    let subscribe_resume = rpc_request(
        "req-stream-subscribe-resume-1",
        "stream.subscribe",
        json!({
            "topics": ["task.status.changed"],
            "cursor": first_cursor,
            "replayLimit": 10,
            "filters": { "resourceIds": [task_id] }
        }),
        None,
    );
    let (_, resume_subscribe_payload) = server.post_rpc(&subscribe_resume).await?;
    let resume_subscription_id = resume_subscribe_payload["result"]["subscriptionId"]
        .as_str()
        .expect("subscription id should be present")
        .to_string();

    let mut resume_stream = server.open_stream(&resume_subscription_id).await?;
    let replay_events = [
        recv_topic_event(&mut resume_stream, "task.status.changed").await,
        recv_topic_event(&mut resume_stream, "task.status.changed").await,
    ];

    let first_sequence = replay_events[0]["sequence"]
        .as_u64()
        .expect("sequence should be present");
    let second_sequence = replay_events[1]["sequence"]
        .as_u64()
        .expect("sequence should be present");

    assert!(second_sequence > first_sequence);
    assert!(
        replay_events
            .iter()
            .all(|event| event["replay"]["mode"] == "resume")
    );
    assert!(
        replay_events
            .iter()
            .all(|event| event["cursor"] != first_event["cursor"])
    );

    resume_stream.close(None).await?;
    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn replay_overflow_emits_backpressure_error_and_bounds_batch() -> Result<()> {
    let server = TestServer::start(ApiConfig::default()).await;

    let task_id = "task-stream-overflow-1";

    let subscribe_live = rpc_request(
        "req-stream-overflow-live-1",
        "stream.subscribe",
        json!({
            "topics": ["task.status.changed"],
            "filters": { "resourceIds": [task_id] }
        }),
        None,
    );
    let (_, live_subscribe_payload) = server.post_rpc(&subscribe_live).await?;
    let live_subscription_id = live_subscribe_payload["result"]["subscriptionId"]
        .as_str()
        .expect("subscription id should be present")
        .to_string();

    let mut live_stream = server.open_stream(&live_subscription_id).await?;

    let create = rpc_request(
        "req-stream-overflow-create-1",
        "task.create",
        json!({
            "id": task_id,
            "title": "Overflow task",
            "autoExecute": false
        }),
        Some("idem-stream-overflow-create-1"),
    );
    let (status, _) = server.post_rpc(&create).await?;
    assert_eq!(status, 200);

    let first_event = recv_topic_event(&mut live_stream, "task.status.changed").await;
    let first_cursor = first_event["cursor"]
        .as_str()
        .expect("cursor should be present")
        .to_string();
    live_stream.close(None).await?;

    for index in 0..8 {
        let request_id = format!("req-stream-overflow-update-{index}");
        let idempotency_key = format!("idem-stream-overflow-update-{index}");
        let update = rpc_request(
            &request_id,
            "task.update",
            json!({ "id": task_id, "status": format!("state-{index}") }),
            Some(&idempotency_key),
        );
        let (status, _) = server.post_rpc(&update).await?;
        assert_eq!(status, 200);
    }

    let subscribe_resume = rpc_request(
        "req-stream-overflow-resume-1",
        "stream.subscribe",
        json!({
            "topics": ["task.status.changed"],
            "cursor": first_cursor,
            "replayLimit": 3,
            "filters": { "resourceIds": [task_id] }
        }),
        None,
    );
    let (_, resume_subscribe_payload) = server.post_rpc(&subscribe_resume).await?;
    let resume_subscription_id = resume_subscribe_payload["result"]["subscriptionId"]
        .as_str()
        .expect("subscription id should be present")
        .to_string();

    let mut replay_stream = server.open_stream(&resume_subscription_id).await?;
    let events = recv_mixed_events(&mut replay_stream, 4).await;

    let error_event = events
        .iter()
        .find(|event| event["topic"] == "error.raised")
        .expect("expected overflow error event");
    assert_eq!(error_event["payload"]["code"], "BACKPRESSURE_DROPPED");

    let replay_count = events
        .iter()
        .filter(|event| event["topic"] == "task.status.changed")
        .count();
    assert_eq!(replay_count, 3);

    replay_stream.close(None).await?;
    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn reconnect_with_ack_cursor_replays_only_new_events() -> Result<()> {
    let server = TestServer::start(ApiConfig::default()).await;

    let task_id = "task-stream-reconnect-1";
    let subscribe = rpc_request(
        "req-stream-reconnect-subscribe-1",
        "stream.subscribe",
        json!({
            "topics": ["task.status.changed"],
            "filters": { "resourceIds": [task_id] }
        }),
        None,
    );
    let (_, subscribe_payload) = server.post_rpc(&subscribe).await?;
    let subscription_id = subscribe_payload["result"]["subscriptionId"]
        .as_str()
        .expect("subscription id should be present")
        .to_string();

    let mut first_stream = server.open_stream(&subscription_id).await?;

    let create = rpc_request(
        "req-stream-reconnect-create-1",
        "task.create",
        json!({
            "id": task_id,
            "title": "Reconnect task",
            "autoExecute": false
        }),
        Some("idem-stream-reconnect-create-1"),
    );
    let (status, _) = server.post_rpc(&create).await?;
    assert_eq!(status, 200);

    let first_event = recv_topic_event(&mut first_stream, "task.status.changed").await;
    let first_cursor = first_event["cursor"]
        .as_str()
        .expect("cursor should be present")
        .to_string();

    let ack = rpc_request(
        "req-stream-reconnect-ack-1",
        "stream.ack",
        json!({
            "subscriptionId": subscription_id,
            "cursor": first_cursor
        }),
        None,
    );
    let (status, ack_payload) = server.post_rpc(&ack).await?;
    assert_eq!(status, 200);
    assert_eq!(ack_payload["result"]["success"], true);

    first_stream.close(None).await?;

    let update = rpc_request(
        "req-stream-reconnect-update-1",
        "task.update",
        json!({ "id": task_id, "status": "running" }),
        Some("idem-stream-reconnect-update-1"),
    );
    let (status, _) = server.post_rpc(&update).await?;
    assert_eq!(status, 200);

    let close = rpc_request(
        "req-stream-reconnect-close-1",
        "task.close",
        json!({ "id": task_id }),
        Some("idem-stream-reconnect-close-1"),
    );
    let (status, _) = server.post_rpc(&close).await?;
    assert_eq!(status, 200);

    let mut reconnect_stream = server.open_stream(&subscription_id).await?;
    let replay_events = [
        recv_topic_event(&mut reconnect_stream, "task.status.changed").await,
        recv_topic_event(&mut reconnect_stream, "task.status.changed").await,
    ];

    let first_sequence = first_event["sequence"]
        .as_u64()
        .expect("sequence should exist");
    assert!(replay_events.iter().all(|event| {
        event["sequence"]
            .as_u64()
            .is_some_and(|sequence| sequence > first_sequence)
    }));
    assert!(
        replay_events
            .iter()
            .all(|event| event["cursor"] != first_event["cursor"])
    );

    reconnect_stream.close(None).await?;
    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn token_mode_stream_requires_matching_ws_principal() -> Result<()> {
    let mut config = ApiConfig::default();
    config.auth_mode = ralph_api::AuthMode::Token;
    config.token = Some("super-secret-token".to_string());

    let server = TestServer::start(config).await;

    let subscribe = rpc_request(
        "req-stream-token-subscribe-1",
        "stream.subscribe",
        json!({
            "topics": ["task.status.changed"],
            "filters": { "resourceIds": ["task-token-1"] }
        }),
        None,
    );

    let (status, subscribe_payload) = server
        .post_rpc_with_token(&subscribe, Some("super-secret-token"))
        .await?;
    assert_eq!(status, 200);

    let subscription_id = subscribe_payload["result"]["subscriptionId"]
        .as_str()
        .expect("subscription id should be present")
        .to_string();

    let no_token_result = server.open_stream_with_token(&subscription_id, None).await;
    assert!(no_token_result.is_err());

    let wrong_token_result = server
        .open_stream_with_token(&subscription_id, Some("wrong-token"))
        .await;
    assert!(wrong_token_result.is_err());

    let mut stream = server
        .open_stream_with_token(&subscription_id, Some("super-secret-token"))
        .await?;
    stream.close(None).await?;

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn unsubscribe_removes_subscription() -> Result<()> {
    let server = TestServer::start(ApiConfig::default()).await;

    let subscribe = rpc_request(
        "req-stream-unsubscribe-sub",
        "stream.subscribe",
        json!({
            "topics": ["task.status.changed"],
            "filters": { "resourceIds": ["task-unsub-1"] }
        }),
        None,
    );
    let (status, subscribe_payload) = server.post_rpc(&subscribe).await?;
    assert_eq!(status, 200);

    let subscription_id = subscribe_payload["result"]["subscriptionId"]
        .as_str()
        .expect("subscription id should be present")
        .to_string();

    let mut stream = server.open_stream(&subscription_id).await?;

    // Create task
    let create = rpc_request(
        "req-stream-unsubscribe-create",
        "task.create",
        json!({ "id": "task-unsub-1", "title": "Unsub Task", "status": "open", "priority": 1, "autoExecute": false }),
        Some("idem-unsub-create"),
    );
    let (status, _) = server.post_rpc(&create).await?;
    assert_eq!(status, 200);

    // Verify event received
    let event = recv_topic_event(&mut stream, "task.status.changed").await;
    assert_eq!(event["resource"]["id"], "task-unsub-1");

    // Unsubscribe
    let unsubscribe = rpc_request(
        "req-stream-unsubscribe-call",
        "stream.unsubscribe",
        json!({ "subscriptionId": subscription_id }),
        Some("idem-unsub-call"),
    );
    let (status, payload) = server.post_rpc(&unsubscribe).await?;
    assert!(status == 200, "unsubscribe failed: {:?}", payload);
    assert_eq!(status, 200);
    assert_eq!(payload["result"]["success"], true);

    // Update task
    let update = rpc_request(
        "req-stream-unsubscribe-update",
        "task.update",
        json!({ "id": "task-unsub-1", "status": "running" }),
        Some("idem-unsub-update"),
    );
    let (status, _) = server.post_rpc(&update).await?;
    assert_eq!(status, 200);

    // Verify no further event is received
    let next_msg = timeout(Duration::from_millis(500), stream.next()).await;
    match next_msg {
        Err(_) => {}   // Timeout, meaning no event
        Ok(None) => {} // Closed
        Ok(Some(Ok(msg))) => {
            if !msg.is_close() {
                if let Message::Text(text) = &msg {
                    let payload: Value = serde_json::from_str(text).unwrap();
                    if payload["topic"] == "stream.keepalive" {
                        // Keepalives are expected, but we shouldn't get the task.status.changed
                    } else {
                        panic!("Received unexpected message after unsubscribe: {:?}", msg);
                    }
                } else {
                    panic!("Received unexpected message after unsubscribe: {:?}", msg);
                }
            }
        }
        Ok(Some(Err(_))) => {} // Error, probably closed
    }

    server.stop().await;
    Ok(())
}
