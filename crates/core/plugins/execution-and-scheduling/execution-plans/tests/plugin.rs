//! 插件生命周期：在真实 Cordis 运行时上挂载与卸载，并检验装配方拒绝跨 L2 的组件。
//!
//! `ExecutionPlansPlugin` 需要四个服务：工具运行时、对话运行时、会话服务和会话元数据服务。所以
//! 每次挂载之前都先发布它们的替身。另外三个服务（模型服务、斜杠命令注册表、HTTP 服务）是可选的，
//! 各自只影响一个入口或一项能力。

#[path = "support/mod.rs"]
mod support;

use std::sync::{Arc, Mutex};
use std::{convert::Infallible, io};

use agent_runtime_contracts::execution_and_scheduling::{InputOrigin, LoopOutcome};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use codeagent_plugin_execution_plans::goal::command::{COMMAND_DESCRIPTION, COMMAND_NAME};
use codeagent_plugin_execution_plans::goal::http::GOAL_PATH;
use codeagent_plugin_execution_plans::goal::service::GoalServiceHandle;
use codeagent_plugin_execution_plans::goal::state::GoalStatus;
use codeagent_plugin_execution_plans::goal::tools::{GET_GOAL_TOOL, UPDATE_GOAL_TOOL};
use codeagent_plugin_execution_plans::{ExecutionPlansConfig, ExecutionPlansPlugin, Factory};
use context_management_contracts::QuerySource;
use context_management_contracts::context::context::events::{
    PreContextDecision, PreContextPayload,
};
use context_management_contracts::context::service::context::events::ContextPreContextEvent;
use context_management_contracts::session::service::{SessionMetaService, SessionService};
use cordis_plugin_sdk::{
    CallbackError, FiberState, InjectSpec, Listener, Plugin, PluginRunContext, Runtime, Service,
};
use core_contracts::ModelRef;
use core_runtime_services::http_server::HttpServerService;
use model_access_contracts::LlmRuntimeService;
use model_access_contracts::inference::ToolSchema;
use model_selection_contracts::services::ModelSelector;
use skill_command_contracts::{
    SlashCommandContext, SlashCommandRegistryService, SlashCommandResult,
};
use support::{FakeSessionMeta, Missing, PluginHarness, sample_goal};

/// 归属另一个逻辑插件的 Cordis 组件；任何生命周期方法被调用都说明顺序错了。
struct Foreign;

impl Plugin for Foreign {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.foreign.component"
    }

    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        panic!("foreign component must not be prepared")
    }

    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, _: PluginRunContext, _: &()) -> Result<(), io::Error> {
        panic!("foreign component must not be applied")
    }
}

/// 插件挂载并卸载：四个必需服务都在位时代次进入活动状态，卸载后处于已处置状态，清理没有失败。
#[tokio::test]
async fn the_plugin_mounts_and_unmounts_on_a_real_runtime() {
    let mut harness = PluginHarness::new();
    let fiber = harness.mount_or_panic().await;

    // `activate` 等到组件就绪才返回：此时它应当处于活动状态，而不是停在等待依赖上。
    assert_eq!(
        fiber.state().state,
        FiberState::Active,
        "a plugin whose dependencies are published reaches the active state"
    );

    let report = harness.dispose().await;
    assert!(
        report.cleanup_failures.is_empty(),
        "unmounting leaves nothing behind to clean up"
    );
    assert_eq!(report.final_snapshot.state, FiberState::Disposed);
}

#[tokio::test]
async fn the_factory_rejects_a_component_from_another_logical_owner() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let error = Factory
        .activate(&runtime.context(), Foreign, ())
        .await
        .err()
        .expect("a component from another logical plugin is rejected");
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn the_plugin_declares_its_dependencies() {
    let entries = ExecutionPlansPlugin
        .inject(&ExecutionPlansConfig {
            tool_authority: Arc::new(tool_execution_contracts::ToolAuthority::new()),
            evaluator: None,
            workflow: None,
        })
        .entries();
    // 十个依赖都在声明里：四个必需的构成 goal 的工作面，六个可选的各自只影响一个入口或一项能力。
    for name in [
        tool_execution_contracts::ToolRuntimeService::NAME,
        AgentRuntimeService::NAME,
        SessionService::NAME,
        SessionMetaService::NAME,
        LlmRuntimeService::NAME,
        ModelSelector::NAME,
        HttpServerService::NAME,
        SlashCommandRegistryService::NAME,
        task_jobs_contracts::services::TaskJobsService::NAME,
        subagent_contracts::services::SubagentService::NAME,
    ] {
        assert!(
            entries.iter().any(|entry| entry.name == name),
            "{name} is declared in {entries:?}"
        );
    }
    let mut required: Vec<&str> = entries
        .iter()
        .filter(|entry| entry.required)
        .map(|entry| entry.name)
        .collect();
    required.sort_unstable();
    let mut expected = vec![
        tool_execution_contracts::ToolRuntimeService::NAME,
        AgentRuntimeService::NAME,
        SessionService::NAME,
        SessionMetaService::NAME,
    ];
    expected.sort_unstable();
    assert_eq!(
        required, expected,
        "goal cannot work without the tool runtime, the agent runtime, the session or its metadata"
    );
}

/// 三个可选的服务都不在位时，插件照常激活：目标可以读写，两个目标工具已经注册，只是没有命令
/// 和 HTTP 接口（设计 9.3.5 节、D-44）。
#[tokio::test]
async fn the_plugin_activates_without_the_optional_services() {
    let mut harness = PluginHarness::new()
        .without_model()
        .without_slash_registry()
        .without_http_server();
    let fiber = harness.mount_or_panic().await;
    assert_eq!(
        fiber.state().state,
        FiberState::Active,
        "the optional services are not needed to activate"
    );
    assert!(
        harness.published_goal_service().is_some(),
        "the goal service is published without the optional services"
    );
    // 运行时是必需依赖，所以目标可以启动运行；评估器在模型服务缺席时按评估失败工作，不影响装配。
    // 调用按约定经过服务引用上的 `call_async`，写法与下面的用例相同。
    let service = harness
        .runtime()
        .context()
        .lease::<GoalServiceHandle>()
        .expect("the goal service is published under its name");
    service
        .call_async(|service| async move {
            service
                .set(&"s".into(), "迁移到 Y", None, false)
                .await
                .expect("the goal is saved");
            service
                .submit(&"s".into(), "first_turn")
                .await
                .expect("the runtime is present, so the first run is submitted");
        })
        .await;
    assert_eq!(harness.runtime.requests().len(), 1);
    // 退役会等到这个提供方的所有租约都释放：先放开测试自己持有的租约。
    drop(service);
    // 这个宿主上没有发布斜杠命令注册表，也没有 HTTP 服务：两个入口都没有登记。
    assert!(
        harness.slash_registry.names().is_empty(),
        "no /goal command is registered without a slash command registry"
    );
    assert!(
        harness.http_server.routes().is_empty(),
        "no goal route is registered without an HTTP server"
    );
    harness.dispose().await;
}

/// 插件挂载之后做了三件事：发布 goal 的业务接口，登记 Turn 用量核算，登记续推询问。
///
/// 第三个监听器（工具可见性）由 [`the_plugin_registers_the_visibility_listener`] 覆盖。
#[tokio::test]
async fn the_plugin_publishes_the_goal_service_and_registers_both_listeners() {
    let meta = FakeSessionMeta::new();
    meta.insert(
        "goal",
        "thread_goal",
        serde_json::to_value(sample_goal()).expect("a goal serializes"),
    );
    let mut harness = PluginHarness::new().with_meta(meta.clone());
    harness.mount_or_panic().await;

    // 1. 发布的服务：挂载之后按名字能在宿主的服务目录里找到。调用按约定经过 `call_async`。
    let context = support::capture_context(harness.runtime()).await;
    let service = harness
        .runtime()
        .context()
        .lease::<GoalServiceHandle>()
        .expect("the goal service is published under its name");
    let status = service
        .call_async(|service| async move {
            service
                .get(&"s".into())
                .await
                .expect("the goal is readable")
                .map(|goal| goal.status)
        })
        .await;
    assert_eq!(status, Some(GoalStatus::Active));

    // 2. Turn 用量核算：插件登记的监听器把这一轮的用量累加到目标上。
    support::publish_after_turn_end(&context, usage(10)).await;
    let tokens = service
        .call_async(|service| async move {
            service
                .get(&"s".into())
                .await
                .expect("the goal is readable")
                .map(|goal| goal.tokens_used)
        })
        .await;
    assert_eq!(
        tokens,
        Some(10),
        "the turn accounting listener is registered"
    );

    // 3. 续推询问：插件登记的监听器读目标并答复。询问的输入来源是用户，目标在进行中，
    //    所以答复是续推。
    let decided = support::publish_continuation(
        &context,
        support::input(LoopOutcome::Completed, InputOrigin::User, false),
    )
    .await;
    assert!(
        matches!(
            decided,
            agent_runtime_contracts::services::execution_and_scheduling::events::RunContinuation::Continue { .. }
        ),
        "the continuation listener answers an inquiry for an active goal: {decided:?}"
    );
    assert_eq!(
        meta.writes(),
        1,
        "the usage before the inquiry is saved with the continuation"
    );

    // 退役会等到这个提供方的所有租约都释放：先放开测试自己持有的租约和上下文。
    drop(service);
    drop(context);
    let report = harness.dispose().await;
    assert!(
        report.cleanup_failures.is_empty(),
        "unmounting withdraws the listeners without cleanup failures"
    );
}

/// 插件挂载之后登记了工具可见性的监听器：子代理会话的 `pre/context` 载荷到达下游时，两个目标工具
/// 已经不在工具名单里；交互式会话里它们仍在。
#[tokio::test]
async fn the_plugin_registers_the_visibility_listener() {
    let mut harness = PluginHarness::new();
    harness.mount_or_panic().await;

    // 与 session-management 的分发方式相同：按 waterfall 发布，链尾给出不带覆盖项的 `Final`。
    // 这里只登记观察工具名单的下游监听器；goal 的 mapper 由被测插件的装配登记。
    let context = support::capture_context(harness.runtime()).await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let recorder = Arc::clone(&seen);
    let _observer = context
        .on(Listener::<ContextPreContextEvent>::around(
            move |_, payload, next| {
                let recorder = Arc::clone(&recorder);
                Box::pin(async move {
                    *recorder.lock().expect("the seen tool list is writable") =
                        payload.tools.iter().map(|tool| tool.name.clone()).collect();
                    next.run(payload).await
                })
            },
        ))
        .expect("the downstream observer is registered");
    for (query_source, expected) in [
        ("subagent", &["Read"][..]),
        ("main", &["Read", "get_goal"][..]),
    ] {
        let payload = PreContextPayload {
            session_id: "s".into(),
            revision: None,
            model: ModelRef {
                provider_id: None,
                model_id: "model-x".into(),
            },
            query_source: QuerySource(query_source.into()),
            messages: Vec::new(),
            tools: vec![tool_schema("Read"), tool_schema(GET_GOAL_TOOL)],
        };
        context
            .waterfall::<ContextPreContextEvent, _, _>(payload, |payload| async move {
                Ok::<_, CallbackError>(passthrough(payload))
            })
            .await
            .expect("the pre/context event is dispatched");
        assert_eq!(
            seen.lock().expect("the seen tool list is readable").clone(),
            expected,
            "the tool list a downstream listener sees when query_source is {query_source}"
        );
    }

    // 退役会等到这个提供方的所有租约都释放：先放开测试自己持有的上下文。
    drop(_observer);
    drop(context);
    let report = harness.dispose().await;
    assert!(
        report.cleanup_failures.is_empty(),
        "unmounting withdraws the visibility listener without cleanup failures"
    );
}

/// 可选的斜杠命令注册表和 HTTP 服务都在位时，插件把两个入口都接上：`/goal` 命令登记在注册表上，
/// 目标接口登记为 HTTP 路由；两条入口与运行时接通，创建目标后向运行时提交第一条输入（设计 9.3.5
/// 节、10.5.1 节）。
#[tokio::test]
async fn the_plugin_registers_the_command_and_the_route_when_they_are_present() {
    let mut harness = PluginHarness::new();
    harness.mount_or_panic().await;
    let registry = harness.slash_registry.clone();
    let http_server = harness.http_server.clone();

    // 1. `/goal` 命令：名称和描述按设计登记，没有别名。
    assert_eq!(registry.names(), [COMMAND_NAME]);
    assert_eq!(
        registry.description(COMMAND_NAME).as_deref(),
        Some(COMMAND_DESCRIPTION)
    );

    // 2. HTTP 路由：只有一条，方法与路径是设计规定的。
    assert_eq!(
        http_server.routes(),
        [(agent_plugin_http::Method::POST, GOAL_PATH.to_owned())]
    );

    // 3. 运行时：经 HTTP 接口创建一个目标，运行时替身收到一条输入。
    let response = http_server
        .send(
            axum::http::Request::builder()
                .method(axum::http::Method::POST)
                .uri("/api/v2/session/s/goal")
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(
                    serde_json::json!({"action": "set", "objective": "迁移到 Y"}).to_string(),
                ))
                .expect("the request is built"),
        )
        .await;
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    assert_eq!(harness.runtime.requests().len(), 1);

    // 命令入口与 HTTP 入口读写同一个业务接口：`/goal status` 读到刚才创建的目标。
    let answer = registry
        .dispatch("goal", "status", &command_context())
        .await
        .expect("the /goal command is registered");
    let SlashCommandResult::Text(text) = answer else {
        panic!("the /goal command answers with text");
    };
    assert!(text.contains("目标文本：迁移到 Y"), "{text}");

    // 插件代次退出时命令随之注销。
    harness.dispose().await;
    assert!(
        registry.names().is_empty(),
        "the /goal command is unregistered with its plugin generation"
    );
}

/// 目标接口拒绝不存在的合法会话，并返回统一的会话资源错误。
#[tokio::test]
async fn the_goal_route_returns_session_not_found_for_an_unknown_session() {
    let mut harness = PluginHarness::new();
    harness.mount_or_panic().await;

    let response = harness
        .http_server
        .send(
            axum::http::Request::builder()
                .method(axum::http::Method::POST)
                .uri("/api/v2/session/00000000-0000-4000-8000-000000000001/goal")
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(
                    serde_json::json!({"action": "show"}).to_string(),
                ))
                .expect("the request is built"),
        )
        .await;
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("the response body is readable");
    let body: serde_json::Value = serde_json::from_slice(&body).expect("the error is JSON");

    assert_eq!(status, axum::http::StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], "not_found", "{body}");
    assert_eq!(body["error"]["error_code"], "session.not_found", "{body}");
    assert_eq!(body["error"]["message"], "session not found", "{body}");

    harness.dispose().await;
}

/// 会话存在性后端故障仍按服务端错误返回，而不是伪装成资源不存在。
#[tokio::test]
async fn the_goal_route_returns_server_error_when_session_lookup_fails() {
    let mut harness = PluginHarness::new();
    harness.session.fail_session_exists();
    harness.mount_or_panic().await;

    let response = harness
        .http_server
        .send(
            axum::http::Request::builder()
                .method(axum::http::Method::POST)
                .uri("/api/v2/session/s/goal")
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(
                    serde_json::json!({"action": "show"}).to_string(),
                ))
                .expect("the request is built"),
        )
        .await;
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("the response body is readable");
    let body: serde_json::Value = serde_json::from_slice(&body).expect("the error is JSON");

    assert_eq!(
        status,
        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
        "{body}"
    );
    assert_eq!(
        body["error"]["error_code"], "session.server_error",
        "{body}"
    );

    harness.dispose().await;
}

// ---------------------------------------------------------------------------
// 工具的注册、撤回与清理
// ---------------------------------------------------------------------------

/// 挂载之后发布了业务接口，并把两个目标工具注册到工具授权域的根作用域下：注册的顺序是先
/// `get_goal` 后 `update_goal`，两个都是启用的。
#[tokio::test]
async fn activation_publishes_the_goal_service_and_registers_both_tools() {
    let mut harness = PluginHarness::new();
    let fiber = harness.mount_or_panic().await;
    assert_eq!(fiber.state().state, FiberState::Active);

    assert!(
        harness.published_goal_service().is_some(),
        "the goal service is published"
    );
    assert_eq!(
        harness.active_tool_names(),
        [GET_GOAL_TOOL, UPDATE_GOAL_TOOL],
        "exactly the two goal tools are registered"
    );
    assert_eq!(
        harness.tools.events(),
        vec![
            format!("register:{GET_GOAL_TOOL}"),
            format!("register:{UPDATE_GOAL_TOOL}"),
        ],
        "the tools are registered in assembly order"
    );
    assert!(
        harness.tools.all_enabled(),
        "a disabled registration would be invisible to the model"
    );
    harness.dispose().await;
}

/// 四个必需服务各缺席一次时装配失败，并且不留下任何东西：业务接口没有发布，也没有注册任何工具。
///
/// 缺席用空槽位表达：依赖门禁对空槽位放行，插件的 `apply` 才会真的读到“未发布”并返回错误。
#[tokio::test]
async fn a_missing_required_service_fails_the_activation_without_publishing() {
    for missing in [
        Missing::ToolRuntime,
        Missing::AgentRuntime,
        Missing::Session,
        Missing::SessionMeta,
    ] {
        let mut harness = PluginHarness::new().without(missing);
        let failure = harness.mount_failure().await;
        let failure = failure.unwrap_or_else(|| {
            panic!("{missing:?}: apply fails instead of publishing a partial assembly")
        });
        // 失败的原因是依赖不可用，而不是登记监听器、注册工具或登记入口时的错误。依赖门禁对
        // 空槽位放行，所以失败来自插件的 `apply` 取服务时得到的依赖缺失原因，带着缺席的服务名。
        assert!(
            failure.contains("Dependency(Missing") && failure.contains(missing.service_name()),
            "{missing:?}: the cause is the missing dependency: {failure}"
        );
        assert!(
            harness.published_goal_service().is_none(),
            "{missing:?}: nothing is published when a required service is missing"
        );
        assert!(
            harness.tools.registered_names().is_empty(),
            "{missing:?}: no tool is registered when the assembly fails"
        );
    }
}

/// 没有模型服务时插件照常激活：评估器在调用时才查找模型服务，装配不依赖它。
#[tokio::test]
async fn without_a_model_service_the_plugin_still_activates() {
    let mut harness = PluginHarness::new().without_model();
    let fiber = harness.mount_or_panic().await;
    assert_eq!(
        fiber.state().state,
        FiberState::Active,
        "the model service is optional"
    );
    assert!(harness.published_goal_service().is_some());
    assert_eq!(harness.active_tool_names().len(), 2);
    harness.dispose().await;
}

/// 没有斜杠命令注册表和 HTTP 服务时插件照常激活，两个入口都不登记。
#[tokio::test]
async fn without_a_slash_registry_or_http_server_the_plugin_still_activates() {
    let mut harness = PluginHarness::new()
        .without_slash_registry()
        .without_http_server();
    let fiber = harness.mount_or_panic().await;
    assert_eq!(fiber.state().state, FiberState::Active);
    assert!(harness.published_goal_service().is_some());
    assert!(harness.slash_registry.names().is_empty());
    assert!(harness.http_server.routes().is_empty());
    harness.dispose().await;
}

/// 卸载时先注销两个工具、再逐个排空，与清理动作规定的顺序相同；之后两个工具都不在册。
#[tokio::test]
async fn disposing_unregisters_and_drains_both_tools_in_order() {
    let mut harness = PluginHarness::new();
    harness.mount_or_panic().await;
    let report = harness.dispose().await;
    assert!(
        report.cleanup_failures.is_empty(),
        "the cleanup steps swallow their own failures"
    );

    assert!(
        harness.active_tool_names().is_empty(),
        "every goal tool is unregistered"
    );
    let mut unregistered = harness.tools.unregistered_names();
    unregistered.sort_unstable();
    assert_eq!(unregistered, [GET_GOAL_TOOL, UPDATE_GOAL_TOOL]);
    let mut drained = harness.tools.drained_names();
    drained.sort_unstable();
    assert_eq!(drained, [GET_GOAL_TOOL, UPDATE_GOAL_TOOL]);
    // 先注销、后排空：两步各覆盖两个工具，顺序在事件记录里可见。
    let events = harness.tools.events();
    let cleanup = &events[2..];
    assert_eq!(cleanup.len(), 4, "{cleanup:?}");
    assert!(
        cleanup[..2]
            .iter()
            .all(|event| event.starts_with("unregister:")),
        "the registration surface is withdrawn before draining: {cleanup:?}"
    );
    assert!(
        cleanup[2..].iter().all(|event| event.starts_with("drain:")),
        "each receipt is drained after unregistering: {cleanup:?}"
    );
}

/// 卸载时清空业务接口的进程内状态：已激活的会话标记不再保留，重新挂载后重启保护重新生效
/// （设计 10.5.2 节、10.6 节）。
///
/// 清空的是被卸载的那一代自己的业务接口。所以断言落在卸载前取得的同一个接口上：只看新一代的
/// 接口说明不了问题——它是一个新的对象，本来就没有任何记录。
#[tokio::test]
async fn disposing_clears_the_in_memory_state_of_the_goal_service() {
    let mut harness = PluginHarness::new();
    harness.mount_or_panic().await;
    let retired = harness.service();
    retired.mark_activated(&"s".into());
    retired.set_pause_requested_in_run(&"s".into(), "等待用户确认");
    assert!(retired.is_activated(&"s".into()));
    assert_eq!(
        retired.pause_requested_in_run(&"s".into()).as_deref(),
        Some("等待用户确认")
    );
    // `pause_requested_in_run` 读取即清除，所以再记一次，留给卸载去清空。
    retired.set_pause_requested_in_run(&"s".into(), "等待用户确认");

    harness.dispose().await;

    assert!(
        !retired.is_activated(&"s".into()),
        "the activated marker does not survive the generation"
    );
    assert_eq!(
        retired.pause_requested_in_run(&"s".into()),
        None,
        "the pending pause request does not survive the generation"
    );

    // 重新挂载：新一代的业务接口没有任何上一代的记录，重启保护重新生效。
    harness.mount_or_panic().await;
    assert!(!harness.service().is_activated(&"s".into()));
    harness.dispose().await;
}

/// 第二个工具注册失败时，第一个工具也被撤回：注册表里不能留下没有发布方的 `get_goal`，业务
/// 接口也没有发布。
#[tokio::test]
async fn a_failed_tool_registration_leaves_no_tools_behind() {
    let mut harness = PluginHarness::new();
    harness.refuse_tool(UPDATE_GOAL_TOOL);
    let failure = harness.mount_failure().await;

    let failure = failure.expect("the assembly fails instead of activating with one tool");
    assert!(
        failure.contains("ToolRegistration"),
        "the failure names the tool registration as its cause: {failure}"
    );
    assert!(
        harness.published_goal_service().is_none(),
        "the failed assembly publishes nothing"
    );
    assert!(
        harness.tools.active_names().is_empty(),
        "get_goal is withdrawn when update_goal cannot be registered: {:?}",
        harness.tools.active_names()
    );
    // 第一个工具注册成功之后又被撤回：注销和排空各一次。
    assert_eq!(
        harness.tools.unregistered_names(),
        [GET_GOAL_TOOL],
        "the first tool is unregistered"
    );
    assert_eq!(harness.tools.drained_names(), [GET_GOAL_TOOL]);
}

/// `/goal` 命令登记失败时（名称已被别的实现占用），装配失败：两个工具都被撤回，业务接口没有
/// 发布。注册表里留下的仍然只是先前那个同名命令。
#[tokio::test]
async fn a_failed_command_registration_leaves_no_tools_behind() {
    let mut harness = PluginHarness::new();
    harness.slash_registry.preregister(COMMAND_NAME);
    let failure = harness.mount_failure().await;

    let failure = failure.expect("the assembly fails instead of activating without its command");
    assert!(
        failure.contains("CommandRegistration"),
        "the failure names the command registration as its cause: {failure}"
    );
    assert!(
        harness.published_goal_service().is_none(),
        "the failed assembly publishes nothing"
    );
    assert!(
        harness.tools.active_names().is_empty(),
        "both tools are withdrawn when the command cannot be registered: {:?}",
        harness.tools.active_names()
    );
    // 两个工具注册成功之后又被撤回：注销和排空各两次。
    let mut unregistered = harness.tools.unregistered_names();
    unregistered.sort_unstable();
    assert_eq!(unregistered, [GET_GOAL_TOOL, UPDATE_GOAL_TOOL]);
    let mut drained = harness.tools.drained_names();
    drained.sort_unstable();
    assert_eq!(drained, [GET_GOAL_TOOL, UPDATE_GOAL_TOOL]);
    // 先前登记的同名命令不受影响。
    assert_eq!(harness.slash_registry.names(), [COMMAND_NAME]);
}

/// 目标的 HTTP 路由登记失败时（HTTP 服务拒绝登记），装配失败：两个工具都被撤回，`/goal` 命令
/// 没有留在注册表上，业务接口没有发布。
#[tokio::test]
async fn a_failed_route_registration_leaves_no_tools_behind() {
    let mut harness = PluginHarness::new();
    harness.http_server.refuse_routes();
    let failure = harness.mount_failure().await;

    let failure = failure.expect("the assembly fails instead of activating without its route");
    assert!(
        failure.contains("RouteRegistration"),
        "the failure names the route registration as its cause: {failure}"
    );
    assert!(
        harness.published_goal_service().is_none(),
        "the failed assembly publishes nothing"
    );
    assert!(
        harness.tools.active_names().is_empty(),
        "both tools are withdrawn when the route cannot be registered: {:?}",
        harness.tools.active_names()
    );
    // 命令登记在路由登记之前，它的句柄随装配失败的代次一起被丢弃：命令随之注销。
    assert!(
        harness.slash_registry.names().is_empty(),
        "the command registered before the failed route does not stay behind: {:?}",
        harness.slash_registry.names()
    );
}

/// 一次来自持久化会话 `s` 的斜杠命令调用。
fn command_context() -> SlashCommandContext<'static> {
    SlashCommandContext {
        session_id: Some("s"),
        directory: None,
        cancellation: core_contracts::CancellationToken::new(),
    }
}

/// 一个只有名字有意义的工具 schema。
fn tool_schema(name: &str) -> ToolSchema {
    ToolSchema {
        name: name.into(),
        description: None,
        input_schema: serde_json::json!({"type": "object"}),
        cache_control: None,
        allowed_callers: None,
        defer_loading: None,
        eager_input_streaming: None,
        strict: None,
    }
}

/// 链尾放行：把（可能被 mapper 改写后的）载荷原样交回。
fn passthrough(payload: PreContextPayload) -> PreContextDecision {
    PreContextDecision::Continue(payload)
}

/// 一个只有 token 数的 Turn 用量。
fn usage(tokens: u64) -> agent_runtime_contracts::execution_and_scheduling::UsageSummary {
    agent_runtime_contracts::execution_and_scheduling::UsageSummary {
        prompt_tokens: tokens,
        ..Default::default()
    }
}
