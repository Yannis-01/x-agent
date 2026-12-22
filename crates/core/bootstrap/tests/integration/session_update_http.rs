//! 通过真实回环 HTTP 核对会话更新：v1 和 v2 的 `session.update` 都由 session-controller 分发给权限插件切换权限模式，
//! 并把实际生效的模式返回给调用方；会话详情带上权限插件保存的当前生效模式，创建会话的响应向权限插件查询后给出。
//! 同时核对用户 metadata 在 v1/v2 的 create/update/get/list 与重启后的持久化。

use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{
    ConversationMessage, ConversationMessageExt, Message, MessageBlock, MessageHead,
    MessageHeadExt, MessageId,
};
use cordis_rs::{FiberState, InjectSpec, Plugin, PluginRunContext};
use core_bootstrap::LocalService;
use core_contracts::{PluginId, SessionId};
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    io,
    net::SocketAddr,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
    task::JoinHandle,
    time::timeout,
};

const AUTH: &str = "local-session-update-test";
const DEADLINE: Duration = Duration::from_secs(10);

/// 保存探针插件拿到的运行上下文，用于在真实服务里追加一条消息让待落盘会话物化。
#[derive(Default)]
struct Probe(Mutex<Option<PluginRunContext>>);

struct ProbePlugin;

impl Plugin for ProbePlugin {
    type Config = Arc<Probe>;
    type Input = Arc<Probe>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "codeagent.session-update-http-probe"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().optional::<SessionService>()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        probe: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        *probe.0.lock().unwrap() = Some(ctx);
        Ok(())
    }
}

impl Probe {
    fn sessions(&self) -> Arc<SessionService> {
        self.0
            .lock()
            .unwrap()
            .as_ref()
            .expect("the probe plugin is active")
            .service_snapshot::<SessionService>()
            .map_err(io::Error::other)
            .expect("session service is published")
    }
}

/// SDV for `session.update` on v1 and v2.
/// # Brief
/// A session switches to `acceptEdits` and back to `default` through both API versions, each response
/// reports the effective mode, the session detail reports the mode saved by the permission plugin,
/// a session created with a mode once the permission plugin answers reports it in the create
/// response and in the detail before any permission decision, an unknown mode is 400, and a request
/// without a token is 401.
#[tokio::test]
async fn sdv_session_update_switches_the_permission_mode_on_v1_and_v2() {
    let directory = tempfile::tempdir().unwrap();
    let (address, stop, server) = start(directory.path()).await;
    // 服务开始监听后会话路由仍在装配；等列表接口可用后再发送业务请求。
    timeout(DEADLINE, async {
        loop {
            let (status, _) = request(address, None, "GET", "/api/v1/session", None).await;
            if status == 200 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let session = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
    let created = json!({ "sessionId": session });
    let (status, body) = request(address, None, "POST", "/api/v1/session", Some(created)).await;
    assert_eq!(status, 200, "{body}");

    for (version, mode) in [
        ("v1", "acceptEdits"),
        ("v2", "default"),
        ("v2", "acceptEdits"),
        ("v1", "default"),
    ] {
        let path = format!("/api/{version}/session/{session}");
        let (status, body) = request(
            address,
            None,
            "PATCH",
            &path,
            Some(json!({ "permission_mode": mode })),
        )
        .await;
        assert_eq!(status, 200, "{version}: {body}");
        assert_eq!(body["id"], session, "{version}: {body}");
        assert_eq!(body["permission_mode"], mode, "{version}: {body}");
        let (status, detail) = request(address, None, "GET", &path, None).await;
        assert_eq!(status, 200, "the session survives the update");
        assert_eq!(
            detail["permission_mode"], mode,
            "{version}: the session detail reports the effective mode: {detail}"
        );
    }

    // 创建会话的响应向权限插件查询生效的模式；上面切换成功说明权限插件已经可以回答。
    let plain = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f1";
    let created = json!({ "sessionId": plain, "permission_mode": "plan" });
    let (status, body) = request(address, None, "POST", "/api/v2/session", Some(created)).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body["permission_mode"], "plan",
        "the create response reports the mode given at creation: {body}"
    );
    // 这个会话还没有做过任何权限判定；详情里的模式来自创建响应那次查询保存的结果。
    let (status, detail) = request(
        address,
        None,
        "GET",
        &format!("/api/v2/session/{plain}"),
        None,
    )
    .await;
    assert_eq!(status, 200, "{detail}");
    assert_eq!(
        detail["permission_mode"], "plan",
        "the session detail reports the mode the permission plugin saved: {detail}"
    );

    let unknown = format!("/api/v2/session/{session}");
    let (status, body) = request(
        address,
        None,
        "PATCH",
        &unknown,
        Some(json!({ "permission_mode": "no-such-mode" })),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    let missing = format!("/api/v2/session/00000000-0000-4000-8000-000000000000");
    let (status, body) = request(
        address,
        None,
        "PATCH",
        &missing,
        Some(json!({ "permission_mode": "default" })),
    )
    .await;
    assert_eq!(status, 404, "{body}");
    let (status, _) = request(
        address,
        Some(""),
        "PATCH",
        &unknown,
        Some(json!({ "permission_mode": "default" })),
    )
    .await;
    assert_eq!(status, 401);

    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}

/// SDV for user metadata on v1/v2 create/update/get/list and restart persistence.
/// # Brief
/// Both API versions accept `metadata` on create and assign top-level keys on update without
/// dropping existing keys; create/get/list on v1 and v2 return only the flattened user metadata in
/// `Session.metadata`; malformed metadata is rejected; and the metadata survives a restart,
/// including an update on a session that is not active in the new process.
#[tokio::test]
async fn sdv_user_metadata_is_assigned_and_projected_on_v1_v2_create_update_get_list() {
    let directory = tempfile::tempdir().unwrap();
    let (address, stop, server, probe) = start_with_probe(directory.path()).await;
    wait_until_ready(address).await;

    let sessions = [
        ("v1", "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f2"),
        ("v2", "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f3"),
    ];
    let mut expected_sessions = Vec::new();
    for (version, session) in sessions {
        let other = if version == "v1" { "v2" } else { "v1" };
        let initial = json!({
            "desktop_session_id": format!("desktop-{version}"),
            "nested": {"flag": true}
        });
        let created = json!({
            "sessionId": session,
            "title": format!("Metadata {version}"),
            "metadata": initial
        });
        let create_path = format!("/api/{version}/session");
        let (status, body) = request(address, None, "POST", &create_path, Some(created)).await;
        assert_eq!(status, 200, "{version}: {body}");
        assert_eq!(body["metadata"], initial, "{version}: {body}");
        assert!(
            body["metadata"].get("permission_mode").is_none()
                && body["metadata"].get("cwd").is_none()
                && body["metadata"].get("custom_title").is_none(),
            "internal metadata must not leak into the response metadata: {body}"
        );

        append_user_message(&probe, session, &format!("m-{version}"), "hello").await;

        let first = json!({
            "desktop_session_id": format!("updated-{version}"),
            "count": 2
        });
        let patch_path = format!("/api/{version}/session/{session}");
        let (status, body) = request(
            address,
            None,
            "PATCH",
            &patch_path,
            Some(json!({"metadata": first, "title": format!("Updated {version}")})),
        )
        .await;
        assert_eq!(status, 200, "{version}: {body}");
        let mut expected = json!({
            "desktop_session_id": format!("updated-{version}"),
            "nested": {"flag": true},
            "count": 2
        });
        assert_eq!(body["metadata"], expected, "{version}: {body}");
        assert_eq!(
            body["title"],
            format!("Updated {version}"),
            "{version}: {body}"
        );

        let (status, body) = request(
            address,
            None,
            "PATCH",
            &format!("/api/{other}/session/{session}"),
            Some(json!({"metadata": {"extra": true}})),
        )
        .await;
        assert_eq!(status, 200, "{other}: {body}");
        expected["extra"] = json!(true);
        assert_eq!(body["metadata"], expected, "{other}: {body}");

        for get_version in ["v1", "v2"] {
            let (status, body) = request(
                address,
                None,
                "GET",
                &format!("/api/{get_version}/session/{session}"),
                None,
            )
            .await;
            assert_eq!(status, 200, "{get_version}: {body}");
            assert_eq!(body["metadata"], expected, "{get_version}: {body}");
        }
        for list_version in ["v1", "v2"] {
            let item = listed_session(address, list_version, session).await;
            assert_eq!(item["metadata"], expected, "{list_version}: {item}");
        }
        expected_sessions.push((session.to_owned(), expected));
    }

    let (status, body) = request(
        address,
        None,
        "POST",
        "/api/v1/session",
        Some(json!({
            "sessionId": "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f4",
            "metadata": "not-an-object"
        })),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(
        body["error"]["error_code"], "session.invalid_request",
        "{body}"
    );
    for (version, payload) in [
        ("v1", json!({"metadata": "not-an-object"})),
        ("v2", json!({"metadata": null})),
    ] {
        let (status, body) = request(
            address,
            None,
            "PATCH",
            &format!("/api/{version}/session/{}", sessions[0].1),
            Some(payload),
        )
        .await;
        assert_eq!(status, 400, "{version}: {body}");
        assert_eq!(
            body["error"]["error_code"], "session.invalid_request",
            "{version}: {body}"
        );
    }

    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();

    let (address, stop, server, _probe) = start_with_probe(directory.path()).await;
    wait_until_ready(address).await;
    for (session, expected) in &expected_sessions {
        for version in ["v1", "v2"] {
            let (status, body) = request(
                address,
                None,
                "GET",
                &format!("/api/{version}/session/{session}"),
                None,
            )
            .await;
            assert_eq!(status, 200, "{version}: {body}");
            assert_eq!(body["metadata"], *expected, "{version}: {body}");
            let item = listed_session(address, version, session).await;
            assert_eq!(item["metadata"], *expected, "{version}: {item}");
        }
    }

    let (first_session, first_expected) = &expected_sessions[0];
    let (status, body) = request(
        address,
        None,
        "PATCH",
        &format!("/api/v1/session/{first_session}"),
        Some(json!({"metadata": {"after_restart": "yes"}})),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let mut expected_after = first_expected.clone();
    expected_after["after_restart"] = json!("yes");
    assert_eq!(body["metadata"], expected_after, "{body}");
    let (status, body) = request(
        address,
        None,
        "GET",
        &format!("/api/v2/session/{first_session}"),
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["metadata"], expected_after, "{body}");
    let item = listed_session(address, "v2", first_session).await;
    assert_eq!(item["metadata"], expected_after, "{item}");

    let (second_session, second_expected) = &expected_sessions[1];
    let (status, body) = request(
        address,
        None,
        "PATCH",
        &format!("/api/v2/session/{second_session}"),
        Some(json!({"metadata": {"after_restart": true}})),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let mut expected_after = second_expected.clone();
    expected_after["after_restart"] = json!(true);
    assert_eq!(body["metadata"], expected_after, "{body}");
    for version in ["v1", "v2"] {
        let (status, body) = request(
            address,
            None,
            "GET",
            &format!("/api/{version}/session/{second_session}"),
            None,
        )
        .await;
        assert_eq!(status, 200, "{version}: {body}");
        assert_eq!(body["metadata"], expected_after, "{version}: {body}");
    }
    let item = listed_session(address, "v1", second_session).await;
    assert_eq!(item["metadata"], expected_after, "{item}");

    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}

/// 等待 v1 会话端点装配完成。
async fn wait_until_ready(address: SocketAddr) {
    timeout(DEADLINE, async {
        loop {
            let (status, _) = request(address, None, "GET", "/api/v1/session", None).await;
            if status == 200 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}

/// 读取列表并返回指定会话项。
async fn listed_session(address: SocketAddr, version: &str, session: &str) -> Value {
    timeout(DEADLINE, async {
        loop {
            let (status, listed) = request(
                address,
                None,
                "GET",
                &format!("/api/{version}/session"),
                None,
            )
            .await;
            assert_eq!(status, 200, "{listed}");
            if let Some(item) = listed.as_array().and_then(|items| {
                items
                    .iter()
                    .find(|item| item["id"].as_str() == Some(session))
            }) {
                return item.clone();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("session {session} must be listed on {version}"))
}

/// 通过会话服务追加一条用户消息，让待落盘会话物化并出现在列表里。
async fn append_user_message(probe: &Probe, session: &str, id: &str, text: &str) {
    let message = Message::User(ConversationMessage {
        head: MessageHead {
            id: MessageId(id.to_owned()),
            uuid: format!("uuid-{id}"),
            ..MessageHead::new()
        },
        ..ConversationMessage::new(vec![MessageBlock::Text {
            text: text.to_owned(),
        }])
    });
    probe
        .sessions()
        .api
        .append_message(&SessionId::from(session.to_owned()), message, None)
        .await
        .expect("append user message");
}

/// 启动真实服务；对话运行时不发起模型请求，这里不需要模型目录。
async fn start(directory: &Path) -> (SocketAddr, oneshot::Sender<()>, JoinHandle<io::Result<()>>) {
    let (address, stop, server, _) = start_with_probe(directory).await;
    (address, stop, server)
}

async fn start_with_probe(
    directory: &Path,
) -> (
    SocketAddr,
    oneshot::Sender<()>,
    JoinHandle<io::Result<()>>,
    Arc<Probe>,
) {
    let mut service = LocalService::open(directory, "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let probe = Arc::new(Probe::default());
    let handle = service
        .mount_plugin(
            PluginId::from("codeagent.session-update-http-probe"),
            ProbePlugin,
            Arc::clone(&probe),
        )
        .await
        .unwrap();
    let state = handle.settle().await.unwrap().state;
    assert_eq!(state, FiberState::Active, "probe plugin did not start");
    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(async move {
        service
            .serve_until(async {
                let _ = stopped.await;
            })
            .await
    });
    (address, stop, server, probe)
}

/// 发送一次请求；`token` 为 None 时带启动令牌，为空字符串时不带令牌。
async fn request(
    address: SocketAddr,
    token: Option<&str>,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (u16, Value) {
    timeout(DEADLINE, async {
        let mut socket = TcpStream::connect(address).await.unwrap();
        let body = body.map_or_else(String::new, |value| value.to_string());
        let authorization = match token {
            None => format!("Authorization: Bearer {AUTH}\r\n"),
            Some(_) => String::new(),
        };
        let message = format!(
            "{method} {path} HTTP/1.1\r\nHost: {address}\r\n{authorization}Content-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(message.as_bytes()).await.unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).await.unwrap();
        let (headers, body) = response.split_once("\r\n\r\n").unwrap();
        let status = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
        // 错误响应可能没有 JSON 正文，这时保留原始文本便于断言信息。
        let body = serde_json::from_str(body).unwrap_or_else(|_| Value::String(body.to_owned()));
        (status, body)
    })
    .await
    .unwrap()
}
