//! 定义层的行为：目录查找与错误映射、内置兜底、工具策略（C3）与模型字符串映射。
//!
//! 这些用例驱动私有的 `DefinitionLayer` 字段与 `resolve_model`/`tools_for` 的边界，因此通过
//! `src/subagent/definition/mod.rs` 里的 `#[cfg(test)]` + `#[path]` 入口挂进 lib 测试目标。
//! 目录用最小假后端：定义目录只提供查询，写入与来源注册在派发链路上不被使用。

use std::sync::Arc;

use agent_runtime_contracts::TurnAdmissionScope;
use agent_runtime_contracts::runtime::ToolPolicy;
use core_contracts::{AgentId, ModelRole, ModelRouteScope, SessionId};
use model_access_contracts::{ModelSelectionBackend, ModelSelectionError, SessionModelChoice};
use subagent_management_contracts::{
    AgentCatalogError, AgentConfig, AgentDefinition, AgentEffort, AgentFields, AgentIsolation,
    AgentPermissionMode, AgentProvider, AgentProviderId, AgentSource, SubagentCatalogBackend,
};

use super::*;

/// 最小目录后端：只回答 `list`/`get`，其余操作固定不可用。
struct FakeCatalog {
    /// 目录里的全部定义；`get` 按名称查找，找不到时返回 [`AgentCatalogError::NotFound`]。
    definitions: Vec<AgentDefinition>,
}

impl SubagentCatalogBackend for FakeCatalog {
    fn list(&self) -> Result<Vec<AgentDefinition>, AgentCatalogError> {
        let mut definitions = self.definitions.clone();
        definitions.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(definitions)
    }

    fn get(&self, name: &str) -> Result<AgentDefinition, AgentCatalogError> {
        self.definitions
            .iter()
            .find(|definition| definition.name == name)
            .cloned()
            .ok_or_else(|| AgentCatalogError::NotFound(name.to_owned()))
    }

    fn create(
        &self,
        _source: AgentSource,
        _name: &str,
        _fields: &AgentFields,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        Err(AgentCatalogError::Unsupported(
            "the fake catalogue is read only".to_owned(),
        ))
    }

    fn update(
        &self,
        _source: AgentSource,
        _name: &str,
        _fields: &AgentFields,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        Err(AgentCatalogError::Unsupported(
            "the fake catalogue is read only".to_owned(),
        ))
    }

    fn remove(
        &self,
        _source: AgentSource,
        _name: &str,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        Err(AgentCatalogError::Unsupported(
            "the fake catalogue is read only".to_owned(),
        ))
    }

    fn register_provider(&self, _provider: Arc<dyn AgentProvider>) -> AgentProviderId {
        0
    }

    fn unregister_provider(&self, _id: AgentProviderId) {}
}

/// 固定失败的目录后端：`list`/`get` 都返回同一个错误，用来覆盖目录不可用的映射。
struct ErroringCatalog {
    /// 每次查询返回的错误。
    error: AgentCatalogError,
}

impl SubagentCatalogBackend for ErroringCatalog {
    fn list(&self) -> Result<Vec<AgentDefinition>, AgentCatalogError> {
        Err(self.error.clone())
    }

    fn get(&self, _name: &str) -> Result<AgentDefinition, AgentCatalogError> {
        Err(self.error.clone())
    }

    fn create(
        &self,
        _source: AgentSource,
        _name: &str,
        _fields: &AgentFields,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        Err(self.error.clone())
    }

    fn update(
        &self,
        _source: AgentSource,
        _name: &str,
        _fields: &AgentFields,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        Err(self.error.clone())
    }

    fn remove(
        &self,
        _source: AgentSource,
        _name: &str,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        Err(self.error.clone())
    }

    fn register_provider(&self, _provider: Arc<dyn AgentProvider>) -> AgentProviderId {
        0
    }

    fn unregister_provider(&self, _id: AgentProviderId) {}
}

/// 一份最小定义：名称、来源与系统提示固定，其余配置取默认值。
fn definition(name: &str) -> AgentDefinition {
    AgentDefinition {
        name: name.to_owned(),
        description: format!("{name} for tests"),
        source: AgentSource::Project,
        path: String::new(),
        system_prompt: format!("you are {name}"),
        config: AgentConfig::default(),
    }
}

/// 调用方上下文；定义解析目前不读它。
fn caller() -> CallerContext {
    CallerContext {
        session_id: SessionId::from("parent"),
        agent_id: AgentId::from("lead"),
        agent_type: None,
    }
}

/// 用假后端构造一个真实的目录服务，再包成定义层。
fn layer(definitions: Vec<AgentDefinition>) -> DefinitionLayer {
    DefinitionLayer::new(
        SubagentCatalogService::new(FakeCatalog { definitions }),
        None,
    )
}

/// 用固定失败的后端构造定义层。
fn failing_layer(error: AgentCatalogError) -> DefinitionLayer {
    DefinitionLayer::new(SubagentCatalogService::new(ErroringCatalog { error }), None)
}

/// 带选模服务的定义层：角色别名一律解析成同一个固定模型。
fn selector_layer(
    definitions: Vec<AgentDefinition>,
    model: core_contracts::ModelRef,
) -> DefinitionLayer {
    DefinitionLayer::new(
        SubagentCatalogService::new(FakeCatalog { definitions }),
        Some(Arc::new(ModelSelector::new(FixedSelection {
            model: Some(model),
        }))),
    )
}

/// 固定解析结果的选模后端：只有 `resolve_role` 可用，其余操作固定不可用。
struct FixedSelection {
    /// `resolve_role` 返回的模型路由；`None` 表示该角色没有已注册路由。
    model: Option<core_contracts::ModelRef>,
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
        _model: &core_contracts::ModelRef,
    ) -> Result<(), ModelSelectionError> {
        Err(ModelSelectionError::Unavailable)
    }

    fn restore_default(
        &self,
        _session_id: &str,
        _scope: TurnAdmissionScope<'_>,
    ) -> Result<core_contracts::ModelRef, ModelSelectionError> {
        Err(ModelSelectionError::Unavailable)
    }

    fn resolve_role(
        &self,
        _role: ModelRole,
        _session_id: Option<&str>,
        _scope: Option<TurnAdmissionScope<'_>>,
    ) -> Result<core_contracts::ModelRef, ModelSelectionError> {
        self.model
            .clone()
            .ok_or(ModelSelectionError::ModelUnavailable)
    }

    fn default_preference(
        &self,
        _scope: TurnAdmissionScope<'_>,
    ) -> Result<Option<core_contracts::ModelRef>, ModelSelectionError> {
        Err(ModelSelectionError::Unavailable)
    }

    fn set_default(
        &self,
        _scope: TurnAdmissionScope<'_>,
        _model: Option<&core_contracts::ModelRef>,
    ) -> Result<(), ModelSelectionError> {
        Err(ModelSelectionError::Unavailable)
    }

    fn initial_model(
        &self,
        _scope: TurnAdmissionScope<'_>,
    ) -> Result<core_contracts::ModelRef, ModelSelectionError> {
        Err(ModelSelectionError::Unavailable)
    }

    fn initial_model_for(
        &self,
        _scope: TurnAdmissionScope<'_>,
        _routes: &ModelRouteScope,
    ) -> Result<core_contracts::ModelRef, ModelSelectionError> {
        Err(ModelSelectionError::Unavailable)
    }
}

/// 在只有一个定义的目录上解析该定义。
async fn resolve_only(definition: AgentDefinition) -> ResolvedDefinition {
    let name = definition.name.clone();
    layer(vec![definition])
        .resolve_definition(Some(name.as_str()), &caller())
        .await
        .expect("the fake catalogue provides the definition")
}

#[tokio::test]
async fn a_primary_only_definition_cannot_be_dispatched_as_a_subagent() {
    let mut lead_only = definition("lead-only");
    lead_only.config.mode = AgentMode::Primary;
    let layer = layer(vec![lead_only]);
    let caller = caller();

    let error = layer
        .resolve_definition(Some("lead-only"), &caller)
        .await
        .unwrap_err();

    assert_eq!(
        error.to_string(),
        "agent type lead-only is not usable as a subagent"
    );
    assert_eq!(error.code(), "agent_mode_not_subagent");
}

#[tokio::test]
async fn an_all_mode_definition_can_be_dispatched() {
    // `All` 的定义既能当主代理也能当子代理：只有 `Primary` 会被拒绝。
    let mut shared = definition("shared");
    shared.config.mode = AgentMode::All;

    let resolved = resolve_only(shared).await;

    assert_eq!(resolved.definition_name, "shared");
}

#[tokio::test]
async fn a_missing_definition_is_not_silently_replaced() {
    let layer = layer(vec![definition("reviewer")]);
    let caller = caller();

    let error = layer
        .resolve_definition(Some("ghost"), &caller)
        .await
        .unwrap_err();

    // 目录里没有这个名字时报错，而不是退到内置通用代理：静默替换会让失败的派发看起来成功。
    assert_eq!(error.to_string(), "agent type ghost was not found");
    assert_eq!(error.code(), "agent_type_not_found");
}

#[tokio::test]
async fn an_unavailable_catalogue_is_reported_as_such() {
    let layer = failing_layer(AgentCatalogError::Unavailable(
        "the agent directory is not readable".to_owned(),
    ));
    let caller = caller();

    let error = layer
        .resolve_definition(Some("reviewer"), &caller)
        .await
        .unwrap_err();

    match error {
        SubagentError::CatalogueUnavailable { detail } => {
            assert_eq!(detail, "the agent directory is not readable");
        }
        other => panic!("expected CatalogueUnavailable, got {other:?}"),
    }
}

#[tokio::test]
async fn an_invalid_definition_reports_the_reason_without_file_content() {
    let layer = failing_layer(AgentCatalogError::Invalid(
        "reviewer".to_owned(),
        "the frontmatter is malformed".to_owned(),
    ));
    let caller = caller();

    let error = layer
        .resolve_definition(Some("reviewer"), &caller)
        .await
        .unwrap_err();

    match error {
        SubagentError::CatalogueUnavailable { detail } => {
            assert_eq!(detail, "the frontmatter is malformed");
        }
        other => panic!("expected CatalogueUnavailable, got {other:?}"),
    }
}

#[tokio::test]
async fn a_catalogue_that_rejects_the_lookup_is_reported_as_unavailable() {
    // `Conflict` 与 `Unsupported` 都不是“没有这个定义”，而是目录整体不提供可派发的定义；
    // 派发层拿不到定义就必须失败，不能把一次拒绝伪装成类型未找到。
    for (error, expected) in [
        (
            AgentCatalogError::Conflict("reviewer".to_owned()),
            "subagent reviewer already exists",
        ),
        (
            AgentCatalogError::Unsupported("the builtin source is read only".to_owned()),
            "the builtin source is read only",
        ),
    ] {
        let layer = failing_layer(error);
        let caller = caller();
        let outcome = layer.resolve_definition(Some("reviewer"), &caller).await;

        match outcome {
            Err(SubagentError::CatalogueUnavailable { detail }) => {
                assert_eq!(detail, expected);
            }
            other => panic!("expected CatalogueUnavailable, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn no_agent_type_resolves_to_the_builtin_general_purpose_definition() {
    // 目录里放一份同名但内容不同的定义：`None` 走内置兜底，不查目录，也不被同名定义覆盖。
    let mut shadow = definition("general-purpose");
    shadow.system_prompt = "shadowed by the catalogue".to_owned();
    let layer = layer(vec![shadow]);
    let caller = caller();

    let resolved = layer.resolve_definition(None, &caller).await.unwrap();

    assert_eq!(resolved.definition_name, "general-purpose");
    assert_eq!(resolved, general_purpose());
    assert!(resolved.presenter.tool_policy.is_none());
    assert!(resolved.presenter.model.is_none());
    assert!(resolved.presenter.permission_mode.is_none());
    assert!(resolved.isolation.is_none());
    assert!(resolved.presenter.max_turns.is_none());
    assert!(!resolved.background);
    assert!(!resolved.system_prompt.is_empty());
}

#[test]
fn the_agent_tool_is_appended_only_below_the_depth_limit() {
    let policy = ToolPolicy {
        allow: Some(vec!["read".to_owned(), "bash".to_owned()]),
        deny: Vec::new(),
        ..ToolPolicy::default()
    };

    // 到达深度上限时不再追加：再派一层就越界了，返回原策略而不是改写它。
    let deep = tools_for(Some(&policy), 5, 5, false);
    assert_eq!(deep.allow, Some(vec!["read".to_owned(), "bash".to_owned()]));

    // 未到上限时追加派发工具，并对白名单排序去重。
    let shallow = tools_for(Some(&policy), 4, 5, false);
    assert_eq!(
        shallow.allow,
        Some(vec![
            "Agent".to_owned(),
            "bash".to_owned(),
            "read".to_owned(),
        ])
    );
}

#[test]
fn a_denied_or_forked_or_undeclared_policy_is_left_untouched() {
    let denied = ToolPolicy {
        allow: Some(vec!["read".to_owned()]),
        deny: vec!["Agent".to_owned()],
        ..ToolPolicy::default()
    };
    assert_eq!(
        tools_for(Some(&denied), 0, 5, false).allow,
        Some(vec!["read".to_owned()])
    );

    let declared = ToolPolicy {
        allow: Some(vec!["read".to_owned()]),
        deny: Vec::new(),
        ..ToolPolicy::default()
    };
    assert_eq!(
        tools_for(Some(&declared), 0, 5, true).allow,
        Some(vec!["read".to_owned()])
    );

    // `allow == None` 表示定义没有声明白名单，运行时默认生效；这里不凭空造白名单再补 Agent。
    let undeclared = ToolPolicy {
        allow: None,
        deny: Vec::new(),
        ..ToolPolicy::default()
    };
    let resolved = tools_for(Some(&undeclared), 0, 5, false);
    assert_eq!(resolved.allow, None);
    assert!(resolved.deny.is_empty());

    // 没有策略同样原样返回空策略。
    assert_eq!(tools_for(None, 0, 5, false), ToolPolicy::default());
}

#[test]
fn the_agent_tool_is_not_duplicated_in_an_existing_whitelist() {
    let policy = ToolPolicy {
        allow: Some(vec!["read".to_owned(), "Agent".to_owned()]),
        deny: Vec::new(),
        ..ToolPolicy::default()
    };
    let resolved = tools_for(Some(&policy), 0, 5, false);
    assert_eq!(
        resolved.allow,
        Some(vec!["Agent".to_owned(), "read".to_owned()])
    );
}

#[test]
fn model_strings_map_to_the_supported_shapes() {
    let caller = caller();
    assert!(resolve_model(None, None, &caller, None).unwrap().is_none());
    assert!(
        resolve_model(Some("inherit"), None, &caller, None)
            .unwrap()
            .is_none()
    );

    let explicit = resolve_model(Some("zhipu/glm5"), None, &caller, None)
        .unwrap()
        .unwrap();
    assert_eq!(explicit.provider, "zhipu");
    assert_eq!(explicit.model, "glm5");

    // 只切一次：模型名里剩下的斜杠属于模型标识本身。
    let nested = resolve_model(Some("openai/gpt/x"), None, &caller, None)
        .unwrap()
        .unwrap();
    assert_eq!(nested.provider, "openai");
    assert_eq!(nested.model, "gpt/x");
}

#[test]
fn a_bare_model_id_resolves_without_a_provider() {
    // 裸模型标识省略接入：引用只声明模型名，由模型接入层在调用作用域内解析。
    let resolved = resolve_model(Some("glm5"), None, &caller(), None)
        .unwrap()
        .expect("a bare model ID declares the model alone");
    assert!(resolved.provider.is_empty());
    assert_eq!(resolved.model, "glm5");
}

#[tokio::test]
async fn model_role_aliases_resolve_through_the_selection_service() {
    let selected = core_contracts::ModelRef {
        provider_id: Some("zhipu".to_owned()),
        model_id: "glm5.4".to_owned(),
    };
    for alias in ["smallModel", "mainModel", "deepModel", "vlModel"] {
        let mut reviewer = definition("reviewer");
        reviewer.config.model = Some(alias.to_owned());
        let resolved = selector_layer(vec![reviewer], selected.clone())
            .resolve_definition(Some("reviewer"), &caller())
            .await
            .expect("the selection service resolves the alias");
        let model = resolved
            .presenter
            .model
            .expect("the alias resolves to a model");
        assert_eq!(model.provider, "zhipu", "{alias}");
        assert_eq!(model.model, "glm5.4", "{alias}");
    }
}

#[tokio::test]
async fn an_omitted_provider_from_the_selection_service_becomes_an_unspecified_provider() {
    let selected = core_contracts::ModelRef {
        provider_id: None,
        model_id: "glm5.4".to_owned(),
    };
    let mut reviewer = definition("reviewer");
    reviewer.config.model = Some("smallModel".to_owned());
    let resolved = selector_layer(vec![reviewer], selected)
        .resolve_definition(Some("reviewer"), &caller())
        .await
        .expect("the selection service resolves the alias");
    let model = resolved
        .presenter
        .model
        .expect("the alias resolves to a model");
    // 模型域引用原样透传选模结果：省略接入保持空串，由模型接入层按模型标识解析。
    assert!(model.provider.is_empty());
    assert_eq!(model.model, "glm5.4");
}

#[test]
fn a_model_role_alias_without_a_selection_service_fails_explicitly() {
    let caller = caller();
    for alias in ["smallModel", "mainModel", "deepModel"] {
        let error = resolve_model(Some(alias), None, &caller, None).unwrap_err();
        assert_eq!(
            error.to_string(),
            format!(
                "model alias {alias} could not be resolved: the model selection service is unavailable"
            )
        );
        assert_eq!(error.code(), "model_alias_unresolved");
    }
}

#[test]
fn a_model_string_with_an_empty_segment_is_a_missing_field() {
    let caller = caller();
    for model in ["/glm5", "zhipu/", "/"] {
        let error = resolve_model(Some(model), None, &caller, None).unwrap_err();
        assert_eq!(
            error,
            SubagentError::MissingField {
                field: "model".to_owned(),
            }
        );
    }
}

#[tokio::test]
async fn every_permission_mode_maps_to_its_camel_case_name() {
    for (mode, expected) in [
        (AgentPermissionMode::Default, "default"),
        (AgentPermissionMode::Plan, "plan"),
        (AgentPermissionMode::AcceptEdits, "acceptEdits"),
        (AgentPermissionMode::DontAsk, "dontAsk"),
        (AgentPermissionMode::BypassPermissions, "bypassPermissions"),
        (AgentPermissionMode::Auto, "auto"),
    ] {
        let mut reviewer = definition("reviewer");
        reviewer.config.permission_mode = Some(mode);
        let resolved = resolve_only(reviewer).await;
        assert_eq!(
            resolved.presenter.permission_mode.as_deref(),
            Some(expected)
        );
    }
}

#[tokio::test]
async fn an_undeclared_permission_mode_stays_absent() {
    let resolved = resolve_only(definition("reviewer")).await;
    assert!(resolved.presenter.permission_mode.is_none());
    assert!(resolved.isolation.is_none());
}

#[tokio::test]
async fn bubble_is_a_dispatch_policy_not_a_session_mode() {
    let mut reviewer = definition("reviewer");
    reviewer.config.permission_mode = Some(AgentPermissionMode::Bubble);

    let resolved = resolve_only(reviewer).await;

    // bubble 不进呈现快照：子会话的模式由"未声明即继承调用方"那条分支填充，
    // 运行面因此仍然只有六种模式（或未声明）。
    assert!(resolved.presenter.permission_mode.is_none());
    assert!(resolved.bubbles_asks);
}

#[tokio::test]
async fn background_and_max_turns_pass_through_from_the_definition() {
    let mut reviewer = definition("reviewer");
    reviewer.config.background = true;
    reviewer.config.max_turns = Some(12);

    let resolved = resolve_only(reviewer).await;

    assert!(resolved.background);
    assert_eq!(resolved.presenter.max_turns, Some(12));
}

#[tokio::test]
async fn the_system_prompt_and_isolation_are_copied_verbatim() {
    let mut reviewer = definition("reviewer");
    reviewer.system_prompt = "  keep these lines\nand this indentation  ".to_owned();
    reviewer.config.isolation = Some(AgentIsolation::Worktree);

    let resolved = resolve_only(reviewer).await;

    assert_eq!(
        resolved.system_prompt,
        "  keep these lines\nand this indentation  "
    );
    assert_eq!(resolved.isolation, Some(IsolationMode::Worktree));
}

#[tokio::test]
async fn an_empty_system_prompt_is_allowed() {
    let mut reviewer = definition("reviewer");
    reviewer.system_prompt = String::new();
    let resolved = resolve_only(reviewer).await;
    assert!(resolved.system_prompt.is_empty());
}

#[tokio::test]
async fn declared_tool_lists_become_the_tool_policy() {
    let mut reviewer = definition("reviewer");
    reviewer.config.tools = Some(vec!["read".to_owned()]);
    reviewer.config.disallowed_tools = vec!["Write".to_owned()];

    let resolved = resolve_only(reviewer).await;

    assert_eq!(
        resolved.presenter.tool_policy,
        Some(ToolPolicy {
            allow: Some(vec!["read".to_owned()]),
            deny: vec!["Write".to_owned()],
            ..ToolPolicy::default()
        })
    );
}

#[tokio::test]
async fn an_explicit_empty_whitelist_is_still_a_policy() {
    // 显式空白名单与未声明不同：前者表示“什么工具都不给”，因此策略必须存在。
    let mut reviewer = definition("reviewer");
    reviewer.config.tools = Some(Vec::new());
    let resolved = resolve_only(reviewer).await;
    assert_eq!(
        resolved.presenter.tool_policy,
        Some(ToolPolicy {
            allow: Some(Vec::new()),
            deny: Vec::new(),
            ..ToolPolicy::default()
        })
    );

    // 只有排除项、没有白名单时同样要生成策略，否则排除项会丢失。
    let mut reviewer = definition("reviewer");
    reviewer.config.disallowed_tools = vec!["Agent".to_owned()];
    let resolved = resolve_only(reviewer).await;
    assert_eq!(
        resolved.presenter.tool_policy,
        Some(ToolPolicy {
            allow: None,
            deny: vec!["Agent".to_owned()],
            ..ToolPolicy::default()
        })
    );
}

#[tokio::test]
async fn a_definition_without_tool_lists_has_no_tool_policy() {
    // 既没有 `tools` 也没有 `disallowed_tools`：策略是 `None`，表示不施加任何工具约束。
    // `Some(空策略)` 会把「未声明」误读成「什么工具都不给」。
    let mut reviewer = definition("reviewer");
    reviewer.config.tools = None;
    reviewer.config.disallowed_tools = Vec::new();
    assert!(reviewer.config.tools.is_none());
    assert!(reviewer.config.disallowed_tools.is_empty());

    let resolved = resolve_only(reviewer).await;

    assert!(resolved.presenter.tool_policy.is_none());
}

#[tokio::test]
async fn a_definition_model_is_resolved_and_its_alias_failure_propagates() {
    let mut reviewer = definition("reviewer");
    reviewer.config.model = Some("zhipu/glm5".to_owned());
    let resolved = resolve_only(reviewer.clone()).await;
    let model = resolved.presenter.model.expect("the model is explicit");
    assert_eq!(model.provider, "zhipu");
    assert_eq!(model.model, "glm5");

    // 本层没有选模服务时，角色别名显式失败而不是猜一个模型。
    reviewer.config.model = Some("smallModel".to_owned());
    let error = layer(vec![reviewer])
        .resolve_definition(Some("reviewer"), &caller())
        .await
        .unwrap_err();
    assert_eq!(error.code(), "model_alias_unresolved");
}

#[tokio::test]
async fn the_layer_is_usable_as_a_trait_object() {
    // 派发层与协调层只持有 `Arc<dyn SubagentDefinition>`，因此 trait 必须对象安全。
    let definition: Box<dyn SubagentDefinition> = Box::new(layer(vec![definition("reviewer")]));
    let caller = caller();

    let resolved = definition
        .resolve_definition(Some("reviewer"), &caller)
        .await
        .unwrap();

    assert_eq!(resolved.definition_name, "reviewer");
}

#[tokio::test]
async fn a_definition_effort_rides_along_with_the_resolved_model() {
    // 推理强度是运行期请求旋钮：必须随模型引用一起下传，否则继承型 fork 拿不到父会话的
    // 思考配置。
    let mut reviewer = definition("reviewer");
    reviewer.config.model = Some("zhipu/glm5".to_owned());
    reviewer.config.effort = Some(AgentEffort::High);

    let resolved = resolve_only(reviewer).await;

    let model = resolved.presenter.model.expect("the model is explicit");
    assert_eq!(model.provider, "zhipu");
    assert_eq!(model.model, "glm5");
    assert_eq!(model.reasoning_effort.as_deref(), Some("high"));
    assert_eq!(model.max_tokens, None);
}

#[tokio::test]
async fn a_numeric_effort_level_is_carried_as_its_decimal_name() {
    let mut reviewer = definition("reviewer");
    reviewer.config.model = Some("zhipu/glm5".to_owned());
    reviewer.config.effort = Some(AgentEffort::Level(7));

    let resolved = resolve_only(reviewer).await;

    assert_eq!(
        resolved
            .presenter
            .model
            .expect("the model is explicit")
            .reasoning_effort
            .as_deref(),
        Some("7")
    );
}
