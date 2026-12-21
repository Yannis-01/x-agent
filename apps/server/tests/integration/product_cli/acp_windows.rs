//! Two IDE processes use one configured data root, with independent Core lifetimes.
use axum::{
    Json, Router,
    extract::State,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use std::{net::SocketAddr, path::Path, process::Stdio, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    net::{TcpListener, TcpStream},
    process::{Child, ChildStdout, Command},
    sync::Notify,
};

struct Window {
    child: Child,
    lines: Lines<BufReader<ChildStdout>>,
    next: usize,
}

impl Window {
    fn launch(root: &Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_codeagent"))
            .arg("--acp")
            .current_dir(root)
            .env("CODEAGENT3_CONFIG_DIR", root.join("core"))
            .env(
                "SSL_CERT_FILE",
                concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/tests/fixtures/acp-model/authority.pem"
                ),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        Self {
            child,
            lines,
            next: 0,
        }
    }

    async fn rpc(&mut self, method: &str, params: Value) -> (Value, String) {
        let (reply, updates) = self.rpc_updates(method, params).await;
        let text = updates
            .iter()
            .filter(|u| u["sessionUpdate"] == "agent_message_chunk")
            .filter_map(|u| u["content"]["text"].as_str())
            .collect();
        (reply, text)
    }

    async fn rpc_updates(&mut self, method: &str, params: Value) -> (Value, Vec<Value>) {
        self.next += 1;
        let id = self.next;
        let frame = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        self.child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(format!("{frame}\n").as_bytes())
            .await
            .unwrap();
        let mut updates = Vec::new();
        loop {
            let raw = self.lines.next_line().await.unwrap().expect("ACP closed");
            let reply: Value = serde_json::from_str(&raw).unwrap();
            if reply["id"] == id {
                return (reply, updates);
            }
            if reply["method"] == "session/update" {
                updates.push(reply["params"]["update"].clone());
            }
        }
    }

    async fn session(&mut self, root: &Path) -> Value {
        let (init, _) = self
            .rpc(
                "initialize",
                json!({"protocolVersion":1,"clientCapabilities":{}}),
            )
            .await;
        assert_eq!(init["result"]["protocolVersion"], 1);
        assert_eq!(
            init["result"]["agentCapabilities"]["promptCapabilities"]["image"],
            false
        );
        assert_eq!(
            init["result"]["agentCapabilities"]["mcpCapabilities"]["sse"],
            false
        );
        let (new, _) = self
            .rpc("session/new", json!({"cwd":root,"mcpServers":[]}))
            .await;
        assert!(new["result"]["sessionId"].is_string(), "{new}");
        new["result"]["sessionId"].clone()
    }

    async fn prompt(&mut self, id: &Value, input: &str) {
        let (reply, text) = self
            .rpc(
                "session/prompt",
                json!({"sessionId":id,"prompt":[{"type":"text","text":input}]}),
            )
            .await;
        assert_eq!(reply["result"]["stopReason"], "end_turn", "{reply}");
        assert_eq!(text, "test reply");
    }

    async fn close(mut self) {
        drop(self.child.stdin.take());
        let status = tokio::time::timeout(Duration::from_secs(8), self.child.wait())
            .await
            .expect("ACP process stayed alive after stdin closed")
            .unwrap();
        assert!(status.success(), "{status}");
    }
}

#[tokio::test]
async fn acp_session_commands_keep_the_original_and_only_fork_replays_history() {
    tokio::time::timeout(Duration::from_secs(90), async {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let (gateway, _) = start_model(&root).await;
        let mut window = Window::launch(&root);
        let original = window.session(&root).await;
        let (unsupported, _) = window
            .rpc(
                "session/prompt",
                json!({
                    "sessionId":original,"prompt":[{"type":"text","text":"/clear"},
                    {"type":"image","mimeType":"image/png","data":"YQ=="}]
                }),
            )
            .await;
        assert_eq!(unsupported["error"]["code"], -32602, "{unsupported}");
        window.prompt(&original, "before branching").await;
        for command in ["/fork", "/clear"] {
            let (reply, text) = window
                .rpc(
                    "session/prompt",
                    json!({
                        "sessionId":original,"prompt":[{"type":"text","text":command}]
                    }),
                )
                .await;
            let new_id = &reply["result"]["_meta"]["codeAgentCLI"]["sessionId"];
            assert!(new_id.is_string(), "{reply}");
            assert_ne!(new_id, &original);
            assert_eq!(
                text,
                format!("Created session {}", new_id.as_str().unwrap())
            );
            let (loaded, updates) = window
                .rpc_updates(
                    "session/load",
                    json!({"sessionId":new_id,"cwd":root,"mcpServers":[]}),
                )
                .await;
            assert!(loaded["error"].is_null(), "{loaded}");
            assert_eq!(
                updates
                    .iter()
                    .any(|u| u["content"]["text"] == "before branching"),
                command == "/fork",
                "{updates:?}"
            );
        }
        window.prompt(&original, "after branching").await;
        window.close().await;
        gateway.abort();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn independent_acp_windows_share_history_and_release_session_ownership() {
    tokio::time::timeout(Duration::from_secs(90), async {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let (gateway, _) = start_model(&root).await;
        let mut a = Window::launch(&root);
        let mut b = Window::launch(&root);
        let (sid_a, sid_b) = tokio::join!(a.session(&root), b.session(&root));
        assert_ne!(sid_a, sid_b);
        tokio::join!(a.prompt(&sid_a, "window A"), b.prompt(&sid_b, "window B"));
        let load = json!({"sessionId":sid_a,"cwd":root,"mcpServers":[]});
        let (busy, _) = b.rpc("session/load", load.clone()).await;
        assert!(
            busy["error"]["message"]
                .as_str()
                .unwrap()
                .contains("already open")
        );
        a.close().await;
        b.prompt(&sid_b, "continue B").await;
        let (restored, history) = b.rpc("session/load", load).await;
        assert!(restored["error"].is_null(), "{restored}");
        assert!(history.contains("test reply"), "{history}");
        // An abrupt IDE/host exit must release both the session lease and the runtime slot.
        b.child.kill().await.unwrap();
        let mut c = Window::launch(&root);
        c.rpc(
            "initialize",
            json!({"protocolVersion":1,"clientCapabilities":{}}),
        )
        .await;
        let (restored, history) = c
            .rpc(
                "session/load",
                json!({"sessionId":sid_b,"cwd":root,"mcpServers":[]}),
            )
            .await;
        assert!(restored["error"].is_null(), "{restored}");
        assert!(history.contains("test reply"));
        c.close().await;
        gateway.abort();
    })
    .await
    .expect("two ACP windows timed out");
}

#[tokio::test]
async fn editor_acp_selectors_apply_launch_options_before_session_creation() {
    tokio::time::timeout(Duration::from_secs(60), async {
        for (selector, mode) in [("--acp", "acceptEdits"), ("acp", "dontAsk")] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_codeagent"));
            cmd.arg(selector);
            if selector == "--acp" {
                cmd.args(["--permission-mode", mode]);
            } else {
                cmd.arg(format!("--permission-mode={mode}"));
            }
            let mut child = cmd
                .args(["--unknown", "--bind", "ignored", "--add-dir"])
                .arg(&root)
                .current_dir(&root)
                .env("CODEAGENT3_CONFIG_DIR", root.join("config"))
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let lines = BufReader::new(child.stdout.take().unwrap()).lines();
            let mut window = Window {
                child,
                lines,
                next: 0,
            };
            window
                .rpc(
                    "initialize",
                    json!({"protocolVersion":1,"clientCapabilities":{}}),
                )
                .await;
            let (new, _) = window
                .rpc("session/new", json!({"cwd":root,"mcpServers":[]}))
                .await;
            assert_eq!(new["result"]["modes"]["currentModeId"], mode, "{new}");
            window.close().await;
        }
    })
    .await
    .expect("ACP startup timed out");
}

// The Settings model gateway verifies HTTPS. Trust only this fixture CA in the child.
struct ModelListener(TcpListener, tokio_rustls::TlsAcceptor);

impl axum::serve::Listener for ModelListener {
    type Io = tokio_rustls::server::TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let (tcp, address) = self.0.accept().await.unwrap();
            if let Ok(stream) = self.1.accept(tcp).await {
                return (stream, address);
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.0.local_addr()
    }
}

async fn start_model(root: &Path) -> (tokio::task::JoinHandle<()>, Arc<Notify>) {
    use tokio_rustls::rustls::{
        ServerConfig,
        pki_types::{CertificateDer, PrivatePkcs8KeyDer},
    };
    let tls = ServerConfig::builder_with_provider(
        tokio_rustls::rustls::crypto::ring::default_provider().into(),
    )
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![CertificateDer::from(
            include_bytes!("../../fixtures/acp-model/server.der").to_vec(),
        )],
        PrivatePkcs8KeyDer::from(
            include_bytes!("../../fixtures/acp-model/server-key.der").to_vec(),
        )
        .into(),
    )
    .unwrap();
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}/v1", tcp.local_addr().unwrap());
    let config = root.join("core");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("settings.json"),
        json!({
            "provider":"fixture","model":"test","enterprise":{"providers":{"fixture":{
                "apiBaseUrl":url,"mainModel":"test","apiKey":"fixture"
            }}}
        })
        .to_string(),
    )
    .unwrap();
    let pending_prompt = Arc::new(Notify::new());
    let started = pending_prompt.clone();
    let task = tokio::spawn(async move {
        let routes = Router::new()
            .route("/v1/chat/completions", post(model))
            .route(
                "/v1/models",
                get(|| async {
                    Json(json!({"object":"list","data":[{"id":"test","object":"model"}]}))
                }),
            )
            .with_state(started);
        axum::serve(
            ModelListener(
                tcp,
                tokio_rustls::TlsAcceptor::from(std::sync::Arc::new(tls)),
            ),
            routes,
        )
        .await
        .unwrap();
    });
    (task, pending_prompt)
}

async fn model(State(started): State<Arc<Notify>>, Json(call): Json<Value>) -> Response {
    let messages = call["messages"].as_array().unwrap();
    let content = &messages.last().unwrap()["content"];
    if content == "hold open" {
        started.notify_one();
        return std::future::pending().await;
    }
    if content == "fail now" {
        return axum::http::StatusCode::BAD_REQUEST.into_response();
    }
    if call["stream"] == true {
        let frame = json!({"id":"test","model":"test","object":"chat.completion.chunk","created":1,"choices":[{"index":0,"delta":{"role":"assistant","content":"test reply"},"finish_reason":null}]});
        let end = json!({"id":"test","model":"test","object":"chat.completion.chunk","created":1,"choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":2,"completion_tokens":1,"total_tokens":3}});
        return (
            [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
            format!("data: {frame}\n\ndata: {end}\n\ndata: [DONE]\n\n"),
        )
            .into_response();
    }
    Json(
        json!({"id":"test","model":"test","object":"chat.completion","created":1,"choices":[
        {"index":0,"message":{"role":"assistant","content":"test reply"},"finish_reason":"stop"}
    ],"usage":{"prompt_tokens":2,"completion_tokens":1,"total_tokens":3}}),
    )
    .into_response()
}

#[tokio::test]
async fn restart_replays_text_and_reports_failed_sdk_turn() {
    tokio::time::timeout(Duration::from_secs(90), async {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (gateway, pending_prompt) = start_model(&root).await;
        let mut host = Window::launch(&root);
        let session = host.session(&root).await;
        let text = json!({"type":"text","text":"remember this message"});
        let (reply, _) = host
            .rpc(
                "session/prompt",
                json!({"sessionId":session,"prompt":[text]}),
            )
            .await;
        assert_eq!(reply["result"]["stopReason"], "end_turn", "{reply}");
        let pending = json!({"id":"unfinished","method":"session/prompt","params":{
            "sessionId":session,"prompt":[{"type":"text","text":"hold open"}]
        }});
        host.child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(format!("{pending}\n").as_bytes())
            .await
            .unwrap();
        pending_prompt.notified().await;
        host.close().await;

        let mut host = Window::launch(&root);
        host.rpc(
            "initialize",
            json!({"protocolVersion":1,"clientCapabilities":{}}),
        )
        .await;
        let (reply, history) = host
            .rpc_updates(
                "session/load",
                json!({"cwd":root,"sessionId":session,"mcpServers":[]}),
            )
            .await;
        assert!(reply["result"].is_object(), "{reply}");
        assert!(
            history
                .iter()
                .any(|u| u["sessionUpdate"] == "user_message_chunk" && u["content"] == text)
        );
        for text in ["fail now", "recover"] {
            let (reply, _) = host
                .rpc(
                    "session/prompt",
                    json!({"sessionId":session,"prompt":[{"type":"text","text":text}]}),
                )
                .await;
            if text == "fail now" {
                assert!(
                    reply["error"]["message"]
                        .as_str()
                        .is_some_and(|message| !message.is_empty()),
                    "{reply}"
                );
            } else {
                assert_eq!(reply["result"]["stopReason"], "end_turn", "{reply}");
            }
        }
        host.close().await;
        gateway.abort();
    })
    .await
    .expect("ACP recovery timed out");
}
