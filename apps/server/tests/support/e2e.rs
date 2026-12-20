//! Shared end-to-end fixture for full LocalService tests.
//!
//! The services started through this module always use the production settings
//! model path and a loopback fake Chat Completions upstream.

#![allow(dead_code)]

use axum::{Json, Router, routing::post};
use core_bootstrap::{AssemblyRequest, RunningCore, ShutdownReason, assemble};
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    time::timeout,
};

/// Test token used by the assembled host.
pub const TOKEN: &str = "full-e2e-test-token";
/// Provider id configured in `settings.json`.
pub const PROVIDER: &str = "fixture";
/// Model id configured in `settings.json`.
pub const MODEL: &str = "fixture-model";
/// Upper bound for most asynchronous waits.
pub const DEADLINE: Duration = Duration::from_secs(20);

/// Serializes tests that mutate process environment variables.
pub static SERIAL: Mutex<()> = Mutex::new(());

/// Loopback address for local test listeners.
pub fn loopback() -> SocketAddr {
    "127.0.0.1:0".parse().expect("valid loopback address")
}

/// Percent-encode a path or query value.
pub fn percent_encode(raw: &str) -> String {
    let mut out = String::new();
    for byte in raw.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// One fake model response represented as a Chat Completions SSE sequence.
pub enum FakeResponse {
    /// Assistant text followed by a stop finish reason.
    Text(String),
    /// One tool call followed by a tool_calls finish reason.
    ToolCall {
        /// Tool call identifier.
        id: String,
        /// Tool name.
        name: String,
        /// JSON-encoded tool arguments.
        arguments: String,
    },
}

impl FakeResponse {
    /// Render the response as Chat Completions SSE frames.
    pub fn sse(&self) -> String {
        match self {
            Self::Text(text) => {
                let chunk = json!({
                    "choices": [{
                        "index": 0,
                        "delta": {"role": "assistant", "content": text},
                        "finish_reason": null
                    }]
                });
                let finish = json!({
                    "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
                });
                format!("data: {chunk}\n\ndata: {finish}\n\ndata: [DONE]\n\n")
            }
            Self::ToolCall {
                id,
                name,
                arguments,
            } => {
                let chunk = json!({
                    "choices": [{
                        "index": 0,
                        "delta": {
                            "role": "assistant",
                            "tool_calls": [{
                                "index": 0,
                                "id": id,
                                "type": "function",
                                "function": {"name": name, "arguments": arguments}
                            }]
                        },
                        "finish_reason": null
                    }]
                });
                let finish = json!({
                    "choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}],
                    "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
                });
                format!("data: {chunk}\n\ndata: {finish}\n\ndata: [DONE]\n\n")
            }
        }
    }
}

/// Shared asynchronous request handler used by the fake model.
pub type AsyncModelHandler = Arc<
    dyn Fn(Value) -> std::pin::Pin<Box<dyn std::future::Future<Output = FakeResponse> + Send>>
        + Send
        + Sync,
>;

/// A local fake OpenAI Chat Completions upstream.
pub struct FakeModel {
    /// Listening address of the fake upstream.
    addr: SocketAddr,
    /// Requests accepted by the upstream.
    requests: Arc<Mutex<Vec<Value>>>,
}

impl FakeModel {
    /// Start the fake upstream using the given synchronous response callback.
    pub async fn start(handler: impl Fn(&Value) -> FakeResponse + Send + Sync + 'static) -> Self {
        Self::start_async(move |input| {
            let response = handler(&input);
            Box::pin(async move { response })
        })
        .await
    }

    /// Start the fake upstream using the given asynchronous response callback.
    pub async fn start_async(
        handler: impl Fn(
            Value,
        )
            -> std::pin::Pin<Box<dyn std::future::Future<Output = FakeResponse> + Send>>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        let listener = tokio::net::TcpListener::bind(loopback())
            .await
            .expect("bind fake model");
        let addr = listener.local_addr().expect("fake model address");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let sink = requests.clone();
        let handler: AsyncModelHandler = Arc::new(handler);
        let router = Router::new().route(
            "/v1/chat/completions",
            post(move |Json(input): Json<Value>| {
                let sink = sink.clone();
                let handler = handler.clone();
                async move {
                    sink.lock()
                        .expect("fake model request log")
                        .push(input.clone());
                    let response = handler(input).await;
                    axum::response::Response::builder()
                        .status(200)
                        .header("content-type", "text/event-stream")
                        .body(axum::body::Body::from(response.sse()))
                        .expect("fake model response")
                }
            }),
        );
        tokio::spawn(async move {
            axum::serve(listener, router)
                .await
                .expect("fake model server");
        });
        Self { addr, requests }
    }

    /// Address of the fake upstream.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Snapshot all requests seen by the fake upstream.
    pub fn requests(&self) -> Vec<Value> {
        self.requests
            .lock()
            .expect("fake model request log")
            .clone()
    }
}

/// A running full `LocalService` with its temporary state directory and fake model.
pub struct TestHost {
    /// Running assembled service. Dropping it requests shutdown.
    pub core: RunningCore,
    /// Listening address of the assembled host.
    pub addr: SocketAddr,
    /// Temporary data directory kept alive by the host.
    _data: tempfile::TempDir,
    /// Canonical workspace directory registered with the host.
    pub workspace: PathBuf,
    /// Workspace id returned by `POST /api/v1/workspaces`.
    _workspace_id: String,
    /// Workspace query value used by event and message endpoints.
    pub workspace_query: String,
    /// Authorization and JSON headers.
    pub auth: String,
    /// Fake model used by the settings model path.
    pub model: FakeModel,
}

/// Create a unique temporary directory under the workspace `target` directory.
///
/// The execution environment on some machines denies `std::env::temp_dir()` access;
/// keeping E2E state under the repository target directory avoids that host-level
/// restriction while preserving per-test isolation.
fn test_data_dir() -> tempfile::TempDir {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("target")
        .join("e2e-tmp");
    std::fs::create_dir_all(&root).expect("create e2e temp root");
    tempfile::Builder::new()
        .prefix("goal-runtime-")
        .tempdir_in(&root)
        .expect("create e2e temp directory")
}

impl TestHost {
    /// Start a full host with the settings model path and one registered workspace.
    pub async fn start(handler: impl Fn(&Value) -> FakeResponse + Send + Sync + 'static) -> Self {
        let model = FakeModel::start(handler).await;
        Self::start_with_model(model).await
    }

    /// Start a full host whose fake model responses may await test gates.
    pub async fn start_async(
        handler: impl Fn(
            Value,
        )
            -> std::pin::Pin<Box<dyn std::future::Future<Output = FakeResponse> + Send>>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        let model = FakeModel::start_async(handler).await;
        Self::start_with_model(model).await
    }

    /// Start a full host with a pre-created fake model and default data directory.
    pub async fn start_with_model(model: FakeModel) -> Self {
        Self::start_with_model_and_data(model, test_data_dir()).await
    }

    /// Start a full host with a pre-created fake model and explicit data directory.
    pub async fn start_with_model_and_data(model: FakeModel, data: tempfile::TempDir) -> Self {
        let data_path = data.path().canonicalize().expect("canonical data path");
        let workspace = data_path.join("workspace");
        std::fs::create_dir_all(&workspace).expect("workspace directory");
        let workspace = workspace.canonicalize().expect("canonical workspace path");
        let config_dir = data_path.join("config");
        std::fs::create_dir_all(&config_dir).expect("config directory");
        unsafe {
            std::env::set_var("CODEAGENT3_CONFIG_DIR", &config_dir);
        }
        unsafe {
            std::env::set_var("CODEAGENT_ALLOW_INSECURE_MODEL_HTTP", "1");
        }
        write_settings(&config_dir, model.addr());
        let core =
            assemble(AssemblyRequest::new(&data_path, loopback(), TOKEN).with_settings_models())
                .await
                .expect("assembled host");
        let addr = core.local_addr().expect("host address");
        let auth = format!("Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\n");
        let registered = request_json(
            addr,
            "POST",
            "/api/v1/workspaces",
            &auth,
            &json!({"cwd": workspace.to_string_lossy()}).to_string(),
            &[200],
        )
        .await;
        let workspace_id = registered["id"].as_str().expect("workspace id").to_owned();
        let workspace_query = percent_encode(workspace.to_string_lossy().as_ref());
        Self {
            core,
            addr,
            _data: data,
            workspace,
            _workspace_id: workspace_id,
            workspace_query,
            auth,
            model,
        }
    }

    /// Create a session through the public V2 HTTP endpoint.
    pub async fn create_session(
        &self,
        session_id: &str,
        permission_mode: &str,
        model: Option<(&str, &str)>,
    ) -> Value {
        let mut body = json!({
            "sessionId": session_id,
            "permission_mode": permission_mode,
        });
        if let Some((provider, id)) = model {
            body["model"] = json!({"providerID": provider, "id": id});
        }
        let path = format!("/api/v2/session?directory={}", self.workspace_query);
        request_json(
            self.addr,
            "POST",
            &path,
            &self.auth,
            &body.to_string(),
            &[200],
        )
        .await
    }

    /// Open the workspace-scoped V2 event stream.
    pub async fn open_events(&self) -> SseClient {
        SseClient::open(
            self.addr,
            TOKEN,
            &format!("/api/v2/event?workspace={}", self.workspace_query),
        )
        .await
    }

    /// Read session message history through the public V2 endpoint.
    pub async fn messages(&self, session_id: &str) -> Value {
        let path = format!(
            "/api/v2/session/{session_id}/message?directory={}",
            self.workspace_query
        );
        request_json(self.addr, "GET", &path, &self.auth, "", &[200]).await
    }

    /// Submit one prompt to the runtime.
    pub async fn prompt_async(
        &self,
        session_id: &str,
        text: &str,
        model: Option<(&str, &str)>,
    ) -> Value {
        self.prompt_async_with(session_id, text, model, None, None)
            .await
    }

    /// Submit one prompt with optional queueing and input type fields.
    ///
    /// Ordinary prompts enter the unified runtime queue and may be injected as steer input
    /// into the current Run. To schedule a follow-up Run after the active Run finishes, pass
    /// `queued = Some(true)` together with `input_type = Some("command")`.
    pub async fn prompt_async_with(
        &self,
        session_id: &str,
        text: &str,
        model: Option<(&str, &str)>,
        queued: Option<bool>,
        input_type: Option<&str>,
    ) -> Value {
        let mut body = json!({
            "parts": [{"type": "text", "text": text}],
        });
        if let Some(queued) = queued {
            body["queued"] = json!(queued);
        }
        if let Some(input_type) = input_type {
            body["input_type"] = json!(input_type);
        }
        if let Some((provider, id)) = model {
            body["model"] = json!({"providerID": provider, "modelID": id});
        }
        let path = format!("/api/v2/session/{session_id}/prompt_async");
        request_json(
            self.addr,
            "POST",
            &path,
            &self.auth,
            &body.to_string(),
            &[200, 202],
        )
        .await
    }

    /// Abort the active Run of a session.
    pub async fn abort(&self, session_id: &str) -> Value {
        let path = format!("/api/v2/session/{session_id}/abort");
        request_json(self.addr, "POST", &path, &self.auth, "", &[200]).await
    }

    /// Call the public Goal action endpoint.
    pub async fn goal_action(&self, session_id: &str, body: Value) -> Value {
        let path = format!("/api/v2/session/{session_id}/goal");
        request_json(
            self.addr,
            "POST",
            &path,
            &self.auth,
            &body.to_string(),
            &[200],
        )
        .await
    }

    /// Shut down the assembled host and wait for its driver to finish.
    pub async fn shutdown(self) {
        self.core
            .shutdown(ShutdownReason::Requested)
            .await
            .expect("host shutdown");
    }
}

/// One parsed SSE frame from the host event stream.
#[derive(Clone, Debug)]
pub struct SseFrame {
    /// Event name from the `event:` line.
    pub event: String,
    /// JSON payload from the `data:` line.
    pub body: Value,
}

/// A minimal chunked HTTP/1.1 SSE client.
pub struct SseClient {
    /// Buffered TCP reader.
    reader: BufReader<TcpStream>,
    /// Bytes of an incomplete SSE frame.
    pending: Vec<u8>,
}

impl SseClient {
    /// Connect, send the GET request, and read response headers.
    pub async fn open(addr: SocketAddr, token: &str, path: &str) -> Self {
        let mut socket = TcpStream::connect(addr).await.expect("connect SSE");
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nAuthorization: Bearer {token}\r\nAccept: text/event-stream\r\n\r\n"
        );
        socket
            .write_all(request.as_bytes())
            .await
            .expect("write SSE request");
        let mut reader = BufReader::new(socket);
        timeout(DEADLINE, async {
            loop {
                let mut line = String::new();
                let read = reader.read_line(&mut line).await.expect("read SSE header");
                assert_ne!(read, 0, "SSE connection closed before response headers");
                if line == "\r\n" {
                    return;
                }
                if line.starts_with("HTTP/") {
                    assert!(line.starts_with("HTTP/1.1 200"), "{line}");
                }
            }
        })
        .await
        .expect("SSE response header timeout");
        Self {
            reader,
            pending: Vec::new(),
        }
    }

    /// Read the next complete SSE frame.
    pub async fn next(&mut self) -> SseFrame {
        timeout(DEADLINE, self.read_event())
            .await
            .expect("SSE event timeout")
    }

    /// Read one complete frame, decoding HTTP chunked transfer framing.
    async fn read_event(&mut self) -> SseFrame {
        loop {
            if let Some(end) = self.pending.windows(2).position(|pair| pair == b"\n\n") {
                let frame = self.pending.drain(..end + 2).collect::<Vec<_>>();
                let frame = String::from_utf8(frame).expect("UTF-8 SSE frame");
                let mut event = None;
                let mut data = None;
                for line in frame.lines() {
                    if let Some(value) = line.strip_prefix("event:") {
                        event = Some(value.trim().to_owned());
                    } else if let Some(value) = line.strip_prefix("data:") {
                        data = Some(value.trim().to_owned());
                    }
                }
                if let (Some(event), Some(data)) = (event, data) {
                    let body = serde_json::from_str(&data)
                        .unwrap_or_else(|error| panic!("invalid SSE JSON ({error}): {data}"));
                    return SseFrame { event, body };
                }
                continue;
            }
            let mut line = String::new();
            assert_ne!(
                self.reader
                    .read_line(&mut line)
                    .await
                    .expect("read SSE chunk size"),
                0,
                "SSE connection closed"
            );
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let length = usize::from_str_radix(line, 16)
                .unwrap_or_else(|_| panic!("invalid SSE chunk length: {line}"));
            if length == 0 {
                continue;
            }
            let mut payload = vec![0; length];
            self.reader
                .read_exact(&mut payload)
                .await
                .expect("read SSE chunk");
            let mut terminator = [0; 2];
            self.reader
                .read_exact(&mut terminator)
                .await
                .expect("read SSE chunk terminator");
            assert_eq!(&terminator, b"\r\n");
            self.pending.extend(payload);
        }
    }
}

/// Write the settings model configuration pointing to the local fake upstream.
pub fn write_settings(config_dir: &Path, model_addr: SocketAddr) {
    std::fs::write(
        config_dir.join("settings.json"),
        json!({
            "enterprise": {
                "providers": {
                    PROVIDER: {
                        "name": "Loopback fixture",
                        "apiBaseUrl": format!("http://{model_addr}/v1"),
                        "apiKey": "fixture-key",
                        "mainModel": MODEL
                    }
                }
            }
        })
        .to_string(),
    )
    .expect("write settings.json");
}

/// Send one HTTP request and parse the JSON body.
pub async fn request_json(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &str,
    body: &str,
    expected_statuses: &[u16],
) -> Value {
    let mut connection = TcpStream::connect(addr).await.expect("connect host");
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n{body}",
        body.len()
    );
    connection
        .write_all(request.as_bytes())
        .await
        .expect("write HTTP request");
    let mut response = String::new();
    timeout(DEADLINE, connection.read_to_string(&mut response))
        .await
        .expect("HTTP response timeout")
        .expect("read HTTP response");
    let (head, body) = response
        .split_once("\r\n\r\n")
        .unwrap_or_else(|| panic!("malformed HTTP response: {response}"));
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse::<u16>().ok())
        .unwrap_or_else(|| panic!("malformed HTTP status: {head}"));
    assert!(
        expected_statuses.contains(&status),
        "unexpected HTTP status {status}: {response}"
    );
    serde_json::from_str(body).unwrap_or_else(|error| panic!("invalid JSON ({error}): {body}"))
}

/// Ignore title and prompt-suggestion auxiliary requests.
pub fn is_auxiliary_request(request: &Value) -> bool {
    request["messages"].as_array().is_some_and(|messages| {
        messages.iter().any(|message| {
            let content = message["content"].to_string();
            content.contains("You will generate a short title")
                || content.contains("You predict what the user will type next")
        })
    })
}

/// Count requests recorded by the fake model that are not auxiliary.
pub fn primary_requests(requests: &[Value]) -> Vec<&Value> {
    requests
        .iter()
        .filter(|request| !is_auxiliary_request(request))
        .collect()
}

/// Number of requests to the fake model that include the named tool.
pub fn request_count_with_tool(requests: &[Value], tool_name: &str) -> usize {
    requests
        .iter()
        .filter(|request| {
            request["tools"].as_array().is_some_and(|tools| {
                tools
                    .iter()
                    .any(|tool| tool["function"]["name"] == tool_name)
            })
        })
        .count()
}

/// Extract all message parts from a V2 message-history response.
pub fn message_parts(history: &Value) -> Vec<&Value> {
    history["data"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|entry| entry["parts"].as_array().into_iter().flatten())
        .collect()
}

/// Read a JSON value from an SSE frame's `properties` field.
pub fn properties(frame: &SseFrame) -> &Value {
    &frame.body["properties"]
}
