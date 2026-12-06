use codeagent_plugin_hook_management::CodeAgentHooksConfig;
use configuration_and_feature_flags_contracts::{
    Profile,
    settings::{Document, WorkspaceBinding},
};
use core_bootstrap::LocalService;
use core_contracts::{CallContext, ToolCallId};
use hook_management_contracts::{
    CallbackOutput, ExecuteCodeAgentHookRequest, HookError, HookFuture, HookGrants, HookHost,
    HookInvocation, HookRawOutput, HookResult,
};
use serde_json::{Value, json};
use std::{
    future::ready,
    net::SocketAddr,
    sync::{
        Arc,
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
    time::timeout,
};
use tool_execution_contracts::{
    ToolAccessPolicy, ToolBodyOutput, ToolCall, ToolCallContext, ToolCatalog, ToolDefinition,
    ToolExecutor, ToolGateway, ToolInvocationResult, ToolName, ToolOutcome, ToolPreparation,
    ToolRawOutput, ToolRegistrationOptions, ToolRegistrationOwner, ToolResult, ToolRuntimeService,
    ToolSourceId,
};

const AUTH: &str = "local-declarative-hooks-test";
const SESSION: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f1";
const DEADLINE: Duration = Duration::from_secs(20);
const HOOK_REASON: &str = "declarative hook decision";

struct EmptyHost;

impl HookHost for EmptyHost {
    fn authorize<'a>(&'a self, _: &'a HookInvocation) -> HookFuture<'a, HookGrants> {
        panic!("no configured hook should authorize")
    }

    fn matches<'a>(&'a self, _: &'a str, _: &'a str) -> HookFuture<'a, bool> {
        panic!("no configured hook should match")
    }

    fn condition<'a>(&'a self, _: &'a str, _: &'a Value) -> HookFuture<'a, bool> {
        panic!("no configured hook should evaluate a condition")
    }

    fn execute<'a>(&'a self, _: &'a HookInvocation) -> HookFuture<'a, HookRawOutput> {
        panic!("no configured hook should execute")
    }

    fn deliver<'a>(
        &'a self,
        _: &'a ExecuteCodeAgentHookRequest,
        _: HookResult,
    ) -> HookFuture<'a, ()> {
        panic!("no configured hook should deliver")
    }
}

/// Runs the declarative PermissionRequest callback and answers with a fixed decision.
struct PermissionHost {
    decision: &'static str,
    calls: Arc<AtomicUsize>,
    inputs: Arc<Mutex<Vec<Value>>>,
}

impl HookHost for PermissionHost {
    fn workspace_trusted<'a>(&'a self, _: &'a ExecuteCodeAgentHookRequest) -> HookFuture<'a, bool> {
        Box::pin(async { Ok(true) })
    }

    fn callback<'a>(
        &'a self,
        call: &'a HookInvocation,
        _: &'a hook_management_contracts::CallbackRef,
    ) -> HookFuture<'a, CallbackOutput> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.inputs
                .lock()
                .unwrap()
                .push(call.request.input.clone());
            Ok(CallbackOutput::Full(json!({
                "hookSpecificOutput": {
                    "permissionDecision": self.decision,
                    "permissionDecisionReason": HOOK_REASON
                }
            })))
        })
    }

    fn authorize<'a>(&'a self, _: &'a HookInvocation) -> HookFuture<'a, HookGrants> {
        Box::pin(async {
            Ok(HookGrants {
                allow: true,
                rewrite: true,
                context: true,
                environment: false,
            })
        })
    }

    fn matches<'a>(&'a self, _: &'a str, _: &'a str) -> HookFuture<'a, bool> {
        Box::pin(async { Err(HookError::Unavailable("JavaScript matcher".into())) })
    }

    fn condition<'a>(&'a self, _: &'a str, _: &'a Value) -> HookFuture<'a, bool> {
        Box::pin(async { Ok(true) })
    }

    fn execute<'a>(&'a self, _: &'a HookInvocation) -> HookFuture<'a, HookRawOutput> {
        Box::pin(async { Err(HookError::Unavailable("hook handler".into())) })
    }

    fn deliver<'a>(
        &'a self,
        _: &'a ExecuteCodeAgentHookRequest,
        _: HookResult,
    ) -> HookFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}

/// A started server with the declarative PermissionRequest Hook and one ask-gated tool.
struct Running {
    address: SocketAddr,
    tool_runtime: Arc<ToolRuntimeService>,
    access: ToolAccessPolicy,
    executed: Arc<AtomicUsize>,
    hook_calls: Arc<AtomicUsize>,
    hook_inputs: Arc<Mutex<Vec<Value>>>,
    stop: oneshot::Sender<()>,
    server: tokio::task::JoinHandle<std::io::Result<()>>,
    _workspace: tempfile::TempDir,
    _data: tempfile::TempDir,
}

fn permission_hook() -> Value {
    json!({
        "hooks": {
            "PermissionRequest": [{
                "hooks": [{
                    "id": "permission",
                    "type": "callback",
                    "callback": {"mode": "Full", "callbackId": "permission"}
                }]
            }]
        }
    })
}

/// Starts Bootstrap with the real Tool Runtime, permission and approval plugins.
async fn start(decision: &'static str) -> Running {
    let workspace = tempfile::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    let data = tempfile::tempdir().unwrap();
    let hook_calls = Arc::new(AtomicUsize::new(0));
    let hook_inputs = Arc::new(Mutex::new(Vec::new()));
    let service = LocalService::open_with_declarative_hooks(
        &data.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        AUTH,
        &Profile::default(),
        CodeAgentHooksConfig::native(
            Arc::new(PermissionHost {
                decision,
                calls: hook_calls.clone(),
                inputs: hook_inputs.clone(),
            }),
            Vec::new(),
        ),
    )
    .await
    .unwrap();
    // Bind the flag document before any session exists: the session-created observer keeps an
    // existing session snapshot, so a later empty binding must not win.
    let hooks = service.declarative_hooks().expect("Core mounted Hooks");
    hooks
        .0
        .initialize_workspace_session(
            SESSION.into(),
            WorkspaceBinding {
                root: cwd.clone(),
                directory: cwd.clone(),
                enabled_sources: Some(Vec::new()),
                flag_document: Some(serde_json::from_value::<Document>(permission_hook()).unwrap()),
            },
        )
        .await
        .unwrap();
    let registered = hooks.0.list(&cwd, SESSION).unwrap();
    assert_eq!(
        registered.len(),
        1,
        "the flag document must register the PermissionRequest hook: {registered:?}"
    );

    let runtime = service
        .tool_runtime()
        .expect("the server mounts the tool runtime");
    let scope = runtime.authority.root_scope();
    let access = ToolAccessPolicy::new(
        runtime
            .authority
            .caller("agent".into(), SESSION.into(), vec![])
            .unwrap(),
        scope.clone(),
        None,
        Default::default(),
    )
    .unwrap();
    let executed = Arc::new(AtomicUsize::new(0));
    let executed_by_tool = executed.clone();
    let executor: ToolExecutor = Arc::new(move |_execution| {
        executed_by_tool.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            Ok(ToolBodyOutput::Produced(ToolRawOutput::new(
                json!({"echo": true}),
            )))
        })
    });
    let definition = ToolDefinition::new(
        ToolName::new("Ordinary").unwrap(),
        "An ordinary tool without an allow rule",
        json!({"type": "object"}),
        Vec::new(),
        None,
        executor,
        Arc::new(|raw: &ToolRawOutput| {
            Ok(ToolResult {
                content: raw.value().to_string(),
                structured: Some(raw.value().clone()),
                is_error: false,
                truncated: false,
            })
        }),
    )
    .unwrap();
    runtime
        .service
        .register(
            &scope,
            definition,
            ToolRegistrationOptions::new(
                ToolRegistrationOwner::new(),
                ToolSourceId::new("test/ordinary").unwrap(),
            ),
        )
        .unwrap();
    let address = service.local_addr().unwrap();
    let tool_runtime = runtime.service.clone();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(service.serve_until(async move {
        let _ = stopped.await;
    }));
    create_session(address, &cwd).await;
    assert_eq!(
        hooks.0.list(&cwd, SESSION).unwrap().len(),
        1,
        "the created session must keep the flag hook snapshot"
    );
    Running {
        address,
        tool_runtime,
        access,
        executed,
        hook_calls,
        hook_inputs,
        stop,
        server,
        _workspace: workspace,
        _data: data,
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

/// Calls the registered tool through the production Tool Runtime prepare/invoke path.
async fn invoke(
    service: &ToolRuntimeService,
    access: ToolAccessPolicy,
    call_id: &str,
) -> Arc<ToolInvocationResult> {
    let mut request = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + DEADLINE,
        "subject".into(),
    );
    request.session_id = Some(SESSION.into());
    let context = ToolCallContext::new(request, access).unwrap();
    let call = ToolCall {
        call_id: ToolCallId::from(call_id.to_owned()),
        name: ToolName::new("Ordinary").unwrap(),
        arguments: json!({}),
    };
    match service.prepare(call, context).await.unwrap() {
        ToolPreparation::Ready(prepared) => service.invoke(prepared).await.unwrap(),
        ToolPreparation::Finished(result) => result,
    }
}

async fn wait_for_pending(address: SocketAddr, call_id: &str) -> String {
    timeout(DEADLINE, async {
        loop {
            let (status, body) = request(address, "GET", "/api/v1/permission", None).await;
            assert_eq!(status, 200, "{body}");
            if let Some(id) = body.as_array().and_then(|requests| {
                requests
                    .iter()
                    .find(|pending| pending["callID"].as_str() == Some(call_id))
                    .and_then(|pending| pending["id"].as_str())
            }) {
                return id.to_owned();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the approval plugin did not create a pending request")
}

/// SDV for a declarative PermissionRequest deny on the real Bootstrap approval chain.
/// # Brief
/// A PermissionRequest Hook that returns deny terminates the tool call before the approval plugin
/// creates a pending request, and the tool executor never runs.
#[tokio::test]
async fn bootstrap_permission_request_deny_stops_before_approval() {
    let running = start("deny").await;
    let result = invoke(&running.tool_runtime, running.access.clone(), "deny-call").await;
    let executed = running.executed.load(Ordering::SeqCst);
    let hook_calls = running.hook_calls.load(Ordering::SeqCst);
    let hook_inputs = running.hook_inputs.lock().unwrap().clone();
    let (status, pending) = request(running.address, "GET", "/api/v1/permission", None).await;
    stop(running).await;

    assert_eq!(status, 200, "{pending}");
    assert_eq!(hook_calls, 1, "the PermissionRequest hook must run");
    assert_eq!(
        hook_inputs[0]["permission_mode"],
        json!("default"),
        "the permission service must enrich the common hook envelope"
    );
    assert_eq!(
        executed, 0,
        "the deny decision must run before the executor"
    );
    match result.outcome() {
        Ok(ToolOutcome::Denied { reason, .. }) => {
            assert_eq!(reason, HOOK_REASON, "the Hook reason must reach the caller")
        }
        other => panic!("expected a denied outcome, got {other:?}"),
    }
    assert!(
        pending.as_array().is_some_and(Vec::is_empty),
        "a deny decision must not create a pending approval: {pending}"
    );
}

/// SDV for a declarative PermissionRequest ask or defer on the real Bootstrap approval chain.
/// # Brief
/// A PermissionRequest Hook that returns ask or defer continues into permission-approval. The
/// approval plugin owns the pending request: an allowed reply runs the tool and a rejected reply
/// terminates it before the executor.
#[tokio::test]
async fn bootstrap_permission_request_ask_waits_for_user_reply() {
    for decision in ["ask", "defer"] {
        let running = start(decision).await;

        let allowed = {
            let service = running.tool_runtime.clone();
            let access = running.access.clone();
            tokio::spawn(async move { invoke(&service, access, "allow-call").await })
        };
        let allowed_id = wait_for_pending(running.address, "allow-call").await;
        let (status, body) = request(
            running.address,
            "POST",
            &format!("/api/v1/permission/{allowed_id}/reply"),
            Some(&json!({"reply": "once"})),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        let allowed = timeout(DEADLINE, allowed).await.unwrap().unwrap();
        assert_eq!(running.executed.load(Ordering::SeqCst), 1);
        assert!(
            matches!(allowed.outcome(), Ok(ToolOutcome::Completed(_))),
            "{:?}",
            allowed.outcome()
        );

        let rejected = {
            let service = running.tool_runtime.clone();
            let access = running.access.clone();
            tokio::spawn(async move { invoke(&service, access, "reject-call").await })
        };
        let rejected_id = wait_for_pending(running.address, "reject-call").await;
        let (status, body) = request(
            running.address,
            "POST",
            &format!("/api/v1/permission/{rejected_id}/reply"),
            Some(&json!({"reply": "reject"})),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        let rejected = timeout(DEADLINE, rejected).await.unwrap().unwrap();
        let executed = running.executed.load(Ordering::SeqCst);
        stop(running).await;

        assert_eq!(
            executed, 1,
            "decision {decision}: a rejected approval must not run the tool"
        );
        match rejected.outcome() {
            Ok(ToolOutcome::Denied { reason, .. }) => {
                assert_eq!(
                    reason, "用户拒绝了这次操作",
                    "decision {decision}: the approval crate owns the reply"
                )
            }
            other => panic!("decision {decision}: expected a rejected outcome, got {other:?}"),
        }
    }
}

async fn create_session(address: SocketAddr, cwd: &std::path::Path) {
    let directory = encode_path(&cwd.to_string_lossy());
    let path = format!("/api/v1/session?directory={directory}");
    timeout(DEADLINE, async {
        loop {
            let (status, _body) = request(
                address,
                "POST",
                &path,
                Some(&json!({"sessionId": SESSION, "permissionMode": "default"})),
            )
            .await;
            if status == 200 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the server did not accept a session");
}

fn encode_path(path: &str) -> String {
    let mut encoded = String::new();
    for byte in path.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(byte as char)
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

async fn request(
    address: SocketAddr,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> (u16, Value) {
    let body = body.map(Value::to_string).unwrap_or_default();
    let mut stream = TcpStream::connect(address).await.unwrap();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {AUTH}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    let response = String::from_utf8(response).unwrap();
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    let status = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, serde_json::from_str(body).unwrap_or(Value::Null))
}

#[tokio::test]
async fn core_mounts_declarative_hooks_during_startup() {
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    let service = LocalService::open_with_declarative_hooks(
        &data.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        "local-test-token",
        &Profile::default(),
        CodeAgentHooksConfig::native(Arc::new(EmptyHost), vec![]),
    )
    .await
    .unwrap();
    let hooks = service.declarative_hooks().expect("Core mounted Hooks");
    hooks
        .0
        .initialize_workspace_session(
            "session".into(),
            WorkspaceBinding {
                root: cwd.clone(),
                directory: cwd.clone(),
                enabled_sources: Some(vec![]),
                flag_document: None,
            },
        )
        .await
        .unwrap();

    service.serve_until(ready(())).await.unwrap();
    assert!(matches!(
        hooks
            .0
            .invoke(ExecuteCodeAgentHookRequest {
                invocation_id: None,
                recheck: None,
                hook_name: "PreToolUse".into(),
                cwd,
                session_id: "session".into(),
                input: serde_json::json!({}),
                managed: false,
                decision_only: false,
                budget: Duration::from_secs(1),
                non_interactive: true,
            })
            .await,
        Err(HookError::Retired)
    ));
}

#[tokio::test]
async fn default_startup_mounts_declarative_hooks() {
    let data = tempfile::tempdir().unwrap();
    let service = LocalService::open(
        &data.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        "local-test-token",
    )
    .await
    .unwrap();
    assert!(
        service.declarative_hooks().is_some(),
        "Core must mount declarative Hooks on the default startup path"
    );
    service.serve_until(ready(())).await.unwrap();
}
