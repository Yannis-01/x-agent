//! The server lifecycle HTTP layer only dispatches events and collects results.
use cordis_rs::{
    CallbackError, Event, InjectSpec, Listener, Plugin, PluginRunContext, ResourceError,
};
use core_bootstrap::LocalService;
use core_contracts::PluginId;
use core_runtime_services::server_lifecycle::{
    InstanceDisposePartResult, InstanceDisposeRequested, ReloadPartResult, ReloadRequested,
    ReloadScope, ReloadType,
};
use serde_json::{Value, json};
use std::{
    io,
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    task::JoinHandle,
    time::timeout,
};

const AUTH: &str = "server-lifecycle-test";
const DEADLINE: Duration = Duration::from_secs(20);

#[derive(Clone, Debug, PartialEq)]
struct ReloadRecord {
    event: &'static str,
    reload_id: String,
    target: ReloadType,
    scope: ReloadScope,
    directory: Option<PathBuf>,
    workspace: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
struct DisposeRecord {
    event: &'static str,
    directory: Option<PathBuf>,
    workspace: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
enum Observed {
    Reload(ReloadRecord),
    Dispose(DisposeRecord),
}

#[derive(Clone)]
enum ReloadPolicy {
    /// Mixed outcomes: `commands` fails its callback, `extensions` declines,
    /// `mcp` reports a participant failure, everything else succeeds.
    Mixed,
    /// Every target answers with the same participant result.
    Fixed(ReloadPartResult),
}

#[derive(Clone, Copy)]
enum DisposePolicy {
    Aborted(u64),
    Closed(u64),
    /// The participant callback itself fails.
    Fail,
}

#[derive(Clone)]
struct LifecycleSubscriber {
    observed: Arc<Mutex<Vec<Observed>>>,
    reload_policy: ReloadPolicy,
    dispose_policy: DisposePolicy,
    /// Holds the first `skills` reload until notified, to exercise 409.
    reload_gate: Option<Arc<tokio::sync::Notify>>,
}

impl LifecycleSubscriber {
    fn new(observed: Arc<Mutex<Vec<Observed>>>) -> Self {
        Self {
            observed,
            reload_policy: ReloadPolicy::Mixed,
            dispose_policy: DisposePolicy::Aborted(1),
            reload_gate: None,
        }
    }

    fn with_reload_policy(mut self, policy: ReloadPolicy) -> Self {
        self.reload_policy = policy;
        self
    }

    fn with_dispose_policy(mut self, policy: DisposePolicy) -> Self {
        self.dispose_policy = policy;
        self
    }

    fn with_reload_gate(mut self, gate: Arc<tokio::sync::Notify>) -> Self {
        self.reload_gate = Some(gate);
        self
    }

    fn record_reload(&self, request: &ReloadRequested) {
        self.observed
            .lock()
            .unwrap()
            .push(Observed::Reload(ReloadRecord {
                event: ReloadRequested::NAME,
                reload_id: request.reload_id.clone(),
                target: request.target,
                scope: request.scope,
                directory: request.directory.clone(),
                workspace: request.workspace.clone(),
            }));
    }

    fn answer_reload(&self, target: ReloadType) -> Result<Option<ReloadPartResult>, CallbackError> {
        match &self.reload_policy {
            ReloadPolicy::Fixed(result) => Ok(Some(result.clone())),
            ReloadPolicy::Mixed => match target {
                ReloadType::Commands => Err(CallbackError::new("boom")),
                ReloadType::Extensions => Ok(None),
                ReloadType::Mcp => Ok(Some(ReloadPartResult {
                    success: 0,
                    failed: 1,
                    errors: vec!["mcp unavailable".to_owned()],
                })),
                _ => Ok(Some(ReloadPartResult {
                    success: 1,
                    ..ReloadPartResult::default()
                })),
            },
        }
    }

    fn record_dispose(&self, request: &InstanceDisposeRequested) {
        self.observed
            .lock()
            .unwrap()
            .push(Observed::Dispose(DisposeRecord {
                event: InstanceDisposeRequested::NAME,
                directory: request.directory.clone(),
                workspace: request.workspace.clone(),
            }));
    }

    fn answer_dispose(&self) -> Result<Option<InstanceDisposePartResult>, CallbackError> {
        match self.dispose_policy {
            DisposePolicy::Aborted(aborted_sessions) => Ok(Some(InstanceDisposePartResult {
                aborted_sessions,
                ..InstanceDisposePartResult::default()
            })),
            DisposePolicy::Closed(closed_sessions) => Ok(Some(InstanceDisposePartResult {
                closed_sessions,
                ..InstanceDisposePartResult::default()
            })),
            DisposePolicy::Fail => Err(CallbackError::new("dispose boom")),
        }
    }
}

impl Plugin for LifecycleSubscriber {
    type Config = LifecycleSubscriber;
    type Input = LifecycleSubscriber;
    type PrepareError = std::convert::Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        "test.server-lifecycle"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), ResourceError> {
        let reload_subscriber = input.clone();
        context.on(Listener::<ReloadRequested>::responder(move |_, request| {
            let subscriber = reload_subscriber.clone();
            async move {
                subscriber.record_reload(&request);
                if request.target == ReloadType::Skills
                    && let Some(gate) = subscriber.reload_gate.clone()
                {
                    gate.notified().await;
                }
                subscriber.answer_reload(request.target)
            }
        }))?;
        let dispose_subscriber = input.clone();
        context.on(Listener::<InstanceDisposeRequested>::responder(
            move |_, request| {
                let subscriber = dispose_subscriber.clone();
                async move {
                    subscriber.record_dispose(&request);
                    subscriber.answer_dispose()
                }
            },
        ))?;
        Ok(())
    }
}

fn reloads(observed: &[Observed]) -> Vec<ReloadRecord> {
    observed
        .iter()
        .filter_map(|entry| match entry {
            Observed::Reload(record) => Some(record.clone()),
            Observed::Dispose(_) => None,
        })
        .collect()
}

fn disposes(observed: &[Observed]) -> Vec<DisposeRecord> {
    observed
        .iter()
        .filter_map(|entry| match entry {
            Observed::Dispose(record) => Some(record.clone()),
            Observed::Reload(_) => None,
        })
        .collect()
}

struct Running {
    address: SocketAddr,
    stop: tokio::sync::oneshot::Sender<()>,
    server: JoinHandle<io::Result<()>>,
    _directory: tempfile::TempDir,
}

async fn start() -> Running {
    start_with(vec![LifecycleSubscriber::new(Arc::new(Mutex::new(
        Vec::new(),
    )))])
    .await
}

async fn start_with(subscribers: Vec<LifecycleSubscriber>) -> Running {
    let directory = tempfile::tempdir().unwrap();
    let mut service = LocalService::open(directory.path(), "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    for (index, subscriber) in subscribers.into_iter().enumerate() {
        service
            .mount_plugin(
                PluginId::from(format!("test.server-lifecycle-{index}")),
                subscriber.clone(),
                subscriber,
            )
            .await
            .unwrap();
    }
    let address = service.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        service
            .serve_until(async {
                let _ = stopped.await;
            })
            .await
    });
    Running {
        address,
        stop,
        server,
        _directory: directory,
    }
}

async fn stop(running: Running) {
    let _ = running.stop.send(());
    timeout(DEADLINE, running.server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

async fn request(
    address: SocketAddr,
    method: &str,
    path: &str,
    body: Option<Value>,
    auth: Option<&str>,
) -> (u16, Value) {
    timeout(DEADLINE, async {
        let mut stream = TcpStream::connect(address).await.unwrap();
        let body = body.map_or_else(String::new, |value| value.to_string());
        let authorization = auth.map_or_else(String::new, |token| format!("Authorization: Bearer {token}\r\n"));
        let message = format!(
            "{method} {path} HTTP/1.1\r\nHost: {address}\r\n{authorization}Content-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(message.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        let response = String::from_utf8(response).unwrap();
        let (headers, body) = response.split_once("\r\n\r\n").unwrap();
        let status = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
        (status, serde_json::from_str(body).unwrap_or(Value::Null))
    })
    .await
    .unwrap()
}

/// SDV for reload forwarding per requested type.
///
/// # Brief
/// Request `mcp, skills, skills, extensions`; assert canonical dispatch order,
/// one shared `reload_id`, deduplicated results and status 207.
#[tokio::test]
async fn reload_dispatches_each_type_and_collects_results() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let running = start_with(vec![LifecycleSubscriber::new(observed.clone())]).await;
    let (status, body) = request(
        running.address,
        "POST",
        "/api/v1/server/reload",
        Some(json!({"scope": "all", "types": ["mcp", "skills", "skills", "extensions"]})),
        Some(AUTH),
    )
    .await;
    let records = reloads(&observed.lock().unwrap());
    stop(running).await;

    assert_eq!(
        records
            .iter()
            .map(|record| record.target)
            .collect::<Vec<_>>(),
        vec![ReloadType::Skills, ReloadType::Extensions, ReloadType::Mcp],
        "canonical order and deduplication: {records:?}"
    );
    let reload_ids: std::collections::HashSet<&str> = records
        .iter()
        .map(|record| record.reload_id.as_str())
        .collect();
    assert_eq!(
        reload_ids.len(),
        1,
        "one reload id per request: {records:?}"
    );
    assert_eq!(
        body["results"].as_object().map(|results| results.len()),
        Some(3),
        "{body}"
    );
    assert_eq!(status, 207, "{body}");
    assert_eq!(body["results"]["skills"]["success"], 1, "{body}");
    assert_eq!(body["results"]["mcp"]["failed"], 1, "{body}");
    assert_eq!(
        body["results"]["extensions"]["failed"], 1,
        "missing participant must be a failure: {body}"
    );
    assert_eq!(
        body["results"]["extensions"]["errors"][0], "reload participant unavailable: extensions",
        "{body}"
    );
}

/// SDV for reload authorization.
///
/// # Brief
/// POST without `Authorization`; expect the Core standard 401 body and no dispatch.
#[tokio::test]
async fn reload_requires_write_authorization() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let running = start_with(vec![LifecycleSubscriber::new(observed.clone())]).await;
    let (status, body) = request(
        running.address,
        "POST",
        "/api/v2/server/reload",
        Some(json!({"types": ["skills"]})),
        None,
    )
    .await;
    let dispatched = reloads(&observed.lock().unwrap()).len();
    stop(running).await;

    assert_eq!(status, 401, "{body}");
    assert_eq!(body["code"], "permission_denied", "{body}");
    assert_eq!(body["detail"], "Bearer token required", "{body}");
    assert_eq!(
        body["type"], "https://codeagent/errors/permission_denied",
        "{body}"
    );
    assert_eq!(dispatched, 0, "unauthorized reload must not dispatch");
}

/// SDV for default reload types.
///
/// # Brief
/// POST `{}`; assert six dispatches in canonical order, six result keys and 200.
#[tokio::test]
async fn reload_defaults_to_all_types_in_canonical_order() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let subscriber = LifecycleSubscriber::new(observed.clone()).with_reload_policy(
        ReloadPolicy::Fixed(ReloadPartResult {
            success: 1,
            ..ReloadPartResult::default()
        }),
    );
    let running = start_with(vec![subscriber]).await;
    let (status, body) = request(
        running.address,
        "POST",
        "/api/v2/server/reload",
        Some(json!({})),
        Some(AUTH),
    )
    .await;
    let records = reloads(&observed.lock().unwrap());
    stop(running).await;

    assert_eq!(
        records
            .iter()
            .map(|record| record.target)
            .collect::<Vec<_>>(),
        vec![
            ReloadType::Skills,
            ReloadType::Commands,
            ReloadType::Agents,
            ReloadType::Extensions,
            ReloadType::Mcp,
            ReloadType::Plugins,
        ],
        "{records:?}"
    );
    assert_eq!(
        body["results"].as_object().map(|results| results.len()),
        Some(6),
        "{body}"
    );
    assert_eq!(status, 200, "{body}");
}

/// SDV for empty reload types.
///
/// # Brief
/// POST `{"types":[]}`; expect 400 `invalid_request` and no dispatch.
#[tokio::test]
async fn reload_rejects_empty_types() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let running = start_with(vec![LifecycleSubscriber::new(observed.clone())]).await;
    let (status, body) = request(
        running.address,
        "POST",
        "/api/v2/server/reload",
        Some(json!({"types": []})),
        Some(AUTH),
    )
    .await;
    let dispatched = reloads(&observed.lock().unwrap()).len();
    stop(running).await;

    assert_eq!(status, 400, "{body}");
    assert_eq!(body["code"], "invalid_request", "{body}");
    assert_eq!(
        body["type"], "https://codeagent/errors/invalid_request",
        "{body}"
    );
    assert_eq!(dispatched, 0, "{body}");
}

/// SDV for invalid reload enum values.
///
/// # Brief
/// POST `{"scope":"team"}` and `{"types":["hooks"]}`; expect 422 and no dispatch.
#[tokio::test]
async fn reload_rejects_invalid_enum_values() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let running = start_with(vec![LifecycleSubscriber::new(observed.clone())]).await;
    for body in [json!({"scope": "team"}), json!({"types": ["hooks"]})] {
        let (status, response) = request(
            running.address,
            "POST",
            "/api/v2/server/reload",
            Some(body),
            Some(AUTH),
        )
        .await;
        assert_eq!(status, 422, "{response}");
    }
    let dispatched = reloads(&observed.lock().unwrap()).len();
    stop(running).await;

    assert_eq!(dispatched, 0, "invalid enums must not dispatch");
}

/// SDV for null reload types.
///
/// # Brief
/// POST `{"types":null}`; expect 422 and no dispatch.
#[tokio::test]
async fn reload_rejects_null_types_with_422() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let running = start_with(vec![LifecycleSubscriber::new(observed.clone())]).await;
    let (status, body) = request(
        running.address,
        "POST",
        "/api/v2/server/reload",
        Some(json!({"types": null})),
        Some(AUTH),
    )
    .await;
    let dispatched = reloads(&observed.lock().unwrap()).len();
    stop(running).await;

    assert_eq!(status, 422, "{body}");
    assert_eq!(dispatched, 0, "null types must not dispatch");
}

/// SDV for reload query forwarding.
///
/// # Brief
/// POST with a whitespace-wrapped directory, a workspace and project scope;
/// assert the subscriber receives the trimmed values.
#[tokio::test]
async fn reload_passes_scope_directory_and_workspace() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let running = start_with(vec![LifecycleSubscriber::new(observed.clone())]).await;
    let (status, body) = request(
        running.address,
        "POST",
        "/api/v1/server/reload?directory=%20D%3A%2Fworkspace%2Fmissing%20&workspace=ws-1",
        Some(json!({"scope": "project", "types": ["skills"]})),
        Some(AUTH),
    )
    .await;
    let records = reloads(&observed.lock().unwrap());
    stop(running).await;

    assert_eq!(status, 200, "{body}");
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].scope, ReloadScope::Project, "{records:?}");
    assert_eq!(
        records[0].directory,
        Some(PathBuf::from("D:/workspace/missing")),
        "{records:?}"
    );
    assert_eq!(records[0].workspace, Some("ws-1".to_owned()), "{records:?}");
}

/// SDV for summing multiple reload participants.
///
/// # Brief
/// Two subscribers answer `skills` with success 1 and success 2 plus an error;
/// assert the summed result and status 200.
#[tokio::test]
async fn reload_sums_multiple_participants_per_type() {
    let first = Arc::new(Mutex::new(Vec::new()));
    let second = Arc::new(Mutex::new(Vec::new()));
    let subscribers = vec![
        LifecycleSubscriber::new(first.clone()).with_reload_policy(ReloadPolicy::Fixed(
            ReloadPartResult {
                success: 1,
                ..ReloadPartResult::default()
            },
        )),
        LifecycleSubscriber::new(second.clone()).with_reload_policy(ReloadPolicy::Fixed(
            ReloadPartResult {
                success: 2,
                errors: vec!["late".to_owned()],
                ..ReloadPartResult::default()
            },
        )),
    ];
    let running = start_with(subscribers).await;
    let (status, body) = request(
        running.address,
        "POST",
        "/api/v2/server/reload",
        Some(json!({"types": ["skills"]})),
        Some(AUTH),
    )
    .await;
    let first_calls = reloads(&first.lock().unwrap()).len();
    let second_calls = reloads(&second.lock().unwrap()).len();
    stop(running).await;

    assert_eq!(status, 200, "{body}");
    assert_eq!(body["results"]["skills"]["success"], 3, "{body}");
    assert_eq!(body["results"]["skills"]["failed"], 0, "{body}");
    assert_eq!(
        body["results"]["skills"]["errors"],
        json!(["late"]),
        "{body}"
    );
    assert_eq!(first_calls, 1);
    assert_eq!(second_calls, 1);
}

/// SDV for the all-failed reload status.
///
/// # Brief
/// Request `mcp` only; the participant reports a failure; expect 500 and the
/// result row.
#[tokio::test]
async fn reload_maps_all_failures_to_500() {
    let running = start().await;
    let (status, body) = request(
        running.address,
        "POST",
        "/api/v2/server/reload",
        Some(json!({"types": ["mcp"]})),
        Some(AUTH),
    )
    .await;
    stop(running).await;

    assert_eq!(status, 500, "{body}");
    assert_eq!(body["results"]["mcp"]["failed"], 1, "{body}");
    assert_eq!(body["results"]["mcp"]["success"], 0, "{body}");
}

/// SDV for the v1 and v2 reload routes.
///
/// # Brief
/// Reload `skills` through v1 and v2; both return 200 and dispatch the same
/// event name.
#[tokio::test]
async fn reload_v1_route_forwards_like_v2() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let running = start_with(vec![LifecycleSubscriber::new(observed.clone())]).await;
    for path in ["/api/v1/server/reload", "/api/v2/server/reload"] {
        let (status, body) = request(
            running.address,
            "POST",
            path,
            Some(json!({"types": ["skills"]})),
            Some(AUTH),
        )
        .await;
        assert_eq!(status, 200, "{path}: {body}");
    }
    let records = reloads(&observed.lock().unwrap());
    stop(running).await;

    assert_eq!(records.len(), 2, "{records:?}");
    assert!(
        records
            .iter()
            .all(|record| record.event == "server.reload.requested"),
        "{records:?}"
    );
}

/// SDV for concurrent reload exclusion.
///
/// # Brief
/// Block the first reload in a subscriber; assert the second request gets 409
/// and the first request completes with 200.
#[tokio::test]
async fn reload_conflicts_while_another_reload_is_in_progress() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let gate = Arc::new(tokio::sync::Notify::new());
    let running = start_with(vec![
        LifecycleSubscriber::new(observed.clone()).with_reload_gate(gate.clone()),
    ])
    .await;
    let address = running.address;
    let first = tokio::spawn(async move {
        request(
            address,
            "POST",
            "/api/v1/server/reload",
            Some(json!({"types": ["skills"]})),
            Some(AUTH),
        )
        .await
    });
    timeout(DEADLINE, async {
        loop {
            let blocked = reloads(&observed.lock().unwrap())
                .iter()
                .any(|record| record.target == ReloadType::Skills);
            if blocked {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();

    let (status, body) = request(
        running.address,
        "POST",
        "/api/v2/server/reload",
        Some(json!({"types": ["mcp"]})),
        Some(AUTH),
    )
    .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["code"], "active_prompt_conflict", "{body}");
    assert_eq!(
        body["type"], "https://codeagent/errors/active_prompt_conflict",
        "{body}"
    );

    gate.notify_one();
    let (status, body) = timeout(DEADLINE, first).await.unwrap().unwrap();
    stop(running).await;
    assert_eq!(status, 200, "{body}");
}

/// SDV for callback failure reporting and lock release.
///
/// # Brief
/// Two responders answer `commands`, one successfully and one with a callback
/// error; expect the type to fail as a whole with 500, then reload `skills`
/// expecting 200 to prove the lock was released.
#[tokio::test]
async fn reload_reports_a_failed_participant_callback() {
    let success = Arc::new(Mutex::new(Vec::new()));
    let failing = Arc::new(Mutex::new(Vec::new()));
    let subscribers = vec![
        LifecycleSubscriber::new(success.clone()).with_reload_policy(ReloadPolicy::Fixed(
            ReloadPartResult {
                success: 1,
                ..ReloadPartResult::default()
            },
        )),
        LifecycleSubscriber::new(failing.clone()),
    ];
    let running = start_with(subscribers).await;
    let (status, body) = request(
        running.address,
        "POST",
        "/api/v2/server/reload",
        Some(json!({"types": ["commands"]})),
        Some(AUTH),
    )
    .await;
    assert_eq!(status, 500, "{body}");
    assert_eq!(body["results"]["commands"]["failed"], 1, "{body}");
    assert_eq!(body["results"]["commands"]["success"], 0, "{body}");
    assert_eq!(
        body["results"]["commands"]["errors"],
        json!(["reload participant callback failed: boom"]),
        "{body}"
    );

    let (status, body) = request(
        running.address,
        "POST",
        "/api/v2/server/reload",
        Some(json!({"types": ["skills"]})),
        Some(AUTH),
    )
    .await;
    stop(running).await;
    assert_eq!(status, 200, "lock must be released: {body}");
}

/// SDV for dispose authorization.
///
/// # Brief
/// POST without `Authorization`; expect the Core standard 401 body and no dispatch.
#[tokio::test]
async fn dispose_requires_write_authorization() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let running = start_with(vec![LifecycleSubscriber::new(observed.clone())]).await;
    let (status, body) = request(
        running.address,
        "POST",
        "/api/v1/instance/dispose",
        None,
        None,
    )
    .await;
    let dispatched = disposes(&observed.lock().unwrap()).len();
    stop(running).await;

    assert_eq!(status, 401, "{body}");
    assert_eq!(body["code"], "permission_denied", "{body}");
    assert_eq!(body["detail"], "Bearer token required", "{body}");
    assert_eq!(
        body["type"], "https://codeagent/errors/permission_denied",
        "{body}"
    );
    assert_eq!(dispatched, 0, "unauthorized dispose must not dispatch");
}

/// SDV for dispose event forwarding.
///
/// # Brief
/// POST with an explicit directory; assert the subscriber receives it and the
/// response is `true`.
#[tokio::test]
async fn dispose_dispatches_event_and_returns_true() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let running = start_with(vec![LifecycleSubscriber::new(observed.clone())]).await;
    let (status, body) = request(
        running.address,
        "POST",
        "/api/v2/instance/dispose?directory=D%3A%2Fworkspace%2Fdemo",
        None,
        Some(AUTH),
    )
    .await;
    let records = disposes(&observed.lock().unwrap());
    stop(running).await;

    assert_eq!(status, 200, "{body}");
    assert_eq!(body, json!(true));
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].event, "server.instance.dispose.requested");
    assert_eq!(
        records[0].directory,
        Some(PathBuf::from("D:/workspace/demo")),
        "{records:?}"
    );
}

/// SDV for the builtin session-side dispose subscriber.
///
/// # Brief
/// Create a session, dispose its directory, then assert the session is still
/// readable: the subscriber only aborts active runs and never closes sessions.
#[tokio::test]
async fn dispose_keeps_target_sessions_open() {
    let running = start().await;
    let (status, session) = request(
        running.address,
        "POST",
        "/api/v1/session",
        Some(json!({})),
        Some(AUTH),
    )
    .await;
    assert_eq!(status, 200, "{session}");
    let directory = session["directory"].as_str().expect("session directory");
    let session_id = session["id"].as_str().expect("session id");
    let (status, body) = request(
        running.address,
        "POST",
        &format!(
            "/api/v1/instance/dispose?directory={}",
            encode_path(&directory.replace('\\', "/"))
        ),
        None,
        Some(AUTH),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body, json!(true));
    let (status, after) = request(
        running.address,
        "GET",
        &format!("/api/v1/session/{session_id}"),
        None,
        Some(AUTH),
    )
    .await;
    stop(running).await;

    assert_eq!(status, 200, "session must stay readable: {after}");
    assert_eq!(after["id"], json!(session_id), "{after}");
}

fn encode_path(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// SDV for the dispose directory fallback.
///
/// # Brief
/// POST with `directory=` and a blank `workspace`; assert the subscriber
/// receives the process working directory and no workspace.
#[tokio::test]
async fn dispose_without_directory_uses_working_directory() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let running = start_with(vec![LifecycleSubscriber::new(observed.clone())]).await;
    let (status, body) = request(
        running.address,
        "POST",
        "/api/v1/instance/dispose?directory=&workspace=%20%20",
        None,
        Some(AUTH),
    )
    .await;
    let records = disposes(&observed.lock().unwrap());
    stop(running).await;

    assert_eq!(status, 200, "{body}");
    assert_eq!(body, json!(true));
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(
        records[0].directory,
        std::env::current_dir().ok(),
        "{records:?}"
    );
    assert_eq!(records[0].workspace, None, "{records:?}");
}

/// SDV for dispose workspace forwarding.
///
/// # Brief
/// POST with `workspace=ws-1`; assert the event carries the workspace.
#[tokio::test]
async fn dispose_passes_workspace_in_event() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let running = start_with(vec![LifecycleSubscriber::new(observed.clone())]).await;
    let (status, body) = request(
        running.address,
        "POST",
        "/api/v1/instance/dispose?directory=D%3A%2Fworkspace%2Fdemo&workspace=ws-1",
        None,
        Some(AUTH),
    )
    .await;
    let records = disposes(&observed.lock().unwrap());
    stop(running).await;

    assert_eq!(status, 200, "{body}");
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].workspace, Some("ws-1".to_owned()), "{records:?}");
}

/// SDV for summing dispose participants.
///
/// # Brief
/// Two subscribers report aborted and closed sessions; each receives one
/// dispatch and the response stays `true`.
#[tokio::test]
async fn dispose_sums_participant_results() {
    let first = Arc::new(Mutex::new(Vec::new()));
    let second = Arc::new(Mutex::new(Vec::new()));
    let subscribers = vec![
        LifecycleSubscriber::new(first.clone()).with_dispose_policy(DisposePolicy::Aborted(1)),
        LifecycleSubscriber::new(second.clone()).with_dispose_policy(DisposePolicy::Closed(2)),
    ];
    let running = start_with(subscribers).await;
    let (status, body) = request(
        running.address,
        "POST",
        "/api/v2/instance/dispose?directory=D%3A%2Fworkspace%2Fdemo",
        None,
        Some(AUTH),
    )
    .await;
    let first_calls = disposes(&first.lock().unwrap()).len();
    let second_calls = disposes(&second.lock().unwrap()).len();
    stop(running).await;

    assert_eq!(status, 200, "{body}");
    assert_eq!(body, json!(true));
    assert_eq!(first_calls, 1);
    assert_eq!(second_calls, 1);
}

/// SDV for dispose without subscribers.
///
/// # Brief
/// POST dispose with no subscriber mounted; expect 200 and `true`.
#[tokio::test]
async fn dispose_without_participant_returns_true() {
    let running = start_with(Vec::new()).await;
    let (status, body) = request(
        running.address,
        "POST",
        "/api/v1/instance/dispose?directory=D%3A%2Fworkspace%2Fdemo",
        None,
        Some(AUTH),
    )
    .await;
    stop(running).await;

    assert_eq!(status, 200, "{body}");
    assert_eq!(body, json!(true));
}

/// SDV for dispose without a bound lifecycle context.
///
/// # Brief
/// Build the router with a default `ServerState`; dispose must skip dispatch and
/// still return 200 `true`.
#[tokio::test]
async fn dispose_without_lifecycle_context_returns_true() {
    use axum::{body::Body, http::Request, http::StatusCode};
    use tower::ServiceExt;

    let app = core_bootstrap::router(core_bootstrap::ServerState::default());
    let response = ServiceExt::oneshot(
        app,
        Request::builder()
            .method("POST")
            .uri("/api/v1/instance/dispose")
            .header("content-type", "application/json")
            .body(Body::empty())
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), json!(true));
}

/// SDV for dispose when a participant callback fails.
///
/// # Brief
/// The subscriber callback fails; assert 200 `true` and that the disposed
/// event is still published.
#[tokio::test]
async fn dispose_returns_true_when_participant_callback_fails() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let subscriber =
        LifecycleSubscriber::new(observed.clone()).with_dispose_policy(DisposePolicy::Fail);
    let running = start_with(vec![subscriber]).await;
    let (mut stream, mut buffer) = connect_sse(running.address, "/api/v1/global/event").await;
    let (status, body) = request(
        running.address,
        "POST",
        "/api/v2/instance/dispose?directory=D%3A%2Fworkspace%2Fdemo",
        None,
        Some(AUTH),
    )
    .await;
    let event = read_sse_message(&mut stream, &mut buffer, "server.instance.disposed").await;
    stop(running).await;

    assert_eq!(status, 200, "{body}");
    assert_eq!(body, json!(true));
    assert_eq!(event["type"], "server.instance.disposed", "{event}");
}

/// SDV for the disposed SSE event payload on the global stream.
///
/// # Brief
/// Subscribe to the global stream, dispose a directory; assert the event
/// carries the directory and reason but no workspace. The SSE bus publishes
/// `server.instance.disposed` as a process-level event that only the global
/// stream carries.
#[tokio::test]
async fn dispose_publishes_instance_disposed_event() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let running = start_with(vec![LifecycleSubscriber::new(observed.clone())]).await;
    let (mut stream, mut buffer) = connect_sse(running.address, "/api/v1/global/event").await;
    let (status, body) = request(
        running.address,
        "POST",
        "/api/v1/instance/dispose?directory=D%3A%2Fworkspace%2Fdemo",
        None,
        Some(AUTH),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let event = read_sse_message(&mut stream, &mut buffer, "server.instance.disposed").await;
    stop(running).await;

    assert_eq!(event["type"], "server.instance.disposed", "{event}");
    assert_eq!(
        event["properties"]["directory"],
        json!("D:/workspace/demo"),
        "{event}"
    );
    assert_eq!(
        event["properties"]["reason"],
        json!("instance.dispose"),
        "{event}"
    );
    assert!(event["properties"].get("workspace").is_none(), "{event}");
}

/// SDV for the global-only routing of the disposed event.
///
/// # Brief
/// Subscribe to an instance stream and the global stream, dispose a directory;
/// assert the global stream carries the event while the instance stream does
/// not receive it.
#[tokio::test]
async fn dispose_event_is_not_delivered_to_instance_streams() {
    let running = start().await;
    let (mut instance_stream, mut instance_buffer) = connect_sse(
        running.address,
        "/api/v1/event?directory=D%3A%2Fworkspace%2Fdemo",
    )
    .await;
    let _ = read_sse_event(
        &mut instance_stream,
        &mut instance_buffer,
        "server.connected",
    )
    .await;
    let (mut global_stream, mut global_buffer) =
        connect_sse(running.address, "/api/v1/global/event").await;

    let (status, body) = request(
        running.address,
        "POST",
        "/api/v1/instance/dispose?directory=D%3A%2Fworkspace%2Fdemo",
        None,
        Some(AUTH),
    )
    .await;
    assert_eq!(status, 200, "{body}");

    let event = read_sse_message(
        &mut global_stream,
        &mut global_buffer,
        "server.instance.disposed",
    )
    .await;
    assert_eq!(
        event["properties"]["directory"],
        json!("D:/workspace/demo"),
        "{event}"
    );

    let mut chunk = [0u8; 1024];
    if let Ok(read) = timeout(Duration::from_millis(400), instance_stream.read(&mut chunk)).await {
        let read = read.unwrap();
        instance_buffer.extend_from_slice(&chunk[..read]);
        let text = String::from_utf8_lossy(&instance_buffer);
        assert!(
            !text.contains("server.instance.disposed"),
            "instance stream must not receive the process-level disposed event: {text}"
        );
    }
    stop(running).await;
}

/// SDV for the disposed event workspace field.
///
/// # Brief
/// Subscribe to the global stream, dispose with a workspace; assert the event
/// carries `properties.workspace`.
#[tokio::test]
async fn dispose_publishes_workspace_in_event() {
    let running = start().await;
    let (mut stream, mut buffer) = connect_sse(running.address, "/api/v1/global/event").await;
    let (status, body) = request(
        running.address,
        "POST",
        "/api/v1/instance/dispose?directory=D%3A%2Fworkspace%2Fdemo&workspace=ws-1",
        None,
        Some(AUTH),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let event = read_sse_message(&mut stream, &mut buffer, "server.instance.disposed").await;
    stop(running).await;

    assert_eq!(event["properties"]["workspace"], json!("ws-1"), "{event}");
}

/// Reads the next `message` frame whose payload `type` matches. Global frames
/// wrap the payload; instance frames carry it at the top level.
async fn read_sse_message(stream: &mut TcpStream, buffer: &mut Vec<u8>, expected: &str) -> Value {
    timeout(DEADLINE, async {
        let mut chunk = [0u8; 4096];
        loop {
            let text = String::from_utf8_lossy(buffer);
            for frame in text.split("\n\n") {
                if !frame
                    .lines()
                    .any(|line| line == format!("event: {expected}"))
                {
                    continue;
                }
                let Some(data) = frame.lines().find_map(|line| line.strip_prefix("data: ")) else {
                    continue;
                };
                let value: Value = serde_json::from_str(data).expect("SSE data must be JSON");
                let payload = value
                    .get("payload")
                    .cloned()
                    .unwrap_or_else(|| value.clone());
                if payload["type"] == expected {
                    return payload;
                }
            }
            let read = stream.read(&mut chunk).await.unwrap();
            assert!(read > 0, "SSE stream closed before {expected}");
            buffer.extend_from_slice(&chunk[..read]);
        }
    })
    .await
    .unwrap_or_else(|_| panic!("SSE did not deliver {expected}"))
}

/// Opens an instance stream and returns once the response headers arrived, so
/// the subscription is live before the caller triggers the event.
async fn connect_sse(address: SocketAddr, path: &str) -> (TcpStream, Vec<u8>) {
    timeout(DEADLINE, async {
        let mut stream = TcpStream::connect(address).await.unwrap();
        let message = format!(
            "GET {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {AUTH}\r\nAccept: text/event-stream\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(message.as_bytes()).await.unwrap();
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let read = stream.read(&mut chunk).await.unwrap();
            assert!(read > 0, "SSE stream closed before headers");
            buffer.extend_from_slice(&chunk[..read]);
            if let Some(headers_end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&buffer[..headers_end]).to_string();
                assert!(
                    headers.starts_with("HTTP/1.1 200"),
                    "SSE stream rejected: {headers}"
                );
                return (stream, buffer[headers_end + 4..].to_vec());
            }
        }
    })
    .await
    .expect("SSE stream did not open")
}

async fn read_sse_event(stream: &mut TcpStream, buffer: &mut Vec<u8>, expected: &str) -> Value {
    timeout(DEADLINE, async {
        let mut chunk = [0u8; 4096];
        loop {
            let text = String::from_utf8_lossy(buffer);
            for frame in text.split("\n\n") {
                if frame
                    .lines()
                    .any(|line| line == format!("event: {expected}"))
                {
                    let data = frame
                        .lines()
                        .find_map(|line| line.strip_prefix("data: "))
                        .unwrap_or_else(|| panic!("SSE frame without data: {frame}"));
                    return serde_json::from_str(data).expect("SSE data must be JSON");
                }
            }
            let read = stream.read(&mut chunk).await.unwrap();
            assert!(read > 0, "SSE stream closed before {expected}");
            buffer.extend_from_slice(&chunk[..read]);
        }
    })
    .await
    .unwrap_or_else(|_| panic!("SSE did not deliver {expected}"))
}
/// SDV for the reload completion event.
///
/// # Brief
/// Reload with one successful and one failing type; assert the global stream
/// receives `server.reloaded` carrying scope, types, results and the target.
#[tokio::test]
async fn reload_publishes_reloaded_event_after_partial_success() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let running = start_with(vec![LifecycleSubscriber::new(observed.clone())]).await;
    let (mut stream, mut buffer) = connect_sse(running.address, "/api/v1/global/event").await;
    let (status, body) = request(
        running.address,
        "POST",
        "/api/v1/server/reload?directory=D%3A%2Fworkspace%2Fdemo&workspace=ws-1",
        Some(json!({"scope": "project", "types": ["skills", "mcp"]})),
        Some(AUTH),
    )
    .await;
    assert_eq!(status, 207, "{body}");
    let event = read_sse_message(&mut stream, &mut buffer, "server.reloaded").await;
    stop(running).await;

    let properties = &event["properties"];
    assert_eq!(properties["scope"], json!("project"), "{event}");
    assert_eq!(properties["types"], json!(["skills", "mcp"]), "{event}");
    assert_eq!(properties["results"]["skills"]["success"], 1, "{event}");
    assert_eq!(properties["results"]["mcp"]["failed"], 1, "{event}");
    assert_eq!(
        properties["directory"],
        json!("D:/workspace/demo"),
        "{event}"
    );
    assert_eq!(properties["workspace"], json!("ws-1"), "{event}");
}

/// SDV for the reload completion event on total failure.
///
/// # Brief
/// Reload where every type fails; assert no `server.reloaded` reaches the
/// global stream because no asset changed.
#[tokio::test]
async fn reload_does_not_publish_reloaded_event_when_all_types_fail() {
    let running = start().await;
    let (mut stream, mut buffer) = connect_sse(running.address, "/api/v1/global/event").await;
    let _ = read_sse_event(&mut stream, &mut buffer, "server.connected").await;
    let (status, body) = request(
        running.address,
        "POST",
        "/api/v1/server/reload",
        Some(json!({"types": ["mcp"]})),
        Some(AUTH),
    )
    .await;
    assert_eq!(status, 500, "{body}");

    let mut chunk = [0u8; 1024];
    if let Ok(read) = timeout(Duration::from_millis(400), stream.read(&mut chunk)).await {
        let read = read.unwrap();
        buffer.extend_from_slice(&chunk[..read]);
        let text = String::from_utf8_lossy(&buffer);
        assert!(
            !text.contains("server.reloaded"),
            "a fully failed reload must not publish server.reloaded: {text}"
        );
    }
    stop(running).await;
}
