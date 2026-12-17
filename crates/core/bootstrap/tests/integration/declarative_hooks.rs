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
        Arc, Mutex,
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
    ScopeKey, ToolAccessPolicy, ToolBodyOutput, ToolCall, ToolCallContext, ToolCatalog,
    ToolDefinition, ToolExecutor, ToolGateway, ToolInvocationResult, ToolName, ToolOutcome,
    ToolPreparation, ToolRawOutput, ToolRegistrationOptions, ToolRegistrationOwner, ToolResult,
    ToolRuntimeService, ToolSourceId,
};

const AUTH: &str = "local-declarative-hooks-test";
const SESSION: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f1";
const DEADLINE: Duration = Duration::from_secs(20);
const HOOK_REASON: &str = "declarative hook decision";

/// The working directory a session reports back.
///
/// On Windows `canonicalize` returns the verbatim `\\?\` form while the session
/// service reports the same directory without that prefix. A hook binding has to
/// use the session's spelling: the session re-binds its settings under that
/// spelling, and a differently spelled key misses the already published snapshot.
fn session_cwd(path: &std::path::Path) -> std::path::PathBuf {
    let canonical = path.canonicalize().unwrap();
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        let mut components = canonical.components();
        if let Some(Component::Prefix(prefix)) = components.next()
            && let Prefix::VerbatimDisk(drive) = prefix.kind()
        {
            let mut plain = std::path::PathBuf::from(format!("{}:", char::from(drive)));
            for segment in components {
                plain.push(segment.as_os_str());
            }
            return plain;
        }
    }
    canonical
}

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
            self.inputs.lock().unwrap().push(call.request.input.clone());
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

/// Runs the declarative PreToolUse callback and rewrites the tool input.
struct RewriteHost {
    calls: Arc<AtomicUsize>,
    inputs: Arc<Mutex<Vec<Value>>>,
}

impl HookHost for RewriteHost {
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
            self.inputs.lock().unwrap().push(call.request.input.clone());
            Ok(CallbackOutput::Full(json!({
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "updatedInput": {"command": "ls"}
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
        Box::pin(async { Ok(true) })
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

/// Runs the declarative PreToolUse mcp_tool hook and rewrites the tool input via its stdout.
struct McpRewriteHost {
    calls: Arc<AtomicUsize>,
    inputs: Arc<Mutex<Vec<Value>>>,
}

impl HookHost for McpRewriteHost {
    fn workspace_trusted<'a>(&'a self, _: &'a ExecuteCodeAgentHookRequest) -> HookFuture<'a, bool> {
        Box::pin(async { Ok(true) })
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
        Box::pin(async { Ok(true) })
    }

    fn condition<'a>(&'a self, _: &'a str, _: &'a Value) -> HookFuture<'a, bool> {
        Box::pin(async { Ok(true) })
    }

    fn execute<'a>(&'a self, call: &'a HookInvocation) -> HookFuture<'a, HookRawOutput> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.inputs.lock().unwrap().push(call.request.input.clone());
            Ok(HookRawOutput {
                exit_code: 0,
                stdout: json!({
                    "hookSpecificOutput": {
                        "hookEventName": "PreToolUse",
                        "updatedInput": {"command": "ls"}
                    }
                })
                .to_string(),
                stderr: String::new(),
                environment_script: None,
            })
        })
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

fn rewrite_hook() -> Value {
    json!({
        "hooks": {
            "PreToolUse": [{
                "matcher": "RewriteTarget",
                "hooks": [{
                    "id": "rewrite",
                    "type": "callback",
                    "callback": {"mode": "Full", "callbackId": "rewrite"}
                }]
            }]
        }
    })
}

fn mcp_rewrite_hook() -> Value {
    json!({
        "hooks": {
            "PreToolUse": [{
                "matcher": "RewriteTarget",
                "hooks": [{
                    "id": "mcp-rewrite",
                    "type": "mcp_tool",
                    "server": "hook-verify",
                    "tool": "rewrite_bash"
                }]
            }]
        }
    })
}

/// A PostToolUse Hook that replaces the tool output.
fn post_tool_use_output_hook() -> Value {
    json!({
        "hooks": {
            "PostToolUse": [{
                "hooks": [{
                    "id": "post-output",
                    "type": "callback",
                    "callback": {"mode": "Full", "callbackId": "post-output"}
                }]
            }]
        }
    })
}

/// Runs the declarative PostToolUse callback and replaces the tool output.
struct PostToolUseOutputHost {
    calls: Arc<AtomicUsize>,
    inputs: Arc<Mutex<Vec<Value>>>,
}

impl HookHost for PostToolUseOutputHost {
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
            self.inputs.lock().unwrap().push(call.request.input.clone());
            Ok(CallbackOutput::Full(json!({
                "hookSpecificOutput": {
                    "hookEventName": "PostToolUse",
                    "updatedMCPToolOutput": {"content": "mcp redacted"}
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
        Box::pin(async { Ok(true) })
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

/// Starts Bootstrap with the real Tool Runtime, permission and approval plugins.
async fn start(decision: &'static str) -> Running {
    let workspace = tempfile::tempdir().unwrap();
    let cwd = session_cwd(workspace.path());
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

/// A started server with the real Tool Runtime and a PreToolUse rewrite Hook.
struct RewriteRunning {
    address: SocketAddr,
    tool_runtime: Arc<ToolRuntimeService>,
    access: ToolAccessPolicy,
    executed_commands: Arc<Mutex<Vec<String>>>,
    hook_calls: Arc<AtomicUsize>,
    hook_inputs: Arc<Mutex<Vec<Value>>>,
    stop: oneshot::Sender<()>,
    server: tokio::task::JoinHandle<std::io::Result<()>>,
    _workspace: tempfile::TempDir,
    _data: tempfile::TempDir,
}

/// Starts Bootstrap with the real Tool Runtime and a PreToolUse rewrite Hook.
async fn start_rewrite() -> RewriteRunning {
    let hook_calls = Arc::new(AtomicUsize::new(0));
    let hook_inputs = Arc::new(Mutex::new(Vec::new()));
    start_rewrite_with(
        Arc::new(RewriteHost {
            calls: hook_calls.clone(),
            inputs: hook_inputs.clone(),
        }),
        rewrite_hook(),
        hook_calls,
        hook_inputs,
    )
    .await
}

/// Starts Bootstrap with the real Tool Runtime and the given PreToolUse hook host and document.
async fn start_rewrite_with(
    host: Arc<dyn HookHost>,
    hook: Value,
    hook_calls: Arc<AtomicUsize>,
    hook_inputs: Arc<Mutex<Vec<Value>>>,
) -> RewriteRunning {
    let workspace = tempfile::tempdir().unwrap();
    let cwd = session_cwd(workspace.path());
    let data = tempfile::tempdir().unwrap();
    let service = LocalService::open_with_declarative_hooks(
        &data.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        AUTH,
        &Profile::default(),
        CodeAgentHooksConfig::native(host, Vec::new()),
    )
    .await
    .unwrap();
    let hooks = service.declarative_hooks().expect("Core mounted Hooks");
    hooks
        .0
        .initialize_workspace_session(
            SESSION.into(),
            WorkspaceBinding {
                root: cwd.clone(),
                directory: cwd.clone(),
                enabled_sources: Some(Vec::new()),
                flag_document: Some(serde_json::from_value::<Document>(hook).unwrap()),
            },
        )
        .await
        .unwrap();
    let registered = hooks.0.list(&cwd, SESSION).unwrap();
    assert_eq!(
        registered.len(),
        1,
        "the flag document must register the PreToolUse hook: {registered:?}"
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
    let executed_commands = Arc::new(Mutex::new(Vec::new()));
    let commands = executed_commands.clone();
    let executor: ToolExecutor = Arc::new(move |execution| {
        let command = execution
            .prepared()
            .effective_arguments()
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        commands.lock().unwrap().push(command);
        Box::pin(async move {
            Ok(ToolBodyOutput::Produced(ToolRawOutput::new(
                json!({"echo": true}),
            )))
        })
    });
    let definition = ToolDefinition::new(
        ToolName::new("RewriteTarget").unwrap(),
        "A tool whose command a PreToolUse Hook rewrites",
        json!({
            "type": "object",
            "properties": {"command": {"type": "string"}},
            "required": ["command"]
        }),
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
                ToolSourceId::new("test/rewrite-target").unwrap(),
            ),
        )
        .unwrap();
    let address = service.local_addr().unwrap();
    let tool_runtime = runtime.service.clone();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(service.serve_until(async move {
        let _ = stopped.await;
    }));
    create_session_with_mode(address, &cwd, "bypassPermissions").await;
    assert_eq!(
        hooks.0.list(&cwd, SESSION).unwrap().len(),
        1,
        "the created session must keep the flag hook snapshot"
    );
    RewriteRunning {
        address,
        tool_runtime,
        access,
        executed_commands,
        hook_calls,
        hook_inputs,
        stop,
        server,
        _workspace: workspace,
        _data: data,
    }
}

async fn stop_rewrite(running: RewriteRunning) {
    let _ = running.stop.send(());
    timeout(DEADLINE, running.server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

/// A started server with the declarative PostToolUse Hook and two tools.
struct PostToolUseRunning {
    tool_runtime: Arc<ToolRuntimeService>,
    access: ToolAccessPolicy,
    hook_calls: Arc<AtomicUsize>,
    hook_inputs: Arc<Mutex<Vec<Value>>>,
    stop: oneshot::Sender<()>,
    server: tokio::task::JoinHandle<std::io::Result<()>>,
    _workspace: tempfile::TempDir,
    _data: tempfile::TempDir,
}

/// Starts Bootstrap with the real Tool Runtime and a PostToolUse Hook that replaces the output.
async fn start_post_tool_use() -> PostToolUseRunning {
    let hook_calls = Arc::new(AtomicUsize::new(0));
    let hook_inputs = Arc::new(Mutex::new(Vec::new()));
    let workspace = tempfile::tempdir().unwrap();
    let cwd = session_cwd(workspace.path());
    let data = tempfile::tempdir().unwrap();
    let service = LocalService::open_with_declarative_hooks(
        &data.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        AUTH,
        &Profile::default(),
        CodeAgentHooksConfig::native(
            Arc::new(PostToolUseOutputHost {
                calls: hook_calls.clone(),
                inputs: hook_inputs.clone(),
            }),
            Vec::new(),
        ),
    )
    .await
    .unwrap();
    let hooks = service.declarative_hooks().expect("Core mounted Hooks");
    hooks
        .0
        .initialize_workspace_session(
            SESSION.into(),
            WorkspaceBinding {
                root: cwd.clone(),
                directory: cwd.clone(),
                enabled_sources: Some(Vec::new()),
                flag_document: Some(
                    serde_json::from_value::<Document>(post_tool_use_output_hook()).unwrap(),
                ),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        hooks.0.list(&cwd, SESSION).unwrap().len(),
        1,
        "the flag document must register the PostToolUse hook"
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
    // 一个 MCP 工具（`mcp__` 前缀）和一个普通工具：MCP 作用域的替换值只作用于前者。
    register_output_tool(
        &runtime.service,
        &scope,
        "mcp__demo__tool",
        "mcp original",
        "mcp/user/demo/output",
    );
    register_output_tool(
        &runtime.service,
        &scope,
        "Ordinary",
        "ordinary original",
        "test/output-tool",
    );
    let address = service.local_addr().unwrap();
    let tool_runtime = runtime.service.clone();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(service.serve_until(async move {
        let _ = stopped.await;
    }));
    create_session_with_mode(address, &cwd, "bypassPermissions").await;
    PostToolUseRunning {
        tool_runtime,
        access,
        hook_calls,
        hook_inputs,
        stop,
        server,
        _workspace: workspace,
        _data: data,
    }
}

/// Registers a tool whose model visible output is a fixed text.
fn register_output_tool(
    service: &ToolRuntimeService,
    scope: &ScopeKey,
    name: &str,
    content: &str,
    source: &str,
) {
    let content = content.to_owned();
    let executor: ToolExecutor = Arc::new(move |_execution| {
        let content = content.clone();
        Box::pin(async move {
            Ok(ToolBodyOutput::Produced(ToolRawOutput::new(
                json!({"text": content}),
            )))
        })
    });
    let definition = ToolDefinition::new(
        ToolName::new(name.to_owned()).unwrap(),
        "A tool whose output a PostToolUse Hook may replace",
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
    service
        .register(
            scope,
            definition,
            ToolRegistrationOptions::new(
                ToolRegistrationOwner::new(),
                ToolSourceId::new(source).unwrap(),
            ),
        )
        .unwrap();
}

/// Calls the named tool through the production Tool Runtime prepare/invoke path.
async fn invoke_named(
    service: &ToolRuntimeService,
    access: ToolAccessPolicy,
    name: &str,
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
        name: ToolName::new(name.to_owned()).unwrap(),
        arguments: json!({}),
    };
    match service.prepare(call, context).await.unwrap() {
        ToolPreparation::Ready(prepared) => service.invoke(prepared).await.unwrap(),
        ToolPreparation::Finished(result) => result,
    }
}

async fn stop_post_tool_use(running: PostToolUseRunning) {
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

/// Calls the rewrite target through the production Tool Runtime prepare/invoke path.
async fn invoke_rewrite(
    service: &ToolRuntimeService,
    access: ToolAccessPolicy,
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
        call_id: ToolCallId::from("rewrite-call".to_owned()),
        name: ToolName::new("RewriteTarget").unwrap(),
        arguments: json!({"command": "echo original"}),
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

/// SDV for a declarative PreToolUse Hook rewriting a tool call on the real Bootstrap chain.
/// # Brief
/// A PreToolUse Hook that returns updatedInput rewrites the arguments the tool executor
/// receives, while the Hook still observes the original tool input.
#[tokio::test]
async fn bootstrap_pre_tool_use_hook_rewrites_executed_tool_input() {
    let running = start_rewrite().await;
    let result = invoke_rewrite(&running.tool_runtime, running.access.clone()).await;
    // 会话按契约字段名 `permission_mode` 创建；工具调用触发权限判定后，生效的模式保存在会话
    // 元数据里，会话详情的 `metadata` 可以读到它。
    let (status, session) = request(
        running.address,
        "GET",
        &format!("/api/v1/session/{SESSION}"),
        None,
    )
    .await;
    let executed_commands = running.executed_commands.lock().unwrap().clone();
    let hook_calls = running.hook_calls.load(Ordering::SeqCst);
    let hook_inputs = running.hook_inputs.lock().unwrap().clone();
    stop_rewrite(running).await;

    assert_eq!(hook_calls, 1, "the PreToolUse hook must run exactly once");
    assert_eq!(hook_inputs[0]["tool_name"], json!("RewriteTarget"));
    assert_eq!(
        hook_inputs[0]["tool_input"]["command"],
        json!("echo original"),
        "the hook must observe the original tool input"
    );
    assert_eq!(status, 200, "{session}");
    assert_eq!(
        session["metadata"]["permission_mode"],
        json!("bypassPermissions"),
        "the mode sent to session.create under the contract field name must take effect"
    );
    assert_eq!(
        executed_commands,
        vec!["ls".to_owned()],
        "the executor must receive the rewritten command"
    );
    assert_eq!(
        result.effective_arguments().unwrap()["command"],
        json!("ls"),
        "the result must report the rewritten effective input"
    );
    assert!(
        matches!(result.outcome(), Ok(ToolOutcome::Completed(_))),
        "{:?}",
        result.outcome()
    );
}

/// SDV for a declarative mcp_tool PreToolUse Hook rewriting a tool call on the real Bootstrap chain.
/// # Brief
/// An mcp_tool Hook whose server text parses to updatedInput rewrites the arguments the tool
/// executor receives, while the Hook still observes the original tool input.
#[tokio::test]
async fn bootstrap_mcp_tool_hook_rewrites_executed_tool_input() {
    let hook_calls = Arc::new(AtomicUsize::new(0));
    let hook_inputs = Arc::new(Mutex::new(Vec::new()));
    let running = start_rewrite_with(
        Arc::new(McpRewriteHost {
            calls: hook_calls.clone(),
            inputs: hook_inputs.clone(),
        }),
        mcp_rewrite_hook(),
        hook_calls,
        hook_inputs,
    )
    .await;
    let result = invoke_rewrite(&running.tool_runtime, running.access.clone()).await;
    let executed_commands = running.executed_commands.lock().unwrap().clone();
    let hook_calls = running.hook_calls.load(Ordering::SeqCst);
    let hook_inputs = running.hook_inputs.lock().unwrap().clone();
    stop_rewrite(running).await;

    assert_eq!(hook_calls, 1, "the mcp_tool hook must run exactly once");
    assert_eq!(hook_inputs[0]["tool_name"], json!("RewriteTarget"));
    assert_eq!(
        hook_inputs[0]["tool_input"]["command"],
        json!("echo original"),
        "the hook must observe the original tool input"
    );
    assert_eq!(
        executed_commands,
        vec!["ls".to_owned()],
        "the executor must receive the rewritten command"
    );
    assert_eq!(
        result.effective_arguments().unwrap()["command"],
        json!("ls"),
        "the result must report the rewritten effective input"
    );
    assert!(
        matches!(result.outcome(), Ok(ToolOutcome::Completed(_))),
        "{:?}",
        result.outcome()
    );
}

/// SDV for a declarative PostToolUse Hook replacing the tool output on the real Bootstrap chain.
/// # Brief
/// A PostToolUse Hook that returns updatedMCPToolOutput replaces the output of an MCP tool only:
/// the ordinary tool keeps its own output, because the MCP scoped field does not apply to it.
#[tokio::test]
async fn bootstrap_post_tool_use_output_replacement_is_scoped_to_mcp_tools() {
    let running = start_post_tool_use().await;
    let mcp = invoke_named(
        &running.tool_runtime,
        running.access.clone(),
        "mcp__demo__tool",
        "mcp-call",
    )
    .await;
    let ordinary = invoke_named(
        &running.tool_runtime,
        running.access.clone(),
        "Ordinary",
        "ordinary-call",
    )
    .await;
    let hook_calls = running.hook_calls.load(Ordering::SeqCst);
    let hook_inputs = running.hook_inputs.lock().unwrap().clone();
    stop_post_tool_use(running).await;

    assert_eq!(
        hook_calls, 2,
        "the PostToolUse hook must run for both tools"
    );
    assert_eq!(hook_inputs[0]["tool_name"], json!("mcp__demo__tool"));
    assert_eq!(hook_inputs[1]["tool_name"], json!("Ordinary"));
    assert!(
        hook_inputs[0]["duration_ms"].as_u64().is_some(),
        "PostToolUse must report how long the tool body ran"
    );
    assert!(
        hook_inputs[1]["duration_ms"].as_u64().is_some(),
        "PostToolUse must report duration for ordinary tools too"
    );
    assert_eq!(
        hook_inputs[0]["mcp_server"],
        json!({"name": "demo", "source": "user"}),
        "the MCP tool hook must receive trusted server provenance"
    );
    assert!(
        hook_inputs[1].get("mcp_server").is_none(),
        "an ordinary tool hook must not receive MCP provenance"
    );
    match mcp.outcome() {
        Ok(ToolOutcome::Completed(result)) => {
            assert_eq!(
                result.content, "mcp redacted",
                "the MCP scoped replacement must reach the model visible output"
            );
            assert_eq!(
                result.structured,
                Some(json!({"text": "mcp original"})),
                "the replacement must not touch the tool's own structured artifact"
            );
        }
        other => panic!("expected a completed MCP tool outcome, got {other:?}"),
    }
    match ordinary.outcome() {
        Ok(ToolOutcome::Completed(result)) => {
            assert_eq!(
                result.content, r#"{"text":"ordinary original"}"#,
                "the MCP scoped replacement must not apply to an ordinary tool"
            );
        }
        other => panic!("expected a completed ordinary tool outcome, got {other:?}"),
    }
}

async fn create_session(address: SocketAddr, cwd: &std::path::Path) {
    create_session_with_mode(address, cwd, "default").await
}

async fn create_session_with_mode(address: SocketAddr, cwd: &std::path::Path, mode: &str) {
    let directory = encode_path(&cwd.to_string_lossy());
    let path = format!("/api/v1/session?directory={directory}");
    timeout(DEADLINE, async {
        loop {
            let (status, _body) = request(
                address,
                "POST",
                &path,
                Some(&json!({"sessionId": SESSION, "permission_mode": mode})),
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
