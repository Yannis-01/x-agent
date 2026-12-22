//! 登记表在真实工具运行时和一台 stdio 服务器上的行为。
//!
//! 服务器是测试程序自身的一个副本（见 `support::stdio_server`）。测试挂载工具
//! 运行时和 MCP 插件，再通过发布出来的服务检查连接、工具登记、调用、断开和移除。

mod support;

use codeagent_plugin_mcp::{McpConfig, McpPlugin};
use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
use codeagent_plugin_tool_runtime::{
    ToolRuntimeHost, ToolRuntimeLimits, ToolRuntimeProviderPlugin,
};
use context_management_contracts::EventEnvelope;
use context_management_contracts::session::service::session_meta_cwd::events::SessionCwdChangeEvent;
use context_management_contracts::session::session_meta_cwd::{
    CwdChangeKind, SessionCwdChangePayload,
};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{PreparedPlugin, Runtime, ServiceVisibility};
use core_contracts::{AgentId, CancellationToken, SessionId};
use mcp_contracts::{
    ElicitationAction, McpAddRequest, McpAddSource, McpError, McpErrorKind, McpScope,
    McpServerState, McpService, McpStdioCommand, McpStdioLaunchError, McpStdioLaunchFuture,
    McpStdioLauncher, McpToolHookError, McpToolHookExecutorService, McpToolHookRequest,
    McpTransport, McpTransportConfig,
};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::{Duration, Instant};
use support::stdio_server;
use tempfile::TempDir;
use tokio::runtime::Handle;
use tool_execution_contracts::{
    ToolAccessPolicy, ToolAuthority, ToolCatalog, ToolRuntimeService, ToolSchemaQuery,
};

/// 一次测试的装配结果。
struct Harness {
    runtime: Runtime,
    _directory: TempDir,
    /// 项目级配置文件的位置。
    project_file: std::path::PathBuf,
    /// 测试用的主目录，全局状态文件在它的 `user/.cac.json`。
    home: support::settings::Home,
    authority: Arc<ToolAuthority>,
    tools: Arc<ToolRuntimeService>,
    mcp: Arc<McpService>,
    /// mcp_tool 型 Hook 的执行入口。
    hooks: Arc<McpToolHookExecutorService>,
    fiber: cordis_plugin_sdk::FiberHandle,
}

/// 工具运行时当前对根作用域可见的工具名。
fn visible_tools(harness: &Harness) -> Vec<String> {
    let caller = harness
        .authority
        .caller(
            AgentId::new("tester"),
            SessionId::new("session"),
            Vec::new(),
        )
        .unwrap();
    let access = ToolAccessPolicy::new(
        caller,
        harness.authority.root_scope(),
        None,
        BTreeSet::new(),
    )
    .unwrap();
    let snapshot = harness
        .tools
        .schemas(&ToolSchemaQuery::new(access))
        .unwrap();
    snapshot
        .infos()
        .iter()
        .map(|info| info.schema.name.as_str().to_owned())
        .collect()
}

/// 写好项目配置并挂载工具运行时和 MCP 插件。全局状态文件开始时不存在。
async fn mount(servers: Value) -> Harness {
    mount_with(servers, None).await
}

/// 像 [`mount`] 一样装配，并把 `global_store` 作为启动前已有的全局状态文件。
async fn mount_with(servers: Value, global_store: Option<Value>) -> Harness {
    mount_at(
        tempfile::tempdir().unwrap(),
        servers,
        global_store,
        Arc::new(stdio_server::TestLauncher),
    )
    .await
}

async fn mount_with_user_settings(
    directory: TempDir,
    servers: Value,
    user_settings: &str,
) -> Harness {
    mount_at_with_user_settings(
        directory,
        servers,
        None,
        Some(user_settings),
        Arc::new(stdio_server::TestLauncher),
    )
    .await
}

async fn mount_at(
    directory: TempDir,
    servers: Value,
    global_store: Option<Value>,
    launcher: Arc<dyn McpStdioLauncher>,
) -> Harness {
    mount_at_with_user_settings(directory, servers, global_store, None, launcher).await
}

async fn mount_at_with_user_settings(
    directory: TempDir,
    servers: Value,
    global_store: Option<Value>,
    user_settings: Option<&str>,
    launcher: Arc<dyn McpStdioLauncher>,
) -> Harness {
    let project_file = directory.path().join(".mcp.json");
    std::fs::write(
        &project_file,
        serde_json::to_string(&json!({ "mcpServers": servers })).unwrap(),
    )
    .unwrap();

    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    // 用户级和项目本地的服务器由配置插件保存在全局状态文件里。
    let home = support::settings::Home::new();
    if let Some(document) = &global_store {
        std::fs::write(&home.global_store, document.to_string()).unwrap();
    }
    if let Some(document) = user_settings {
        home.write_user_settings(document);
    }
    home.mount(&context).await;
    let authority = Arc::new(ToolAuthority::new());
    let limit = |value| NonZeroUsize::new(value).expect("nonzero limit");
    let limits = OperationRecordLimits {
        max_operations: limit(256),
        max_active: limit(128),
        max_marks: limit(32),
        max_query: limit(256),
        max_storage_bytes: limit(4 * 1024 * 1024),
    };
    let recorder = OperationRecordsHost::new(limits).unwrap().recorder();
    let host = ToolRuntimeHost::new(
        Arc::clone(&authority),
        ToolRuntimeLimits::default(),
        Handle::current(),
        recorder,
    )
    .unwrap();
    context
        .spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, Arc::new(host)).unwrap())
        .await
        .unwrap();
    let tools = context
        .reflect()
        .get::<ToolRuntimeService>(ServiceVisibility::Published)
        .unwrap()
        .expect("the tool runtime is published");

    let config = McpConfig::new(directory.path(), launcher)
        .with_global_store(&home.global_store)
        .with_tool_scope(authority.root_scope());
    let fiber = context
        .spawn(PreparedPlugin::prepare(McpPlugin, config).unwrap())
        .await
        .unwrap();
    let mcp = context
        .reflect()
        .get::<McpService>(ServiceVisibility::Published)
        .unwrap()
        .expect("the MCP service is published");
    let hooks = context
        .reflect()
        .get::<McpToolHookExecutorService>(ServiceVisibility::Published)
        .unwrap()
        .expect("the MCP hook executor is published");

    let harness = Harness {
        runtime,
        _directory: directory,
        project_file,
        home,
        authority,
        tools,
        mcp,
        hooks,
        fiber,
    };
    // 启动时的连接在后台进行；等到 `test` 离开“未连接”为止。
    if servers.get("test").is_some() {
        let deadline = Instant::now() + Duration::from_secs(20);
        while status(&harness, "test").await.state == McpServerState::Disabled {
            assert!(Instant::now() < deadline, "the test server did not connect");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    harness
}

async fn status(harness: &Harness, name: &str) -> mcp_contracts::McpServerStatus {
    harness
        .mcp
        .servers()
        .await
        .unwrap()
        .into_iter()
        .find(|status| status.name == name)
        .unwrap_or_else(|| panic!("{name} is not listed"))
}

/// 工具运行时对根作用域列出的可延迟工具名，按名称排序。
fn deferred_names(harness: &Harness) -> Vec<String> {
    let discovery = harness
        .runtime
        .context()
        .reflect()
        .get::<codeagent_plugin_tool_runtime::ToolSessionDiscoveryService>(
            ServiceVisibility::Published,
        )
        .unwrap()
        .expect("the session discovery service is published");
    let caller = harness
        .authority
        .caller(
            AgentId::new("tester"),
            SessionId::new("session"),
            Vec::new(),
        )
        .unwrap();
    let access = ToolAccessPolicy::new(
        caller,
        harness.authority.root_scope(),
        None,
        BTreeSet::new(),
    )
    .unwrap();
    let mut names: Vec<String> = discovery
        .deferred(&access)
        .unwrap()
        .into_iter()
        .map(|tool| tool.info.schema.name.to_string())
        .collect();
    names.sort();
    names
}

fn request(name: &str, transport: McpTransportConfig, persist: bool) -> McpAddRequest {
    McpAddRequest {
        name: name.to_owned(),
        source: McpAddSource::Config {
            transport,
            tool_overrides: Vec::new(),
        },
        scope: None,
        overwrite: true,
        persist,
        session_id: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stdio_server_is_connected_and_its_tools_are_registered() {
    let harness = mount(json!({ "test": stdio_server::server_config() })).await;

    let status = status(&harness, "test").await;
    assert_eq!(status.state, McpServerState::Connected);
    assert_eq!(status.error, None);
    assert_eq!(status.scope, McpScope::Project);
    assert_eq!(status.transport, Some(mcp_contracts::McpTransport::Stdio));
    assert!(
        status
            .config_path
            .as_deref()
            .is_some_and(|path| path.ends_with(".mcp.json"))
    );
    assert_eq!(status.authenticated, None);
    let listed: Vec<&str> = status.tools.iter().map(|tool| tool.name.as_str()).collect();
    assert_eq!(listed, ["broken_schema", "echo", "fail"]);
    assert!(status.tools[1].read_only);

    // 工具以模型可见的名字登记在工具运行时里，参数定义里运行时不支持的写法已被去掉。
    let mut visible = visible_tools(&harness);
    visible.retain(|name| name.starts_with("mcp__"));
    visible.sort();
    assert_eq!(
        visible,
        [
            "mcp__test__broken_schema",
            "mcp__test__echo",
            "mcp__test__fail"
        ]
    );

    let tools = harness.mcp.tools().await.unwrap();
    assert_eq!(tools.len(), 3);
    assert_eq!(tools[0].server, "test");
    assert!(tools[0].input_schema.get("properties").is_some());

    harness.fiber.dispose().await.unwrap();
}

/// SDV for MCP tools being registered as deferrable.
///
/// # Brief
///
/// A connected server's tools appear in the deferred set, so a deferring
/// request can hide them until the session discovers them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sdv_mcp_tools_are_deferrable() {
    let harness = mount(json!({ "test": stdio_server::server_config() })).await;
    status(&harness, "test").await;

    assert_eq!(
        deferred_names(&harness),
        [
            "mcp__test__broken_schema",
            "mcp__test__echo",
            "mcp__test__fail"
        ]
    );

    harness.fiber.dispose().await.unwrap();
}

/// SDV for MCP registration not depending on the deferral mode.
///
/// # Brief
///
/// The registration is identical whether a request defers or not. The two
/// modes differ only in what the listing shows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sdv_mcp_registration_is_mode_independent() {
    let harness = mount(json!({ "test": stdio_server::server_config() })).await;
    status(&harness, "test").await;

    let caller = harness
        .authority
        .caller(
            AgentId::new("tester"),
            SessionId::new("session"),
            Vec::new(),
        )
        .unwrap();
    let access = ToolAccessPolicy::new(
        caller,
        harness.authority.root_scope(),
        None,
        BTreeSet::new(),
    )
    .unwrap();
    let mut deferring = ToolSchemaQuery::new(access);
    deferring.defer_loading = true;
    let hidden = harness
        .tools
        .schemas(&deferring)
        .unwrap()
        .infos()
        .iter()
        .map(|info| info.schema.name.to_string())
        .filter(|name| name.starts_with("mcp__"))
        .count();
    assert_eq!(hidden, 0, "no MCP tool is discovered yet");

    // A request that does not defer lists every registered tool.
    assert_eq!(visible_tools(&harness).len(), 3);

    harness.fiber.dispose().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tools_can_be_called_through_the_service() {
    let harness = mount(json!({ "test": stdio_server::server_config() })).await;

    let result = harness
        .mcp
        .call_tool("test", "echo", json!({ "text": "hello" }))
        .await
        .unwrap();
    assert!(!result.is_error);
    assert_eq!(result.text(), "echo: hello");

    // 服务器报告的错误作为结果返回，而不是传输失败。
    let result = harness
        .mcp
        .call_tool("test", "fail", json!({}))
        .await
        .unwrap();
    assert!(result.is_error);
    assert_eq!(result.text(), "the tool refuses to run");

    harness.fiber.dispose().await.unwrap();
}

/// 等到服务器发起的问询登记下来。
async fn wait_for_question(harness: &Harness) -> mcp_contracts::McpElicitation {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let pending = harness.mcp.elicitations().await.unwrap();
        if let Some(question) = pending.into_iter().next() {
            return question;
        }
        assert!(
            Instant::now() < deadline,
            "the server did not raise a question"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// 服务器在工具执行中向用户发起问询：问询登记后可以答复，填写的内容按服务器声明的
/// 格式校验，服务器随后拿到用户填写的内容。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_question_raised_during_a_tool_call_is_answered_through_the_service() {
    let harness = mount(json!({ "test": stdio_server::elicitation_server_config() })).await;

    let calling = {
        let mcp = Arc::clone(&harness.mcp);
        tokio::spawn(async move { mcp.call_tool("test", "ask", json!({})).await })
    };
    let question = wait_for_question(&harness).await;
    assert_eq!(question.server, "test");
    assert_eq!(question.message, "Which city?");
    // 表单模式的问询也带有标识，答复时用它匹配。
    let id = question.elicitation_id;
    assert!(!id.is_empty(), "{id}");
    let _form = stdio_server::elicitation_form();

    // 不符合服务器声明的格式：答复被拒绝，问询继续等待。
    let refused = harness
        .mcp
        .reply_elicitation(
            "test",
            Some(&id),
            ElicitationAction::Accept,
            Some(json!({ "city": 7_i64 })),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.kind(), McpErrorKind::Invalid, "{refused}");
    assert_eq!(harness.mcp.elicitations().await.unwrap().len(), 1);
    // 标识对不上的答复找不到问询。
    let missing = harness
        .mcp
        .reply_elicitation("test", Some("missing"), ElicitationAction::Accept, None)
        .await
        .unwrap_err();
    assert_eq!(missing.kind(), McpErrorKind::NotFound, "{missing}");

    harness
        .mcp
        .reply_elicitation(
            "test",
            Some(&id),
            ElicitationAction::Accept,
            Some(json!({ "city": "Shanghai" })),
        )
        .await
        .unwrap();
    let result = calling.await.unwrap().unwrap();
    assert!(!result.is_error);
    assert_eq!(result.text(), "city: Shanghai");
    assert!(harness.mcp.elicitations().await.unwrap().is_empty());

    // 用户拒绝时，服务器同样得到答复并结束这次调用。
    let calling = {
        let mcp = Arc::clone(&harness.mcp);
        tokio::spawn(async move { mcp.call_tool("test", "ask", json!({})).await })
    };
    wait_for_question(&harness).await;
    harness
        .mcp
        .reply_elicitation("test", None, ElicitationAction::Decline, None)
        .await
        .unwrap();
    assert_eq!(calling.await.unwrap().unwrap().text(), "declined");

    harness.fiber.dispose().await.unwrap();
}

/// 握手时协商出的能力随状态返回；没有声明 `resources` 的服务器按实际声明报告。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn capabilities_are_reported_from_the_handshake() {
    let harness = mount(json!({ "test": stdio_server::resource_server_config() })).await;
    let current = status(&harness, "test").await;
    assert_eq!(current.state, McpServerState::Connected);
    assert!(current.capabilities.tools);
    assert!(current.capabilities.resources);
    assert!(!current.capabilities.prompts);
    harness.fiber.dispose().await.unwrap();

    let harness = mount(json!({ "test": stdio_server::server_config() })).await;
    let current = status(&harness, "test").await;
    assert!(current.capabilities.tools);
    assert!(!current.capabilities.resources);
    harness.fiber.dispose().await.unwrap();
}

/// 资源清单和内容经真实连接读取，文本与二进制内容各自保留。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resources_are_listed_and_read_through_the_connection() {
    let harness = mount(json!({ "test": stdio_server::resource_server_config() })).await;

    let listed = harness.mcp.list_resources("test").await.unwrap();
    let uris: Vec<&str> = listed
        .iter()
        .map(|resource| resource.uri.as_str())
        .collect();
    assert_eq!(uris, ["mem://notes", "mem://pixel"]);
    assert_eq!(listed[0].server, "test");
    assert_eq!(listed[0].name, "notes");
    assert_eq!(listed[0].mime_type.as_deref(), Some("text/plain"));
    assert_eq!(listed[0].description.as_deref(), Some("Short notes"));

    let text = harness
        .mcp
        .read_resource("test", "mem://notes")
        .await
        .unwrap();
    assert_eq!(text.contents.len(), 1);
    assert_eq!(text.contents[0].uri, "mem://notes");
    assert_eq!(
        text.contents[0].text.as_deref(),
        Some("hello from the server")
    );
    assert_eq!(text.contents[0].blob, None);

    let blob = harness
        .mcp
        .read_resource("test", "mem://pixel")
        .await
        .unwrap();
    assert_eq!(blob.contents[0].blob.as_deref(), Some("iVBORw0KGgo="));
    assert_eq!(blob.contents[0].text, None);
    harness.fiber.dispose().await.unwrap();
}

/// 服务器没有的地址、没有连接的服务器和没有声明的能力各有一种错误。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resource_requests_that_cannot_be_served_are_rejected_with_a_reason() {
    let harness = mount(json!({ "test": stdio_server::resource_server_config() })).await;

    let error = harness
        .mcp
        .read_resource("test", "mem://missing")
        .await
        .unwrap_err();
    assert!(
        matches!(error, McpError::ResourceCall { ref server, ref uri, .. }
            if server == "test" && uri == "mem://missing"),
        "got {error:?}"
    );

    let error = harness.mcp.list_resources("missing").await.unwrap_err();
    assert!(
        matches!(error, McpError::NotConnected { ref server } if server == "missing"),
        "got {error:?}"
    );
    harness.fiber.dispose().await.unwrap();

    let harness = mount(json!({ "test": stdio_server::server_config() })).await;
    assert!(harness.mcp.list_resources("test").await.unwrap().is_empty());
    let error = harness
        .mcp
        .read_resource("test", "mem://notes")
        .await
        .unwrap_err();
    assert!(
        matches!(error, McpError::ResourcesUnsupported(ref server) if server == "test"),
        "got {error:?}"
    );
    harness.fiber.dispose().await.unwrap();
}

/// 刷新重新读取工具清单，工具运行时里的登记保持可用。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refresh_tools_rereads_the_list_and_keeps_the_registration() {
    let harness = mount(json!({ "test": stdio_server::server_config() })).await;

    let tools = harness.mcp.refresh_tools("test").await.unwrap();
    let names: Vec<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();
    assert_eq!(names, ["broken_schema", "echo", "fail"]);
    let mut visible = visible_tools(&harness);
    visible.retain(|name| name.starts_with("mcp__"));
    assert_eq!(visible.len(), 3);

    let error = harness.mcp.refresh_tools("missing").await.unwrap_err();
    assert!(
        matches!(error, McpError::NotConnected { ref server } if server == "missing"),
        "got {error:?}"
    );
    harness.fiber.dispose().await.unwrap();
}

/// 配置里的 `timeout` 是单次工具调用允许的毫秒数，这是设计文档里的定义。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_timeout_in_the_config_bounds_one_tool_call() {
    let mut config = stdio_server::server_config();
    config["timeout"] = json!(100_u64);
    let harness = mount(json!({ "test": config })).await;

    let error = harness
        .mcp
        .call_tool("test", "echo", json!({ "text": "sleep:600" }))
        .await
        .expect_err("the call must be cut off");
    assert!(matches!(error, McpError::Timeout), "{error:?}");

    // 超时只结束这一次调用，连接仍然可用。测试用的服务器逐个处理请求，先等它
    // 做完上一次调用。
    tokio::time::sleep(Duration::from_millis(700)).await;
    let result = harness
        .mcp
        .call_tool("test", "echo", json!({ "text": "hello" }))
        .await
        .unwrap();
    assert_eq!(result.text(), "echo: hello");

    harness.fiber.dispose().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn calls_that_cannot_be_served_are_rejected_with_a_reason() {
    let harness = mount(json!({ "test": stdio_server::server_config() })).await;

    let error = harness
        .mcp
        .call_tool("test", "missing", json!({}))
        .await
        .unwrap_err();
    assert!(matches!(error, McpError::ToolNotFound { ref tool, .. } if tool == "missing"));

    let error = harness
        .mcp
        .call_tool("nowhere", "echo", json!({}))
        .await
        .unwrap_err();
    assert!(matches!(error, McpError::NotConnected { ref server } if server == "nowhere"));

    let error = harness
        .mcp
        .call_tool("test", "echo", json!("text"))
        .await
        .unwrap_err();
    assert!(matches!(error, McpError::Invalid(_)));

    harness.fiber.dispose().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn disconnect_removes_the_tools_and_connect_brings_them_back() {
    let harness = mount(json!({ "test": stdio_server::server_config() })).await;

    let disconnected = harness.mcp.disconnect("test").await.unwrap();
    assert_eq!(disconnected.state, McpServerState::Disabled);
    assert!(disconnected.tools.is_empty());
    assert!(
        !visible_tools(&harness)
            .iter()
            .any(|name| name.starts_with("mcp__"))
    );
    assert!(matches!(
        harness
            .mcp
            .call_tool("test", "echo", json!({}))
            .await
            .unwrap_err(),
        McpError::NotConnected { .. }
    ));

    let reconnected = harness.mcp.connect("test").await.unwrap();
    assert_eq!(reconnected.state, McpServerState::Connected);
    assert_eq!(reconnected.tools.len(), 3);
    assert!(
        visible_tools(&harness)
            .iter()
            .any(|name| name == "mcp__test__echo")
    );

    // 全部断开只回收连接，报告断开的数量。
    assert_eq!(harness.mcp.disconnect_all().await.unwrap(), 1);
    assert_eq!(
        status(&harness, "test").await.state,
        McpServerState::Disabled
    );
    assert!(
        visible_tools(&harness)
            .iter()
            .all(|name| !name.starts_with("mcp__"))
    );

    harness.fiber.dispose().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn removing_a_server_deletes_its_configuration_and_connection() {
    let harness = mount(json!({ "test": stdio_server::server_config() })).await;

    let removed = harness.mcp.remove("test", None).await.unwrap();
    assert_eq!(removed.scope, McpScope::Project);
    assert!(
        removed
            .config_path
            .as_deref()
            .is_some_and(|path| path.ends_with(".mcp.json"))
    );
    assert!(harness.mcp.servers().await.unwrap().is_empty());
    assert!(
        visible_tools(&harness)
            .iter()
            .all(|name| !name.starts_with("mcp__"))
    );

    let error = harness.mcp.remove("test", None).await.unwrap_err();
    assert!(matches!(error, McpError::NotFound(name) if name == "test"));
    let error = harness
        .mcp
        .remove("test", Some(McpScope::Enterprise))
        .await
        .unwrap_err();
    assert!(matches!(error, McpError::NotFound(_)));

    harness.fiber.dispose().await.unwrap();
}

/// Removing a read-only OpenCode server persists a local disable instead of editing its source.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn removing_an_opencode_server_downgrades_to_disable() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("opencode.jsonc");
    std::fs::write(
        &config,
        r#"{"mcp":{"compat":{"type":"local","command":["missing-program"]}}}"#,
    )
    .unwrap();
    let harness =
        mount_with_user_settings(directory, json!({}), r#"{"opencodeCompat":true}"#).await;

    let removed = harness.mcp.remove("compat", None).await.unwrap();
    assert_eq!(removed.scope, McpScope::Project);
    assert_eq!(
        std::fs::read_to_string(&config).unwrap(),
        r#"{"mcp":{"compat":{"type":"local","command":["missing-program"]}}}"#
    );
    let local_settings = harness._directory.path().join(".cac/settings.local.json");
    let value: Value =
        serde_json::from_str(&std::fs::read_to_string(local_settings).unwrap()).unwrap();
    assert_eq!(value["disabledMcpServers"], json!(["compat"]));
    assert_eq!(
        status(&harness, "compat").await.state,
        McpServerState::Disabled
    );

    harness.fiber.dispose().await.unwrap();
}

/// Removing an explicitly scoped OpenCode server follows the same local-disable path.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn removing_an_explicitly_scoped_opencode_server_downgrades_to_disable() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("opencode.json");
    std::fs::write(
        &config,
        serde_json::json!({
            "mcp": {
                "compat": {"type": "local", "command": ["missing-program"]}
            }
        })
        .to_string(),
    )
    .unwrap();
    let harness =
        mount_with_user_settings(directory, json!({}), r#"{"opencodeCompat":true}"#).await;

    let removed = harness
        .mcp
        .remove("compat", Some(McpScope::OpenCode))
        .await
        .unwrap();
    assert_eq!(removed.scope, McpScope::Project);
    assert_eq!(
        status(&harness, "compat").await.origin,
        Some(mcp_contracts::McpConfigOrigin::OpenCode)
    );
    assert!(
        std::fs::read_to_string(config)
            .unwrap()
            .contains("missing-program")
    );
    let local_settings = harness._directory.path().join(".cac/settings.local.json");
    let local: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(local_settings).unwrap()).unwrap();
    assert_eq!(local["disabledMcpServers"], json!(["compat"]));
    assert_eq!(
        status(&harness, "compat").await.state,
        McpServerState::Disabled
    );
    harness.fiber.dispose().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_added_server_is_connected_and_a_missing_program_is_reported() {
    let harness = mount(json!({})).await;

    let outcome = harness
        .mcp
        .add(request(
            "added",
            McpTransportConfig::Stdio {
                command: "a-program-that-does-not-exist".to_owned(),
                args: Vec::new(),
                env: Default::default(),
            },
            true,
        ))
        .await
        .unwrap();
    assert!(!outcome.existed);
    assert_eq!(outcome.status.scope, McpScope::Project);
    assert_eq!(outcome.status.state, McpServerState::Failed);
    assert!(
        outcome
            .status
            .error
            .as_deref()
            .is_some_and(|error| error.contains("cannot be started"))
    );
    // 配置已经写入：失败的只是连接。
    assert!(
        harness
            .mcp
            .servers()
            .await
            .unwrap()
            .iter()
            .any(|status| status.name == "added")
    );

    // 覆盖成一台可以连接的服务器；不允许覆盖时报告同名服务器已存在。
    let mut overwrite = request(
        "added",
        McpTransportConfig::Stdio {
            command: String::new(),
            args: Vec::new(),
            env: Default::default(),
        },
        true,
    );
    overwrite.overwrite = false;
    assert!(matches!(
        harness.mcp.add(overwrite).await.unwrap_err(),
        McpError::AlreadyExists(_)
    ));

    let mut replacement = request("added", transport_of(&stdio_server::server_config()), true);
    replacement.overwrite = true;
    let outcome = harness.mcp.add(replacement).await.unwrap();
    assert!(outcome.existed);
    assert_eq!(outcome.status.state, McpServerState::Connected);
    assert_eq!(outcome.status.tools.len(), 3);

    harness.fiber.dispose().await.unwrap();
}

/// .cac.json 的 null 只遮罩对象字段，不影响同名服务器的来源优先级、启动参数或
/// 独立 .mcp.json 的校验。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn settings_null_masks_preserve_server_precedence_and_launch_arguments() {
    struct Recorder(tokio::sync::mpsc::UnboundedSender<McpStdioCommand>);

    impl McpStdioLauncher for Recorder {
        fn launch(&self, command: &McpStdioCommand) -> McpStdioLaunchFuture<'_> {
            self.0.send(command.clone()).unwrap();
            Box::pin(async {
                Err(McpStdioLaunchError {
                    message: "recorded without spawning".to_owned(),
                })
            })
        }
    }

    let directory = tempfile::tempdir().unwrap();
    let key = directory.path().to_string_lossy().replace('\\', "/");
    let global = json!({
        "mcpServers": {
            "user": { "type": "http", "url": "https://example.invalid", "enabled": false,
                      "headers": { "removed": null } },
            "removed": null
        },
        "projects": { (key): { "mcpServers": { "scoped": {
            "type": "stdio", "command": "local", "enabled": null, "timeout": null,
            "args": ["-I", "a", "-I", "b"], "env": { "KEEP": "ok", "OLD": null }
        } } } }
    });
    let project = json!({
        "scoped": { "type": "stdio", "command": "shared", "enabled": false },
        "invalid": { "type": "stdio", "command": "shared", "enabled": null }
    });
    let (sender, mut launches) = tokio::sync::mpsc::unbounded_channel();
    let harness = mount_at(
        directory,
        project,
        Some(global.clone()),
        Arc::new(Recorder(sender)),
    )
    .await;

    assert_eq!(
        status(&harness, "user").await.transport,
        Some(McpTransport::Http)
    );
    assert_eq!(status(&harness, "scoped").await.scope, McpScope::Local);
    assert_eq!(status(&harness, "invalid").await.transport, None);
    assert!(
        !harness
            .mcp
            .servers()
            .await
            .unwrap()
            .iter()
            .any(|s| s.name == "removed")
    );
    let command = tokio::time::timeout(Duration::from_secs(20), launches.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(command.command, "local");
    assert_eq!(command.args, ["-I", "a", "-I", "b"]);
    assert_eq!(command.env.len(), 1);
    assert_eq!(command.env["KEEP"], "ok");
    let original: Value =
        serde_json::from_slice(&std::fs::read(&harness.home.global_store).unwrap()).unwrap();
    assert_eq!(original, global);

    harness.fiber.dispose().await.unwrap();
}

/// 用户级的服务器保存在全局状态文件里，与重构前的产品兼容；文件里的其他字段不变。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn user_scope_servers_are_kept_in_the_global_state_file() {
    // 这个文件里还有其他功能的字段。
    let harness = mount_with(json!({}), Some(json!({ "numStartups": 3_i64 }))).await;
    let state_file = &harness.home.global_store;
    let shown = harness.home.shown();

    let mut added = request(
        "user",
        McpTransportConfig::Stdio {
            command: "missing-program".to_owned(),
            args: Vec::new(),
            env: Default::default(),
        },
        true,
    );
    added.scope = Some(McpScope::User);
    harness.mcp.add(added).await.unwrap();

    let status = status(&harness, "user").await;
    assert_eq!(status.scope, McpScope::User);
    assert_eq!(status.config_path.as_deref(), Some(shown.as_str()));
    let value: Value =
        serde_json::from_str(&std::fs::read_to_string(&state_file).unwrap()).unwrap();
    assert_eq!(value["numStartups"], 3_i64);
    assert!(value["mcpServers"]["user"].is_object());

    harness.mcp.remove("user", None).await.unwrap();
    let value: Value =
        serde_json::from_str(&std::fs::read_to_string(&state_file).unwrap()).unwrap();
    assert_eq!(value["numStartups"], 3_i64);
    assert_eq!(value["mcpServers"], json!({}));

    harness.fiber.dispose().await.unwrap();
}

/// 项目本地的服务器保存在全局状态文件里当前工作目录的条目下，同样不影响文件里的
/// 其他字段。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_scope_servers_are_kept_under_the_working_directory() {
    let harness = mount_with(json!({}), Some(json!({ "numStartups": 3_i64 }))).await;
    let mut added = request(
        "local",
        McpTransportConfig::Stdio {
            command: "missing-program".to_owned(),
            args: Vec::new(),
            env: Default::default(),
        },
        true,
    );
    added.scope = Some(McpScope::Local);
    let outcome = harness.mcp.add(added).await.unwrap();
    assert_eq!(outcome.status.scope, McpScope::Local);

    let status = status(&harness, "local").await;
    assert_eq!(status.scope, McpScope::Local);
    assert_eq!(
        status.config_path.as_deref(),
        Some(harness.home.shown().as_str())
    );
    let key = harness
        ._directory
        .path()
        .to_string_lossy()
        .replace('\\', "/");
    let value: Value =
        serde_json::from_str(&std::fs::read_to_string(&harness.home.global_store).unwrap())
            .unwrap();
    assert_eq!(value["numStartups"], 3_i64);
    assert_eq!(
        value["projects"][key.as_str()]["mcpServers"]["local"]["command"],
        "missing-program"
    );
    // 用户级的位置没有被占用。
    assert!(value.get("mcpServers").is_none());

    let removed = harness
        .mcp
        .remove("local", Some(McpScope::Local))
        .await
        .unwrap();
    assert_eq!(removed.scope, McpScope::Local);
    assert_eq!(
        removed.config_path.as_deref(),
        Some(harness.home.shown().as_str())
    );
    let value: Value =
        serde_json::from_str(&std::fs::read_to_string(&harness.home.global_store).unwrap())
            .unwrap();
    assert_eq!(value["numStartups"], 3_i64);
    assert!(
        value["projects"][key.as_str()]["mcpServers"]
            .get("local")
            .is_none()
    );

    harness.fiber.dispose().await.unwrap();
}

/// 已连接服务器的摘要可以同步读取，供组装请求的上下文使用；它随连接和断开更新。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn connected_servers_are_available_without_waiting() {
    let harness = mount(json!({ "test": stdio_server::server_config() })).await;
    assert_eq!(
        harness.mcp.connected_servers(),
        vec![mcp_contracts::McpServerSummary {
            name: "test".to_owned(),
            tool_count: 3,
        }]
    );

    harness.mcp.disconnect("test").await.unwrap();
    assert!(
        harness.mcp.connected_servers().is_empty(),
        "after disconnect"
    );

    harness.mcp.connect("test").await.unwrap();
    assert_eq!(harness.mcp.connected_servers().len(), 1, "after reconnect");

    harness.fiber.dispose().await.unwrap();
}

fn transport_of(config: &Value) -> McpTransportConfig {
    serde_json::from_value(config.clone()).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn requests_that_cannot_be_satisfied_are_rejected_before_anything_is_written() {
    let harness = mount(json!({})).await;

    let mut bad_name = request(
        "not allowed",
        transport_of(&stdio_server::server_config()),
        true,
    );
    bad_name.name = "has spaces".to_owned();
    assert!(matches!(
        harness.mcp.add(bad_name).await.unwrap_err(),
        McpError::Invalid(_)
    ));

    let market = McpAddRequest {
        name: "market".to_owned(),
        source: McpAddSource::Market {
            mcp_id: "example".to_owned(),
            version: None,
        },
        scope: None,
        overwrite: true,
        persist: true,
        session_id: None,
    };
    assert!(matches!(
        harness.mcp.add(market).await.unwrap_err(),
        McpError::Unsupported(_)
    ));

    let mut unwritable = request("locked", transport_of(&stdio_server::server_config()), true);
    unwritable.scope = Some(McpScope::Enterprise);
    assert!(matches!(
        harness.mcp.add(unwritable).await.unwrap_err(),
        McpError::Unsupported(_)
    ));

    let outcome = harness
        .mcp
        .add(request(
            "ephemeral",
            transport_of(&stdio_server::server_config()),
            false,
        ))
        .await
        .unwrap();
    assert_eq!(outcome.status.scope, McpScope::Dynamic);
    assert_eq!(outcome.status.state, McpServerState::Connected);
    assert!(outcome.status.config_path.is_none());
    assert!(
        !std::fs::read_to_string(&harness.project_file)
            .unwrap()
            .contains("ephemeral")
    );
    let removed = harness.mcp.remove("ephemeral", None).await.unwrap();
    assert_eq!(removed.scope, McpScope::Dynamic);

    let error = harness.mcp.connect("missing").await.unwrap_err();
    assert!(matches!(error, McpError::NotFound(name) if name == "missing"));

    harness.fiber.dispose().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_runtime_server_may_carry_its_plugin_in_its_name() {
    let harness = mount(json!({})).await;

    // 插件携带的服务器以 `plugin:插件名:服务器名` 登记，只保存在运行时。
    let outcome = harness
        .mcp
        .add(request(
            "plugin:team:helper",
            transport_of(&stdio_server::server_config()),
            false,
        ))
        .await
        .unwrap();
    assert_eq!(outcome.status.scope, McpScope::Dynamic);
    assert_eq!(outcome.status.state, McpServerState::Connected);

    // 写入配置文件的服务器名保持原有的规则，带冒号的名称被拒绝。
    let persisted = request(
        "plugin:team:helper",
        transport_of(&stdio_server::server_config()),
        true,
    );
    assert!(matches!(
        harness.mcp.add(persisted).await.unwrap_err(),
        McpError::Invalid(_)
    ));

    // 冒号之外的其他符号在运行时登记时也不接受。
    let dotted = request(
        "plugin.team:helper",
        transport_of(&stdio_server::server_config()),
        false,
    );
    assert!(matches!(
        harness.mcp.add(dotted).await.unwrap_err(),
        McpError::Invalid(_)
    ));

    let removed = harness
        .mcp
        .remove("plugin:team:helper", Some(McpScope::Dynamic))
        .await
        .unwrap();
    assert_eq!(removed.scope, McpScope::Dynamic);

    harness.fiber.dispose().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_that_needs_authentication_is_not_connected() {
    let harness = mount(json!({})).await;

    let outcome = harness
        .mcp
        .add(request(
            "remote",
            McpTransportConfig::Http {
                url: "https://example.test/mcp".to_owned(),
                headers: Default::default(),
            },
            true,
        ))
        .await
        .unwrap();
    // 端点不存在，握手失败；失败的原因出现在状态里。
    assert_eq!(outcome.status.state, McpServerState::Failed);
    assert_eq!(outcome.status.authenticated, Some(false));

    let error = harness
        .mcp
        .reply_elicitation("remote", None, ElicitationAction::Decline, None)
        .await
        .unwrap_err();
    assert!(matches!(error, McpError::NotFound(_)));
    assert!(harness.mcp.elicitations().await.unwrap().is_empty());

    harness.fiber.dispose().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retiring_the_plugin_withdraws_the_service_and_the_tools() {
    let harness = mount(json!({ "test": stdio_server::server_config() })).await;
    assert!(
        visible_tools(&harness)
            .iter()
            .any(|name| name == "mcp__test__echo")
    );

    harness.fiber.dispose().await.unwrap();

    let context = harness.runtime.context();
    assert!(
        context
            .reflect()
            .get::<McpService>(ServiceVisibility::Published)
            .unwrap()
            .is_none()
    );
    // 登记随连接一起回收。
    let mut names = visible_tools(&harness);
    names.retain(|name| name.starts_with("mcp__"));
    let deadline = Instant::now() + Duration::from_secs(10);
    while !names.is_empty() {
        assert!(
            Instant::now() < deadline,
            "the MCP tools were not unregistered: {names:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        names = visible_tools(&harness);
        names.retain(|name| name.starts_with("mcp__"));
    }
}

// ---- `mcp_tool` 型 Hook 的执行入口 ----

/// `mcp_tool` 型 Hook 发起的一次调用：调用方是一个普通的会话，截止时间在半分钟后。
fn hook_request(
    harness: &Harness,
    server: &str,
    tool: &str,
    arguments: Value,
) -> McpToolHookRequest {
    let caller = harness
        .authority
        .caller(
            AgentId::new("hook"),
            SessionId::new("hook-session"),
            Vec::new(),
        )
        .unwrap();
    McpToolHookRequest {
        caller,
        session_id: SessionId::new("hook-session"),
        server: server.to_owned(),
        tool: tool.to_owned(),
        arguments,
        event_input: json!({ "hook_event_name": "Elicitation" }),
        deadline: Instant::now() + Duration::from_secs(30),
        cancellation: CancellationToken::new(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hook_call_runs_on_the_existing_connection() {
    let harness = mount(json!({ "test": stdio_server::server_config() })).await;

    let output = harness
        .hooks
        .0
        .execute(hook_request(
            &harness,
            "test",
            "echo",
            json!({ "text": "hello" }),
        ))
        .await
        .unwrap();
    assert!(!output.is_error);
    // 内容是服务器给出的原始内容块。
    assert_eq!(
        output.content,
        json!([{ "type": "text", "text": "echo: hello" }])
    );
    assert!(output.structured.is_none());
    // 调用没有新建连接：服务器仍然只有启动时建立的那一条。
    assert_eq!(harness.mcp.connected_servers().len(), 1);

    // 服务器报告的错误作为结果返回，与模型的工具调用一致。
    let output = harness
        .hooks
        .0
        .execute(hook_request(&harness, "test", "fail", json!({})))
        .await
        .unwrap();
    assert!(output.is_error);
    assert_eq!(output.content[0]["text"], "the tool refuses to run");

    harness.fiber.dispose().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hook_call_to_an_unconnected_server_fails_without_waiting() {
    let harness = mount(json!({})).await;

    let started = Instant::now();
    let error = harness
        .hooks
        .0
        .execute(hook_request(&harness, "test", "echo", json!({})))
        .await
        .expect_err("the server is not configured");
    assert!(
        matches!(&error, McpToolHookError::ServerNotConnected(name) if name == "test"),
        "{error:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the call must not wait for a connection"
    );
    assert!(
        harness.mcp.connected_servers().is_empty(),
        "no connection is started implicitly"
    );

    harness.fiber.dispose().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hook_call_reports_a_disabled_or_missing_tool() {
    let mut config = stdio_server::server_config();
    config["tools"] = json!([{ "name": "fail", "enabled": false }]);
    let harness = mount(json!({ "test": config })).await;

    // 配置里禁用的工具：有明确的拒绝原因。
    let error = harness
        .hooks
        .0
        .execute(hook_request(&harness, "test", "fail", json!({})))
        .await
        .expect_err("the tool is disabled");
    assert!(
        matches!(&error, McpToolHookError::Denied(server, tool) if server == "test" && tool == "fail"),
        "{error:?}"
    );

    // 服务器不提供的工具。
    let error = harness
        .hooks
        .0
        .execute(hook_request(&harness, "test", "missing", json!({})))
        .await
        .expect_err("the tool is not offered");
    assert!(
        matches!(&error, McpToolHookError::ToolNotFound(server, tool) if server == "test" && tool == "missing"),
        "{error:?}"
    );

    harness.fiber.dispose().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hook_call_honours_the_deadline_and_the_cancellation() {
    let harness = mount(json!({ "test": stdio_server::server_config() })).await;

    // 截止时间已经过去：不发出调用，立即以超时结束。
    let mut request = hook_request(&harness, "test", "echo", json!({ "text": "sleep:600" }));
    request.deadline = Instant::now() - Duration::from_secs(1);
    let started = Instant::now();
    let error = harness
        .hooks
        .0
        .execute(request)
        .await
        .expect_err("the deadline has passed");
    assert!(matches!(error, McpToolHookError::Timeout), "{error:?}");
    assert!(started.elapsed() < Duration::from_secs(1));

    // 调用进行中被取消。
    let request = hook_request(&harness, "test", "echo", json!({ "text": "sleep:600" }));
    request.cancellation.cancel();
    let started = Instant::now();
    let error = harness
        .hooks
        .0
        .execute(request)
        .await
        .expect_err("the call was cancelled");
    assert!(matches!(error, McpToolHookError::Cancelled), "{error:?}");
    assert!(started.elapsed() < Duration::from_millis(500));

    // 测试用的服务器逐个处理请求，等它做完被取消的那一次再结束。
    tokio::time::sleep(Duration::from_millis(700)).await;
    harness.fiber.dispose().await.unwrap();
}
/// 代理定义里内联声明的 MCP 服务器：随代理的开始登记，随代理的关闭移除。
mod agent_definition_servers {
    use super::{Harness, mount};
    use agent_runtime_contracts::execution_and_scheduling::{
        AgentContext, AgentPresenterMcpServer,
    };
    use agent_runtime_contracts::services::execution_and_scheduling::events::{
        AgentDisposedEvent, AgentLifecycle, AgentLoopStart, AgentLoopStartEvent, EventEnvelope,
    };
    use codeagent_plugin_subagent_management::{AgentCatalog, SubagentConfig};
    use cordis_plugin_sdk::Event as _;
    use cordis_plugin_sdk::{DispatchMode, EventRouting, InjectSpec, Plugin, PluginRunContext};
    use serde_json::json;
    use std::{collections::BTreeMap, convert::Infallible, io, sync::Arc};
    use subagent_management_contracts::SubagentCatalogService;

    /// 把一个子代理目录发布到运行时，与真实的挂载方式相同。
    struct Catalogue(SubagentCatalogService);

    impl Plugin for Catalogue {
        type Config = ();
        type Input = ();
        type PrepareError = Infallible;
        type ApplyError = io::Error;

        fn name(&self) -> &str {
            "test.subagent.catalogue"
        }

        fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
            Ok(())
        }

        fn inject(&self, (): &Self::Input) -> InjectSpec {
            InjectSpec::none()
        }

        async fn apply(&self, context: PluginRunContext, (): &Self::Input) -> io::Result<()> {
            context
                .provide(Arc::new(self.0.clone()))
                .map(|_| ())
                .map_err(io::Error::other)
        }
    }

    /// 登记表当前列出的服务器名称，按名称排序。
    async fn server_names(harness: &Harness) -> Vec<String> {
        let mut names: Vec<String> = harness
            .mcp
            .servers()
            .await
            .unwrap()
            .into_iter()
            .map(|status| status.name)
            .collect();
        names.sort();
        names
    }

    /// 像运行时一样，通知一个带内联服务器的代理开始运行。
    async fn loop_starts(harness: &Harness, session: &str, agent_type: &str) {
        let mut agent_context: AgentContext = serde_json::from_value(json!({
            "identity": {
                "runtime_id": "runtime",
                "session_id": session,
                "agent_instance_id": "instance",
            },
            "generation": 1,
            "agent_id": "agent",
            "parent_agent_id": "parent",
            "agent_name": agent_type,
            "agent_type": agent_type,
            "system_prompt": "You review changes.",
            "presenter": {},
        }))
        .unwrap();
        // 端口 9 没有服务在监听：连接会失败，但登记照常完成，测试不依赖任何服务器。
        agent_context.presenter.mcp_servers =
            Some(vec![AgentPresenterMcpServer::Inline(BTreeMap::from([
                ("type".to_owned(), json!("http")),
                ("url".to_owned(), json!("http://127.0.0.1:9/mcp")),
            ]))]);
        let envelope = EventEnvelope::new(
            "event-1".to_owned(),
            AgentLoopStartEvent::NAME,
            "2026-12-15T00:00:00.000Z".to_owned(),
            AgentLoopStart {
                session_id: agent_context.identity.session_id.clone(),
                submission_id: serde_json::from_value(json!("submission-1")).unwrap(),
                agent_context,
            },
        )
        .with_session_id(session.to_owned());
        harness
            .runtime
            .context()
            .with_event_routing(EventRouting::Broadcast)
            .events()
            .dispatch::<AgentLoopStartEvent>(DispatchMode::Parallel, envelope)
            .unwrap()
            .collect()
            .await
            .unwrap();
    }

    /// 像运行时一样，通知一个代理实例已经关闭。
    async fn agent_closes(harness: &Harness, session: &str) {
        let lifecycle: AgentLifecycle = serde_json::from_value(json!({
            "identity": {
                "runtime_id": "runtime",
                "session_id": session,
                "agent_instance_id": "instance",
            },
            "agent_state": {
                "status": "Idle",
                "loop_status": "Idle",
                "agent_status": "Disposed",
            },
            "run_id": null,
            "agent_kind": null,
        }))
        .unwrap();
        let envelope = EventEnvelope::new(
            "event-2".to_owned(),
            AgentDisposedEvent::NAME,
            "2026-12-15T00:00:01.000Z".to_owned(),
            lifecycle,
        )
        .with_session_id(session.to_owned());
        harness
            .runtime
            .context()
            .with_event_routing(EventRouting::Broadcast)
            .events()
            .dispatch::<AgentDisposedEvent>(DispatchMode::Parallel, envelope)
            .unwrap()
            .collect()
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn inline_servers_follow_the_lifetime_of_their_agent() {
        let harness = mount(json!({})).await;
        let user = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let user_agents = user.path().join("agents");
        let project_agents = project.path().join("agents");
        std::fs::create_dir_all(&user_agents).unwrap();
        std::fs::create_dir_all(&project_agents).unwrap();
        std::fs::write(
            user_agents.join("reviewer.md"),
            "---\nname: reviewer\ndescription: Reviews changes\n---\nYou review changes.\n",
        )
        .unwrap();
        std::fs::write(
            project_agents.join("auditor.md"),
            "---\nname: auditor\ndescription: Audits changes\n---\nYou audit changes.\n",
        )
        .unwrap();
        let catalogue = SubagentCatalogService::new(AgentCatalog::load(&SubagentConfig::new(
            &user_agents,
            &project_agents,
        )));
        harness
            .runtime
            .context()
            .plugin(Catalogue(catalogue), ())
            .await
            .unwrap();
        assert!(server_names(&harness).await.is_empty());

        // 用户级定义的内联服务器：代理开始时登记。
        loop_starts(&harness, "session-1", "reviewer").await;
        let names = server_names(&harness).await;
        let registered: Vec<&String> = names
            .iter()
            .filter(|name| name.starts_with("agent:reviewer:"))
            .collect();
        assert_eq!(registered.len(), 1, "{names:?}");
        assert!(registered[0].ends_with("-0"), "{}", registered[0]);

        // 项目级定义的内联服务器不登记：它可能来自克隆下来的代码仓库。
        loop_starts(&harness, "session-2", "auditor").await;
        let names = server_names(&harness).await;
        assert!(
            !names.iter().any(|name| name.starts_with("agent:auditor:")),
            "{names:?}"
        );
        assert_eq!(names.len(), 1, "{names:?}");

        // 另一个代理实例使用自己的名称，不会覆盖前一个实例的服务器。
        loop_starts(&harness, "session-3", "reviewer").await;
        assert_eq!(server_names(&harness).await.len(), 2);

        // 代理实例关闭时，只移除它自己登记的服务器。
        agent_closes(&harness, "session-1").await;
        let names = server_names(&harness).await;
        assert_eq!(names.len(), 1, "{names:?}");
        agent_closes(&harness, "session-3").await;
        assert!(server_names(&harness).await.is_empty());
        // 再次关闭不报错，也没有东西可移除。
        agent_closes(&harness, "session-3").await;

        harness.fiber.dispose().await.unwrap();
    }
}

/// 像会话模块那样发布 `session-management/session/cwd_change`：会话的工作目录切换到了
/// `directory`。
fn change_directory(harness: &Harness, directory: impl AsRef<std::path::Path>, trusted: bool) {
    static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let payload = SessionCwdChangePayload {
        kind: CwdChangeKind::SessionDirectory,
        previous_directory: std::path::PathBuf::new(),
        directory: directory.as_ref().to_path_buf(),
        trusted,
    };
    let sequence = SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let envelope = EventEnvelope::new(
        format!("cwd-event-{sequence}"),
        "session-management/session/cwd_change".to_owned(),
        "2026-12-17T07:00:00.000Z".to_owned(),
        payload,
    )
    .with_session_id("session".to_owned());
    harness
        .runtime
        .context()
        .emit::<SessionCwdChangeEvent>(envelope)
        .unwrap();
}

/// 等到 `name` 这台服务器的状态满足 `done`。
async fn wait_state(
    harness: &Harness,
    name: &str,
    done: impl Fn(&mcp_contracts::McpServerStatus) -> bool,
) -> mcp_contracts::McpServerStatus {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let statuses = harness.mcp.servers().await.unwrap();
        if let Some(found) = statuses.iter().find(|status| status.name == name)
            && done(found)
        {
            return found.clone();
        }
        assert!(
            Instant::now() < deadline,
            "{name} did not reach the expected state: {statuses:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// 等到服务器列表满足 `done`。
async fn wait_until(
    harness: &Harness,
    mut done: impl FnMut(&[mcp_contracts::McpServerStatus]) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let statuses = harness.mcp.servers().await.unwrap();
        if done(&statuses) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the server list did not reach the expected state: {statuses:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn connected(status: &mcp_contracts::McpServerStatus) -> bool {
    status.state == McpServerState::Connected
}

fn writes_project_config(directory: &std::path::Path, servers: Value) {
    std::fs::write(
        directory.join(".mcp.json"),
        json!({ "mcpServers": servers }).to_string(),
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_project_configuration_follows_the_working_directory_of_the_session() {
    let first = tempfile::tempdir().unwrap();
    let first_path = first.path().to_path_buf();
    let harness = mount_at(
        first,
        json!({ "old": stdio_server::server_config() }),
        None,
        Arc::new(stdio_server::TestLauncher),
    )
    .await;
    wait_state(&harness, "old", connected).await;

    // 另一个目录里配置了另一台服务器。
    let second = tempfile::tempdir().unwrap();
    writes_project_config(
        second.path(),
        json!({ "new": stdio_server::server_config() }),
    );
    change_directory(&harness, second.path(), true);
    let status = wait_state(&harness, "new", connected).await;
    assert_eq!(status.scope, McpScope::Project);
    // 只在旧目录里配置的服务器被断开，它的工具随之注销。
    let listed = harness.mcp.servers().await.unwrap();
    assert!(
        listed
            .iter()
            .all(|status| status.name != "old" || status.state != McpServerState::Connected),
        "{listed:?}"
    );
    let mut visible = visible_tools(&harness);
    visible.retain(|name| name.starts_with("mcp__old__"));
    assert!(visible.is_empty(), "{visible:?}");

    // 切回原来的目录：原来的服务器重新连接，新目录的服务器被断开。
    change_directory(&harness, first_path, true);
    wait_state(&harness, "old", connected).await;
    // 新目录的服务器被断开：要么不在列表里，要么不再是已连接。
    wait_until(&harness, |statuses| {
        statuses
            .iter()
            .all(|status| status.name != "new" || status.state != McpServerState::Connected)
    })
    .await;
    let mut visible = visible_tools(&harness);
    visible.retain(|name| name.starts_with("mcp__new__"));
    assert!(visible.is_empty(), "{visible:?}");
    harness.fiber.dispose().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn servers_of_an_untrusted_directory_wait_for_an_explicit_connection() {
    let first = tempfile::tempdir().unwrap();
    let harness = mount_at(first, json!({}), None, Arc::new(stdio_server::TestLauncher)).await;
    let second = tempfile::tempdir().unwrap();
    writes_project_config(
        second.path(),
        json!({ "untrusted": stdio_server::server_config() }),
    );

    change_directory(&harness, second.path(), false);
    // 配置已经来自新的目录，但其中的服务器没有自动连接：它们会启动本机的进程。
    wait_state(&harness, "untrusted", |_| true).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let status = wait_state(&harness, "untrusted", |_| true).await;
    assert_ne!(status.state, McpServerState::Connected, "{status:?}");
    assert!(status.tools.is_empty(), "{status:?}");

    // 用户显式连接之后才连接。
    let connected_status = harness.mcp.connect("untrusted").await.unwrap();
    assert_eq!(connected_status.state, McpServerState::Connected);
    assert_eq!(connected_status.tools.len(), 3);
    harness.fiber.dispose().await.unwrap();
}

/// A shadowed OpenCode source cannot disable its same-name native winner.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sdv_removing_shadowed_compat_does_not_disable_native_server() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join("opencode.json"),
        json!({
            "mcp": { "shared": { "type": "local", "command": ["compat-command"] } }
        })
        .to_string(),
    )
    .unwrap();
    let harness = mount_with_user_settings(
        directory,
        json!({"shared": stdio_server::server_config()}),
        r#"{"opencodeCompat":true}"#,
    )
    .await;
    assert_eq!(status(&harness, "shared").await.origin, None);
    assert!(matches!(
        harness.mcp.remove("shared", Some(McpScope::OpenCode)).await,
        Err(mcp_contracts::McpError::Conflict(_))
    ));
    assert!(
        !harness
            ._directory
            .path()
            .join(".cac/settings.local.json")
            .exists()
    );
    harness.fiber.dispose().await.unwrap();
}

/// Plugin registration never approves a same-name project entry or starts a duplicate command.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sdv_plugin_registration_cannot_consent_for_a_manual_entry() {
    let directory = tempfile::tempdir().unwrap();
    let name = "plugin:team:shadow";
    let config = stdio_server::server_config();
    let harness = mount_with_user_settings(
        directory,
        json!({ (name): config.clone() }),
        r#"{"enableAllProjectMcpServers":false}"#,
    )
    .await;
    assert_eq!(status(&harness, name).await.state, McpServerState::Pending);
    for plugin in [name, "plugin:team:duplicate-command"] {
        let outcome = harness
            .mcp
            .add(request(plugin, transport_of(&config), false))
            .await
            .unwrap();
        assert_eq!(outcome.status.state, McpServerState::Disabled);
        assert_eq!(
            outcome.status.origin,
            Some(mcp_contracts::McpConfigOrigin::Plugin)
        );
        harness
            .mcp
            .remove(plugin, Some(McpScope::Dynamic))
            .await
            .unwrap();
    }
    let manual = status(&harness, name).await;
    assert_eq!(manual.state, McpServerState::Pending);
    assert_eq!(manual.scope, McpScope::Project);
    harness.fiber.dispose().await.unwrap();
}
