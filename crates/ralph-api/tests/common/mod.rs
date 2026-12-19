//! A fresh loopback API and temporary workspace for each RPC integration test.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;
use futures::StreamExt;
use ralph_api::{ApiConfig, RpcRuntime, serve_with_listener};
use reqwest::Client;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

pub type WsStream = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

pub struct TestServer {
    base_url: String,
    client: Client,
    shutdown: oneshot::Sender<()>,
    join: tokio::task::JoinHandle<Result<()>>,
    pub runtime: RpcRuntime,
    workspace: TempDir,
}

impl TestServer {
    pub async fn start(mut config: ApiConfig) -> Self {
        let workspace = tempfile::tempdir().expect("workspace tempdir should be created");
        config.workspace_root = workspace.path().to_path_buf();

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener should bind");
        let local_addr = listener
            .local_addr()
            .expect("listener local addr should exist");
        let runtime = RpcRuntime::new(config).expect("runtime should initialize");
        let runtime_handle = runtime.clone();
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

        let join = tokio::spawn(async move {
            serve_with_listener(listener, runtime, async move {
                let _ = shutdown_rx.await;
            })
            .await
        });

        Self {
            base_url: format!("http://{local_addr}"),
            client: Client::new(),
            shutdown: shutdown_tx,
            join,
            runtime: runtime_handle,
            workspace,
        }
    }

    pub async fn stop(self) {
        let _ = self.shutdown.send(());
        let result = self.join.await.expect("server task should join");
        result.expect("server should shutdown cleanly");
    }

    pub fn workspace_path(&self) -> &Path {
        self.workspace.path()
    }

    pub fn path(&self, relative: &str) -> PathBuf {
        self.workspace_path().join(relative)
    }

    pub async fn post_rpc(&self, body: &Value) -> Result<(u16, Value)> {
        self.post_rpc_with_token(body, None).await
    }

    pub async fn post_rpc_with_token(
        &self,
        body: &Value,
        token: Option<&str>,
    ) -> Result<(u16, Value)> {
        let mut request = self
            .client
            .post(format!("{}/rpc/v1", self.base_url))
            .header("content-type", "application/json")
            .json(body);

        if let Some(token) = token {
            request = request.bearer_auth(token);
        }

        let response = request.send().await?;

        let status = response.status().as_u16();
        let payload = response.json::<Value>().await?;
        Ok((status, payload))
    }

    pub async fn open_stream(&self, subscription_id: &str) -> Result<WsStream> {
        self.open_stream_with_token(subscription_id, None).await
    }

    pub async fn open_stream_with_token(
        &self,
        subscription_id: &str,
        token: Option<&str>,
    ) -> Result<WsStream> {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;

        let url = format!(
            "{}/rpc/v1/stream?subscriptionId={subscription_id}",
            self.base_url.replacen("http://", "ws://", 1)
        );

        let mut request = url.into_client_request()?;
        if let Some(token) = token {
            let header_value = format!("Bearer {token}");
            request.headers_mut().insert(
                "Authorization",
                header_value.parse().expect("valid auth header"),
            );
        }

        let (stream, _) = connect_async(request).await?;
        Ok(stream)
    }
}

pub fn rpc_request(id: &str, method: &str, params: Value, idempotency_key: Option<&str>) -> Value {
    let mut request = json!({
        "apiVersion": "v1",
        "id": id,
        "method": method,
        "params": params,
    });

    if let Some(idempotency_key) = idempotency_key {
        request["meta"] = json!({
            "idempotencyKey": idempotency_key,
        });
    }

    request
}

async fn recv_event(stream: &mut WsStream, closed: &str) -> Value {
    loop {
        let message = timeout(Duration::from_secs(4), stream.next())
            .await
            .expect("timed out waiting for websocket message")
            .expect(closed)
            .expect("websocket message should be ok");

        if let Message::Text(text) = message {
            return serde_json::from_str(&text).expect("websocket event should be valid json");
        }
    }
}

pub async fn recv_topic_event(stream: &mut WsStream, topic: &str) -> Value {
    loop {
        let payload = recv_event(stream, "websocket closed before receiving expected topic").await;
        if payload["topic"] == topic {
            return payload;
        }
    }
}

pub async fn recv_mixed_events(stream: &mut WsStream, required: usize) -> Vec<Value> {
    let mut events = Vec::new();
    while events.len() < required {
        events.push(recv_event(stream, "websocket closed before receiving required events").await);
    }
    events
}
