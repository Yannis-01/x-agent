//! 插件身份、工厂归属检查、上游依赖声明、配置校验与调用方视图。
//!
//! 归属错误的组件会在 `prepare` 执行任何工作之前被拒绝，因此本文件不需要挂载任何上游服务。

use codeagent_plugin_agent_team::{
    AgentTeamConfig, AgentTeamPlugin, CallerView, DESCRIPTOR, Factory, PLUGIN_ID,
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

fn config(teams_root: PathBuf) -> AgentTeamConfig {
    AgentTeamConfig {
        tool_authority: Arc::new(ToolAuthority::new()),
        teams_root,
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
    assert_eq!(PLUGIN_ID, "agent_team");
    assert_eq!(DESCRIPTOR.crate_name, Some("codeagent_plugin_agent_team"));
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
    let declared: Vec<(&str, bool)> = AgentTeamPlugin
        .inject(&config(directory.path().to_path_buf()))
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
            ("codeagent.fs", true),
            ("codeagent.storage", true),
            ("codeagent.http_server", true),
            ("codeagent.execution.task-jobs", true),
            // leader 注入与邮箱排空。
            ("codeagent.context.attachments", false),
            // 成员模式切换与查询（模式档位是 leader 的授权决定）。
            ("codeagent.permission.session_mode", false),
            ("codeagent.permission.session_mode.query", false),
            // 高危操作的审批桥接。
            ("codeagent.approval.pending_asks", false),
            // 建成员时把团队允许路径写成会话级规则。
            ("codeagent.permission.rule-editing", false),
            // 终止成员时移除工作副本。
            ("codeagent.context.session-worktree", false),
            // 团队工具开关。
            ("codeagent.feature-flags", false),
            // 建队时读一次 `teammateDefaultModel`。
            ("codeagent.settings.provider", false),
            // 传输适配器在场时登记 5 条团队事件的公开投影；缺席时团队能力照常可用。
            ("codeagent.public-event-mappings", false),
            // 启动方式：只用于运行位置探测（非交互启动不允许 `auto` 选分屏）。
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
fn the_config_rejects_a_relative_teams_root() {
    let error = config(PathBuf::from("teams"))
        .validate()
        .expect_err("a relative teams root is rejected");
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn an_absolute_teams_root_is_accepted() {
    let directory = tempfile::tempdir().expect("temporary teams root");
    config(directory.path().to_path_buf())
        .validate()
        .expect("an absolute teams root is accepted");
}
