pub mod common;

use anyhow::Result;
use common::TestServer;
use ralph_api::{ApiConfig, AuthMode};
use serde_json::json;

#[tokio::test]
async fn returns_invalid_params_for_schema_violations() -> Result<()> {
    let server = TestServer::start(ApiConfig::default()).await;

    let request = json!({
        "apiVersion": "v1",
        "id": "req-invalid-1",
        "method": "system.health",
        "params": {
            "unexpected": true
        }
    });

    let (status, payload) = server.post_rpc(&request).await?;

    assert_eq!(status, 400);
    assert_eq!(payload["error"]["code"], "INVALID_PARAMS");

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn returns_method_not_found_for_unknown_methods() -> Result<()> {
    let server = TestServer::start(ApiConfig::default()).await;

    let request = json!({
        "apiVersion": "v1",
        "id": "req-unknown-1",
        "method": "system.not_real",
        "params": {}
    });

    let (status, payload) = server.post_rpc(&request).await?;

    assert_eq!(status, 404);
    assert_eq!(payload["error"]["code"], "METHOD_NOT_FOUND");

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn rejects_requests_when_token_auth_is_enabled() -> Result<()> {
    let mut config = ApiConfig::default();
    config.auth_mode = AuthMode::Token;
    config.token = Some("super-secret-token".to_string());

    let server = TestServer::start(config).await;

    let request = json!({
        "apiVersion": "v1",
        "id": "req-auth-1",
        "method": "system.health",
        "params": {}
    });

    let (status, payload) = server.post_rpc(&request).await?;

    assert_eq!(status, 401);
    assert_eq!(payload["error"]["code"], "UNAUTHORIZED");

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn deduplicates_mutating_requests_by_idempotency_key() -> Result<()> {
    let server = TestServer::start(ApiConfig::default()).await;

    let first_request = json!({
        "apiVersion": "v1",
        "id": "req-idem-1",
        "method": "task.create",
        "params": {
            "id": "task-idem-1",
            "title": "bootstrap task"
        },
        "meta": {
            "idempotencyKey": "idem-12345678"
        }
    });

    let (first_status, first_payload) = server.post_rpc(&first_request).await?;
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    let (second_status, second_payload) = server.post_rpc(&first_request).await?;

    assert_eq!(first_status, 200);
    assert_eq!(second_status, first_status);
    assert_eq!(first_payload, second_payload);
    assert_eq!(first_payload["result"]["task"]["id"], "task-idem-1");

    let conflicting_request = json!({
        "apiVersion": "v1",
        "id": "req-idem-2",
        "method": "task.create",
        "params": {
            "id": "task-idem-1",
            "title": "different title"
        },
        "meta": {
            "idempotencyKey": "idem-12345678"
        }
    });

    let (conflict_status, conflict_payload) = server.post_rpc(&conflicting_request).await?;

    assert_eq!(conflict_status, 409);
    assert_eq!(conflict_payload["error"]["code"], "IDEMPOTENCY_CONFLICT");

    server.stop().await;
    Ok(())
}
