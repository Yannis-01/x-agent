//! 插件身份、工厂归属检查、上游依赖声明、门控默认值、配置校验与调用方视图。
//!
//! 归属错误的组件会在 `prepare` 执行任何工作之前被拒绝，因此本文件不需要挂载任何上游服务。

use codeagent_plugin_agent_coordination::{
    AgentCoordinationConfig, AgentCoordinationPlugin, CallerView, DESCRIPTOR, Factory,
    GateSettings, PLUGIN_ID,
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Runtime};
use std::{
    collections::BTreeSet,
    convert::Infallible,
    io,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tool_execution_contracts::{ToolAccessPolicy, ToolAuthority, ToolCallContext};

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

fn config_with_teams_root(teams_root: PathBuf) -> AgentCoordinationConfig {
    // 子代理元数据与派发台账的落点由会话服务回答，配置里没有对应路径，因此这里只有团队目录。
    AgentCoordinationConfig {
        tool_authority: Arc::new(ToolAuthority::new()),
        teams_root,
        gates: GateSettings::from_pairs(&[]),
    }
}

/// 用真实的授权域构造一个工具调用上下文：调用方身份由 `ToolAuthority` 铸造。
fn tool_call_context(session: &str, agent: &str) -> ToolCallContext {
    let authority = ToolAuthority::new();
    let caller = authority
        .caller(agent.into(), session.into(), Vec::new())
        .expect("minted caller");
    let access = ToolAccessPolicy::new(caller, authority.root_scope(), None, BTreeSet::new())
        .expect("access policy in the same authority domain");
    let mut request = core_contracts::CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(10),
        "subject".into(),
    );
    request.session_id = Some(session.into());
    ToolCallContext::new(request, access).expect("request and caller agree on the session")
}

#[test]
fn the_plugin_is_registered_in_the_catalog() {
    assert_eq!(PLUGIN_ID, "agent_coordination");
    assert_eq!(
        DESCRIPTOR.crate_name,
        Some("codeagent_plugin_agent_coordination")
    );
    assert_eq!(DESCRIPTOR.plugin_id, PLUGIN_ID);
    assert!(DESCRIPTOR.delivered, "the plugin ships with this crate");
}

#[tokio::test]
async fn factory_rejects_a_component_from_another_logical_owner_before_prepare() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let error = Factory
        .activate(&runtime.context(), Foreign, ())
        .await
        .err()
        .expect("wrong owner");
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn the_plugin_declares_its_upstream_services_in_order() {
    let directory = tempfile::tempdir().expect("temporary teams root");
    let config = config_with_teams_root(directory.path().to_path_buf());
    let declared: Vec<(&str, bool)> = AgentCoordinationPlugin
        .inject(&config)
        .entries()
        .into_iter()
        .map(|entry| (entry.name, entry.required))
        .collect();
    assert_eq!(
        declared,
        vec![
            ("codeagent.tool.runtime", true),
            ("agent_runtime", true),
            ("codeagent.context.session", true),
            ("codeagent.context.session-meta", true),
            ("codeagent.subagent.catalog", true),
            ("codeagent.fs", true),
            ("codeagent.storage", true),
            ("codeagent.http_server", true),
            ("codeagent.execution.task-jobs", true),
            ("codeagent.context.attachments", false),
            ("codeagent.permission.session_mode", false),
            ("codeagent.permission.session_mode.query", false),
            ("codeagent.approval.pending_asks", false),
            ("codeagent.feature-flags", false),
            // 传输适配器在场时登记 5 条团队事件的公开投影；缺席时团队能力照常可用。
            ("codeagent.public-event-mappings", false),
            ("codeagent.model.selection", false),
            // 隔离工作副本：宿主没有会话 worktree 服务时请求隔离的派发被拒绝，其余派发不受影响。
            ("codeagent.context.session-worktree", false),
            // 启动方式：只用于运行位置探测（非交互启动不允许 `auto` 选分屏）；缺席时按交互式处理。
            ("codeagent.launch-context", false),
        ]
    );
}

#[test]
fn a_caller_view_carries_the_trusted_caller_identifiers() {
    let context = tool_call_context("session-1", "agent-1");
    let view = CallerView::from_tool_context(&context).expect("caller view");
    assert_eq!(
        view.session_id,
        core_contracts::SessionId::from("session-1")
    );
    assert_eq!(view.agent_id, core_contracts::AgentId::from("agent-1"));
}

#[test]
fn gate_settings_fall_back_to_documented_defaults() {
    let gates = GateSettings::from_pairs(&[]);
    assert_eq!(
        (
            gates.max_nested_depth,
            gates.max_running_subagents_per_session
        ),
        (5, 10)
    );
    assert!(!gates.background_tasks_disabled);
    assert_eq!(gates.sync_background_hint_ms, 2_000);
}

#[test]
fn gate_settings_accept_a_valid_value_and_reject_an_invalid_one() {
    let gates = GateSettings::from_pairs(&[("CODEAGENT_MAX_NESTED_AGENT_DEPTH", "3")]);
    assert_eq!(gates.max_nested_depth, 3);

    let gates = GateSettings::from_pairs(&[("CODEAGENT_MAX_RUNNING_SUBAGENTS_PER_SESSION", "4")]);
    assert_eq!(gates.max_running_subagents_per_session, 4);

    let gates = GateSettings::from_pairs(&[("CODEAGENT3_DISABLE_BACKGROUND_TASKS", "1")]);
    assert!(gates.background_tasks_disabled);

    for invalid in ["0", "abc", "-1", ""] {
        let gates = GateSettings::from_pairs(&[("CODEAGENT_MAX_NESTED_AGENT_DEPTH", invalid)]);
        assert_eq!(
            gates.max_nested_depth, 5,
            "{invalid:?} must fall back to the default"
        );
    }

    let gates = GateSettings::from_pairs(&[("CODEAGENT3_DISABLE_BACKGROUND_TASKS", "may be")]);
    assert!(!gates.background_tasks_disabled);
}

#[test]
fn the_parallel_tool_call_limit_is_not_read_by_this_plugin() {
    // `CODEAGENT_MAX_PARALLEL_TOOL_CALLS` 由 Tool Runtime 的 execution_mode 与宿主调度负责；
    // 这里传入它必须不改变任何门控设置（设计 §9 裁决 6）。
    let gates = GateSettings::from_pairs(&[("CODEAGENT_MAX_PARALLEL_TOOL_CALLS", "1")]);
    assert_eq!(gates, GateSettings::from_pairs(&[]));
}

#[test]
fn the_config_rejects_a_relative_teams_root() {
    let error = config_with_teams_root(PathBuf::from("teams"))
        .validate()
        .expect_err("a relative teams root is rejected");
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn the_config_rejects_zero_gates() {
    let directory = tempfile::tempdir().expect("temporary teams root");
    let mut config = config_with_teams_root(directory.path().to_path_buf());
    config.gates.max_nested_depth = 0;
    assert_eq!(
        config.validate().expect_err("zero depth").kind(),
        io::ErrorKind::InvalidInput
    );

    let mut config = config_with_teams_root(directory.path().to_path_buf());
    config.gates.max_running_subagents_per_session = 0;
    assert_eq!(
        config.validate().expect_err("zero concurrency").kind(),
        io::ErrorKind::InvalidInput
    );
}

#[test]
fn an_absolute_teams_root_is_accepted() {
    let directory = tempfile::tempdir().expect("temporary teams root");
    config_with_teams_root(directory.path().to_path_buf())
        .validate()
        .expect("an absolute teams root is accepted");
}
