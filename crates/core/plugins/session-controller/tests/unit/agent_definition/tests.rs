//! 定义翻译层的行为：系统提示与模型的覆盖顺序、工具名单的合并口径、模型写法与别名解析。
//!
//! 这些用例驱动私有的 `apply`/`merge_tool_policy`/`resolve_model`，因此通过
//! `src/agent_definition.rs` 里的 `#[cfg(test)]` + `#[path]` 入口挂进 lib 测试目标。
//! 定义目录与选模服务都用最小替身：这里验证的只是“定义怎么写进实例配置”，目录发现与
//! 路由选择分别由 `subagent_management` 与 `model_selection` 负责。

use std::sync::{Arc, Mutex};

use agent_runtime_contracts::TurnAdmissionScope;
use agent_runtime_contracts::execution_and_scheduling::AgentId;
use core_contracts::{ModelRef as CoreModelRef, ModelRole, ModelRouteScope};
use model_access_contracts::{ModelSelectionBackend, ModelSelectionError, SessionModelChoice};
use subagent_management_contracts::AgentSource;

use super::*;

/// 一份只填测试关心的字段的定义；其余字段沿用 [`AgentConfig::default`]。
fn definition(name: &str) -> AgentDefinition {
    AgentDefinition {
        name: name.to_owned(),
        description: format!("the {name} definition"),
        source: AgentSource::Project,
        path: String::new(),
        system_prompt: format!("You are the {name} agent."),
        config: AgentConfig::default(),
    }
}

/// 与 [`definition`] 配套的请求侧配置：类型固定，模型与工具名单由用例给出。
fn options(model: Option<(&str, &str)>, tools: Option<ToolPolicy>) -> AgentOptions {
    let mut options = AgentOptions::new(AgentId::new("agent-1"), "main");
    options.agent_type = "reviewer".to_owned();
    options.presenter.model = model.map(|(provider, model)| ModelRef::new(provider, model));
    options.presenter.tool_policy = tools;
    options
}

/// 固定解析结果的选模后端：只有 `resolve_role` 可用，其余操作固定不可用。
///
/// 每次解析都记录会话标识与角色，用例据此确认别名到角色的翻译。
#[derive(Clone)]
struct FixedSelection {
    /// `resolve_role` 返回的模型路由；`None` 表示该角色没有可路由的模型。
    model: Option<CoreModelRef>,
    /// 依次收到的 `(会话标识, 角色)`。
    calls: Arc<Mutex<Vec<(String, ModelRole)>>>,
}

impl FixedSelection {
    /// 总是返回给定模型的替身。
    fn new(model: CoreModelRef) -> Self {
        Self {
            model: Some(model),
            calls: Arc::default(),
        }
    }

    /// 用例读取替身收到的调用。
    fn calls(&self) -> Vec<(String, ModelRole)> {
        self.calls.lock().expect("calls lock").clone()
    }
}

impl ModelSelectionBackend for FixedSelection {
    fn current(
        &self,
        _session_id: &str,
        _scope: TurnAdmissionScope<'_>,
    ) -> Result<SessionModelChoice, ModelSelectionError> {
        Err(ModelSelectionError::Unavailable)
    }

    fn select_for_session(
        &self,
        _session_id: &str,
        _scope: TurnAdmissionScope<'_>,
        _model: &CoreModelRef,
    ) -> Result<(), ModelSelectionError> {
        Err(ModelSelectionError::Unavailable)
    }

    fn restore_default(
        &self,
        _session_id: &str,
        _scope: TurnAdmissionScope<'_>,
    ) -> Result<CoreModelRef, ModelSelectionError> {
        Err(ModelSelectionError::Unavailable)
    }

    fn resolve_role(
        &self,
        role: ModelRole,
        session_id: Option<&str>,
        _scope: Option<TurnAdmissionScope<'_>>,
    ) -> Result<CoreModelRef, ModelSelectionError> {
        self.calls
            .lock()
            .expect("calls lock")
            .push((session_id.unwrap_or_default().to_owned(), role));
        self.model
            .clone()
            .ok_or(ModelSelectionError::ModelUnavailable)
    }

    fn default_preference(
        &self,
        _scope: TurnAdmissionScope<'_>,
    ) -> Result<Option<CoreModelRef>, ModelSelectionError> {
        Err(ModelSelectionError::Unavailable)
    }

    fn set_default(
        &self,
        _scope: TurnAdmissionScope<'_>,
        _model: Option<&CoreModelRef>,
    ) -> Result<(), ModelSelectionError> {
        Err(ModelSelectionError::Unavailable)
    }

    fn initial_model(
        &self,
        _scope: TurnAdmissionScope<'_>,
    ) -> Result<CoreModelRef, ModelSelectionError> {
        Err(ModelSelectionError::Unavailable)
    }

    fn initial_model_for(
        &self,
        _scope: TurnAdmissionScope<'_>,
        _routes: &ModelRouteScope,
    ) -> Result<CoreModelRef, ModelSelectionError> {
        Err(ModelSelectionError::Unavailable)
    }
}

/// 固定路由的选模服务。
fn selector(selection: &FixedSelection) -> ModelSelector {
    ModelSelector::new(selection.clone())
}

#[test]
fn the_definition_system_prompt_fills_an_empty_request() {
    let mut options = options(None, None);

    apply(&mut options, "session-1", &definition("reviewer"), None)
        .expect("the definition applies");

    assert_eq!(options.system_prompt, "You are the reviewer agent.");
}

#[test]
fn an_explicit_system_prompt_is_kept() {
    let mut options = options(None, None);
    options.system_prompt = "Use the house style.".to_owned();

    apply(&mut options, "session-1", &definition("reviewer"), None)
        .expect("the definition applies");

    assert_eq!(options.system_prompt, "Use the house style.");
}

#[test]
fn two_unconstrained_sides_still_declare_an_empty_policy() {
    let mut options = options(None, None);

    apply(&mut options, "session-1", &definition("reviewer"), None)
        .expect("the definition applies");

    // 实例复用按“非空即覆盖”合并：显式空策略才能清掉上一个代理类型的约束。
    assert_eq!(options.presenter.tool_policy, Some(ToolPolicy::default()));
}

#[test]
fn a_definition_without_tool_constraints_keeps_the_request_policy() {
    let mut options = options(
        None,
        Some(ToolPolicy {
            allow: Some(vec!["Read".to_owned()]),
            deny: vec!["Bash".to_owned()],
            ..ToolPolicy::default()
        }),
    );

    apply(&mut options, "session-1", &definition("reviewer"), None)
        .expect("the definition applies");

    assert_eq!(
        options.presenter.tool_policy,
        Some(ToolPolicy {
            allow: Some(vec!["Read".to_owned()]),
            deny: vec!["Bash".to_owned()],
            ..ToolPolicy::default()
        })
    );
}

#[test]
fn whitelists_intersect_and_blacklists_union() {
    let mut offense = definition("reviewer");
    offense.config.tools = Some(vec!["Read".to_owned(), "Grep".to_owned()]);
    offense.config.disallowed_tools = vec!["Bash".to_owned()];
    let mut options = options(
        None,
        Some(ToolPolicy {
            allow: Some(vec!["Edit".to_owned(), "Read".to_owned()]),
            deny: vec!["Grep".to_owned()],
            ..ToolPolicy::default()
        }),
    );

    apply(&mut options, "session-1", &offense, None).expect("the definition applies");

    assert_eq!(
        options.presenter.tool_policy,
        Some(ToolPolicy {
            allow: Some(vec!["Read".to_owned()]),
            deny: vec!["Bash".to_owned(), "Grep".to_owned()],
            ..ToolPolicy::default()
        })
    );
}

#[test]
fn an_explicit_empty_whitelist_stays_empty() {
    let mut reviewer = definition("reviewer");
    reviewer.config.tools = Some(Vec::new());
    let mut options = options(None, None);

    apply(&mut options, "session-1", &reviewer, None).expect("the definition applies");

    assert_eq!(
        options.presenter.tool_policy,
        Some(ToolPolicy {
            allow: Some(Vec::new()),
            deny: Vec::new(),
            ..ToolPolicy::default()
        })
    );
}

#[test]
fn a_request_model_wins_over_the_definition() {
    let mut reviewer = definition("reviewer");
    reviewer.config.model = Some("acme/definition".to_owned());
    let mut options = options(Some(("acme", "request")), None);

    apply(&mut options, "session-1", &reviewer, None).expect("the definition applies");

    assert_eq!(
        options.presenter.model,
        Some(ModelRef::new("acme", "request"))
    );
}

#[test]
fn a_definition_model_is_split_into_provider_and_model() {
    let mut reviewer = definition("reviewer");
    reviewer.config.model = Some("acme/opus".to_owned());
    let mut options = options(None, None);

    apply(&mut options, "session-1", &reviewer, None).expect("the definition applies");

    assert_eq!(options.presenter.model, Some(ModelRef::new("acme", "opus")));
}

#[test]
fn a_bare_definition_model_needs_a_provider() {
    let mut reviewer = definition("reviewer");
    reviewer.config.model = Some("opus".to_owned());
    let mut options = options(None, None);

    let error =
        apply(&mut options, "session-1", &reviewer, None).expect_err("a bare model cannot route");

    assert_eq!(error, DefinitionError::ModelInvalid);
}

#[test]
fn a_model_with_an_empty_segment_needs_a_provider() {
    let mut reviewer = definition("reviewer");
    reviewer.config.model = Some("acme/".to_owned());
    let mut options = options(None, None);

    let error =
        apply(&mut options, "session-1", &reviewer, None).expect_err("an empty model cannot route");

    assert_eq!(error, DefinitionError::ModelInvalid);
}

#[test]
fn inherit_leaves_the_model_unset() {
    let mut reviewer = definition("reviewer");
    reviewer.config.model = Some("inherit".to_owned());
    let mut options = options(None, None);

    apply(&mut options, "session-1", &reviewer, None).expect("inherit is not an error");

    assert_eq!(options.presenter.model, None);
}

#[test]
fn a_role_alias_without_the_selection_service_is_unavailable() {
    let mut reviewer = definition("reviewer");
    reviewer.config.model = Some("smallModel".to_owned());
    let mut options = options(None, None);

    let error = apply(&mut options, "session-1", &reviewer, None)
        .expect_err("no service resolves the alias");

    assert_eq!(error, DefinitionError::ModelUnavailable);
}

#[test]
fn a_role_alias_resolves_through_the_selection_service() {
    let mut reviewer = definition("reviewer");
    reviewer.config.model = Some("smallModel".to_owned());
    reviewer.config.effort = Some(AgentEffort::High);
    let selection = FixedSelection::new(CoreModelRef {
        provider_id: Some("acme".to_owned()),
        model_id: "mini".to_owned(),
    });
    let selector = selector(&selection);
    let mut options = options(None, None);

    apply(&mut options, "session-1", &reviewer, Some(&selector)).expect("the role resolves");

    assert_eq!(
        options.presenter.model,
        Some(ModelRef {
            provider: "acme".to_owned(),
            model: "mini".to_owned(),
            reasoning_effort: Some("high".to_owned()),
            max_tokens: None,
        })
    );
    assert_eq!(
        selection.calls(),
        vec![("session-1".to_owned(), ModelRole::Small)]
    );
}

#[test]
fn every_alias_maps_to_its_role() {
    assert_eq!(model_role("mainModel"), Some(ModelRole::Main));
    assert_eq!(model_role("smallModel"), Some(ModelRole::Small));
    assert_eq!(model_role("deepModel"), Some(ModelRole::Deep));
    assert_eq!(model_role("vlModel"), Some(ModelRole::Vl));
    assert_eq!(model_role("opus"), None);
}

#[test]
fn a_role_without_a_provider_is_unavailable() {
    let mut reviewer = definition("reviewer");
    reviewer.config.model = Some("mainModel".to_owned());
    let selection = FixedSelection::new(CoreModelRef {
        provider_id: None,
        model_id: "opus".to_owned(),
    });
    let selector = selector(&selection);
    let mut options = options(None, None);

    let error = apply(&mut options, "session-1", &reviewer, Some(&selector))
        .expect_err("a route without a provider cannot be submitted");

    assert_eq!(error, DefinitionError::ModelUnavailable);
}

#[test]
fn a_rejected_role_is_unavailable() {
    let mut reviewer = definition("reviewer");
    reviewer.config.model = Some("deepModel".to_owned());
    let selection = FixedSelection {
        model: None,
        calls: Arc::default(),
    };
    let selector = selector(&selection);
    let mut options = options(None, None);

    let error = apply(&mut options, "session-1", &reviewer, Some(&selector))
        .expect_err("the selection service rejected the role");

    assert_eq!(error, DefinitionError::ModelUnavailable);
}

#[test]
fn a_numeric_effort_uses_its_decimal_value() {
    assert_eq!(effort_name(AgentEffort::Level(3)), "3");
    assert_eq!(effort_name(AgentEffort::Xhigh), "xhigh");
}
