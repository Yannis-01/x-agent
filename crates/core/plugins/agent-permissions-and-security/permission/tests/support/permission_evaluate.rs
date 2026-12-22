// TODO(权限接入验收)：这里只使用内部资料和真实会话服务验证业务逻辑，不证明上游事件已接通。
use codeagent_plugin_permission::contracts::permission::*;
use codeagent_plugin_permission::contracts::services::permission::{
    CordisGetPermissionCheckRules, CordisGetPermissionMode, SessionPermissionModeService,
    extensions::{provide_mode, provide_policy},
};
use codeagent_plugin_permission::{EvaluatePermission, PermissionConfig, PermissionEvaluatePlugin};
use cordis_plugin_sdk::{
    Context, FiberHandle, PluginRunContext, PreparedPlugin, Runtime, ServiceRef,
    sdk::FunctionPlugin,
};
use serde_json::Value;
use std::sync::Arc;

pub fn scope() -> EvaluationScope {
    EvaluationScope {
        subject: "alice".into(),
        workspace: Some("w".into()),
        session: "s".into(),
        run: None,
    }
}
/// 测试会话的 ID；会话权限模式只按它记录。
pub fn session() -> String {
    scope().session
}
pub fn call() -> FrozenToolCall {
    // TODO(权限请求映射)：这些是可控测试资料，真实事件字段、类型及参数格式仍待上游提供。
    FrozenToolCall {
        scope: scope(),
        turn_id: "t".into(),
        tool_use_id: "u".into(),
        tool_name: "read".into(),
        tool_version: "1".into(),
        input: serde_json::json!({}),
    }
}
pub struct FixedMode {
    pub id: String,
    pub schema: String,
    pub vote: DecisionVote,
}
impl PermissionMode for FixedMode {
    fn descriptor(&self) -> ModeDescriptor {
        ModeDescriptor {
            mode_id: self.id.clone(),
            state_schema: self.schema.clone(),
        }
    }
    fn is_available<'a>(&'a self, _: &'a SessionSnapshot) -> PermissionFuture<'a, bool> {
        Box::pin(async { Ok(true) })
    }
    fn evaluate_permission_mode<'a>(
        &'a self,
        eval: &'a Evaluation,
    ) -> PermissionFuture<'a, VoteWithReason> {
        Box::pin(async move {
            let _ = eval;
            Ok(VoteWithReason {
                vote: self.vote,
                reason: self.id.clone(),
            })
        })
    }
    fn on_enter<'a>(&'a self, _: &'a ModeTransition, _: Value) -> PermissionFuture<'a, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn on_exit<'a>(&'a self, _: &'a ModeTransition, state: Value) -> PermissionFuture<'a, Value> {
        Box::pin(async { Ok(state) })
    }
}
pub struct FixedPolicy(pub DecisionVote);
impl PermissionPolicy for FixedPolicy {
    fn descriptor(&self) -> PolicyDescriptor {
        PolicyDescriptor {
            policy_id: "extra".into(),
        }
    }
    fn evaluate<'a>(&'a self, _: &'a Evaluation) -> PermissionFuture<'a, VoteWithReason> {
        Box::pin(async move {
            Ok(VoteWithReason {
                vote: self.0,
                reason: "extra".into(),
            })
        })
    }
}

pub async fn mount_mode(root: &Context, id: &str, schema: &str, vote: DecisionVote) -> FiberHandle {
    mount_custom(
        root,
        Arc::new(FixedMode {
            id: id.into(),
            schema: schema.into(),
            vote,
        }),
    )
    .await
}
pub async fn mount_custom(root: &Context, mode: Arc<dyn PermissionMode>) -> FiberHandle {
    root.spawn(
        PreparedPlugin::prepare(
            FunctionPlugin::new("test-mode", move |run: PluginRunContext, _: Arc<()>| {
                let mode = mode.clone();
                async move { provide_mode(&run, mode) }
            }),
            (),
        )
        .unwrap(),
    )
    .await
    .unwrap()
}
pub async fn mount_policy(root: &Context, vote: DecisionVote) -> FiberHandle {
    root.spawn(
        PreparedPlugin::prepare(
            FunctionPlugin::new(
                "test-policy",
                move |run: PluginRunContext, _: Arc<()>| async move {
                    provide_policy(&run, Arc::new(FixedPolicy(vote)))
                },
            ),
            (),
        )
        .unwrap(),
    )
    .await
    .unwrap()
}
pub async fn mount_permission(root: &Context, required_policies: Vec<String>) -> FiberHandle {
    root.spawn(
        PreparedPlugin::prepare(
            PermissionEvaluatePlugin,
            PermissionConfig {
                required_policies,
                ..Default::default()
            },
        )
        .unwrap(),
    )
    .await
    .unwrap()
}
pub async fn open(root: &Context, mode: &str) {
    let mode = mode.to_owned();
    root.get::<SessionPermissionModeService>()
        .unwrap()
        .call_async(|s, _| async move {
            s.set_session_permission_mode(ModeSelection::new(session(), mode))
                .await
        })
        .await
        .unwrap()
        .unwrap();
}
// 测试通过 Cordis 调用真实会话服务，避免复制另一份会话权限状态。
struct TestSessionPermissionMode(ServiceRef<SessionPermissionModeService>);
fn session_error(error: impl ToString) -> PermissionError {
    PermissionError::StoreFailure(error.to_string())
}
impl ManageSessionPermissionMode for TestSessionPermissionMode {
    fn set_session_permission_mode(
        &self,
        command: ModeSelection,
    ) -> PermissionFuture<'_, SessionSnapshot> {
        Box::pin(async move {
            self.0
                .call_async(|s, _| async move { s.set_session_permission_mode(command).await })
                .await
                .map_err(session_error)?
        })
    }
    fn get_session_permission_mode(
        &self,
        session_id: String,
    ) -> PermissionFuture<'_, SessionSnapshot> {
        Box::pin(async move {
            self.0
                .call_async(|s, _| async move { s.get_session_permission_mode(session_id).await })
                .await
                .map_err(session_error)?
        })
    }
    fn restore_session_permission_mode(
        &self,
        session_id: String,
    ) -> PermissionFuture<'_, SessionSnapshot> {
        Box::pin(async move {
            self.0
                .call_async(
                    |s, _| async move { s.restore_session_permission_mode(session_id).await },
                )
                .await
                .map_err(session_error)?
        })
    }
    fn remove_session_permission_modes(&self, session_id: String) -> PermissionFuture<'_, ()> {
        Box::pin(async move {
            self.0
                .call_async(
                    |s, _| async move { s.remove_session_permission_modes(session_id).await },
                )
                .await
                .map_err(session_error)?
        })
    }
}

/// 通过服务调用真实会话权限状态的接口对象。
pub fn session_modes(root: &Context) -> Arc<dyn ManageSessionPermissionMode> {
    Arc::new(TestSessionPermissionMode(
        root.get::<SessionPermissionModeService>().unwrap(),
    ))
}

/// 用挂载的真实插件构造权限判断对象。
pub fn evaluator(root: &Context) -> EvaluatePermission {
    let engine = EvaluatePermission::new(
        Arc::new(CordisGetPermissionMode(root.clone())),
        Arc::new(CordisGetPermissionCheckRules(root.clone())),
        session_modes(root),
        PermissionConfig {
            plan_mode_exit_context: Some(root.clone()),
            ..Default::default()
        },
    );
    // 豁免登记表由插件发布；挂载了就接上，和真实装配保持一致。
    match root.get::<permission_contracts::PermissionExemptToolsService>() {
        Ok(registry) => engine.with_exempt_tools(
            codeagent_plugin_permission::permission_evaluate::ExemptToolRegistry::cordis(registry),
        ),
        Err(_) => engine,
    }
}

pub async fn evaluate(root: &Context) -> Result<PermissionDecision, PermissionError> {
    evaluate_with_config(root, PermissionConfig::default()).await
}
pub async fn evaluate_with_config(
    root: &Context,
    config: PermissionConfig,
) -> Result<PermissionDecision, PermissionError> {
    // TODO(权限接入验收)：当前直接构造内部编排器；真实事件确认后另加字段映射与返回协议测试。
    EvaluatePermission::new(
        Arc::new(CordisGetPermissionMode(root.clone())),
        Arc::new(CordisGetPermissionCheckRules(root.clone())),
        Arc::new(TestSessionPermissionMode(
            root.get::<SessionPermissionModeService>().unwrap(),
        )),
        PermissionConfig {
            decision_rewrite_context: Some(root.clone()),
            ..config
        },
    )
    .evaluate_permission(call())
    .await
}
pub fn code(decision: PermissionDecision) -> &'static str {
    match decision {
        PermissionDecision::Allow { .. } => "allow",
        PermissionDecision::Deny { .. } => "deny",
        PermissionDecision::Ask(_) => "ask",
    }
}
pub fn runtime() -> Runtime {
    Runtime::new(tokio::runtime::Handle::current())
}

/// 使用真实环境服务区分禁用开关缺失和服务不可用，测试结束时释放注册。
pub async fn mount_environment(root: &Context) -> FiberHandle {
    use codeagent_plugin_environment_management::EnvironmentManagementPlugin;
    root.plugin(
        EnvironmentManagementPlugin,
        EnvironmentManagementPlugin::process_config(),
    )
    .await
    .unwrap()
}

pub async fn mount_permission_with(root: &Context, config: PermissionConfig) -> FiberHandle {
    root.spawn(PreparedPlugin::prepare(PermissionEvaluatePlugin, config).unwrap())
        .await
        .unwrap()
}

/// 发布启动方式；权限插件挂载时据此决定分类器不可用的写操作是转人工确认还是拒绝。
pub async fn mount_launch_mode(root: &Context, mode: core_runtime_services::LaunchMode) {
    let service = core_runtime_services::LaunchContextService::for_mode(mode);
    root.spawn(
        PreparedPlugin::prepare(
            FunctionPlugin::new(
                "test-launch-context",
                move |run: PluginRunContext, _: Arc<()>| {
                    let service = service.clone();
                    async move {
                        run.provide(Arc::new(service))
                            .map(|_| ())
                            .map_err(std::io::Error::other)
                    }
                },
            ),
            (),
        )
        .unwrap(),
    )
    .await
    .unwrap();
}
pub fn request(tool: &str, input: Value) -> FrozenToolCall {
    FrozenToolCall {
        tool_name: tool.into(),
        input,
        ..call()
    }
}

pub async fn set_mode(root: &Context, mode: &str) {
    root.get::<SessionPermissionModeService>()
        .unwrap()
        .call_async(|s, _| async move {
            s.set_session_permission_mode(ModeSelection::new(session(), mode))
                .await
        })
        .await
        .unwrap()
        .unwrap();
}

pub async fn evaluate_request(
    root: &Context,
    config: PermissionConfig,
    request: FrozenToolCall,
) -> Result<PermissionDecision, PermissionError> {
    EvaluatePermission::new(
        Arc::new(CordisGetPermissionMode(root.clone())),
        Arc::new(CordisGetPermissionCheckRules(root.clone())),
        Arc::new(TestSessionPermissionMode(
            root.get::<SessionPermissionModeService>().unwrap(),
        )),
        PermissionConfig {
            decision_rewrite_context: Some(root.clone()),
            ..config
        },
    )
    .evaluate_permission(request)
    .await
}

/// 向权限插件自己的规则存储里加入工作区级规则，返回新的版本号。
pub async fn add_rules(
    root: &Context,
    directory: &str,
    rules: Vec<codeagent_plugin_permission::contracts::permission_rules::RuleSpec>,
) -> u64 {
    use codeagent_plugin_permission::contracts::permission_rules::RuleManagement;
    let scope = codeagent_plugin_permission::permission_rules::workspace_rule_scope(directory);
    let service = root
        .get::<codeagent_plugin_permission::contracts::services::permission_rules::RuleManagementService>()
        .unwrap();
    let read_scope = scope.clone();
    let current = service
        .call_async(|s, _| async move { s.get_permission_rules(read_scope).await })
        .await
        .unwrap()
        .unwrap();
    let changes = rules
        .into_iter()
        .map(codeagent_plugin_permission::contracts::permission_rules::RuleChange::Add)
        .collect();
    service
        .call_async(|s, _| async move {
            s.update_permission_rules(scope.clone(), current.revision, changes)
                .await
        })
        .await
        .unwrap()
        .unwrap()
}
