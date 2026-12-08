//! 审批风险解释组件的生命周期：模型服务晚于组件出现、被撤回或重新发布时，审批请求不受影响。
use crate::support::{
    permission_approval::{TestClock, TestManager, mount, request},
    permission_evaluate::runtime,
    settings::write_user_settings,
};
use codeagent_plugin_configuration_and_feature_flags::SettingsPlugin;
use codeagent_plugin_permission_approval::contracts::permission_approval::{
    AskState, ExplainPermission, ManagePermissionApproval, PendingAskQuery,
    PermissionExplainFailure, PermissionExplainOutcome, PermissionExplanation, PermissionRisk,
};
use codeagent_plugin_permission_approval::contracts::services::permission_approval::ExplainPermissionService;
use codeagent_plugin_permission_approval::{ApprovalLimits, PermissionExplanationPlugin};
use cordis_plugin_sdk::{Context, FiberHandle, FiberState, PreparedPlugin, sdk::FunctionPlugin};
use core_contracts::{
    CallContext, ErrorCategory, KernelModelRequest, ModelAction, ModelChunkStream, ModelReply,
    ModelUsage, TextProviderIdentity,
};
use model_access_contracts::services::ModelProviderService;
use model_access_contracts::{ModelFuture, services::ModelBackend};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

/// 解释成功时的固定结果。
fn generated() -> PermissionExplainOutcome {
    PermissionExplainOutcome::Generated(PermissionExplanation {
        text: "仅输出联调标记，不修改文件".into(),
        risk: PermissionRisk::Low,
        risk_desc: "检查工具权限解释链路".into(),
    })
}

const UNAVAILABLE: PermissionExplainOutcome =
    PermissionExplainOutcome::Unavailable(PermissionExplainFailure::ModelUnavailable);

/// 记录调用次数并返回固定解释的模型后端。
#[derive(Clone)]
struct ScriptedBackend(Arc<AtomicUsize>);

impl ModelBackend for ScriptedBackend {
    fn is_active(&self) -> bool {
        true
    }
    fn preflight(&self, _: &KernelModelRequest<'_>, _: &CallContext) -> Result<(), ErrorCategory> {
        Ok(())
    }
    fn text_provider_identity(&self) -> Option<TextProviderIdentity> {
        None
    }
    fn approval_provider_identity(&self) -> Option<TextProviderIdentity> {
        None
    }
    fn pins_dispatch_configuration(&self) -> bool {
        false
    }
    fn stream<'a>(&'a self, _: KernelModelRequest<'a>, _: CallContext) -> ModelChunkStream<'a> {
        Box::pin(futures_util::stream::empty())
    }
    fn complete<'a>(&'a self, _: KernelModelRequest<'a>, _: CallContext) -> ModelFuture<'a> {
        let calls = self.0.clone();
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            let reply = r#"{"explanation":"仅输出联调标记，不修改文件","reasoning":"检查工具权限解释链路","risk":"LOW"}"#;
            Ok(ModelReply {
                action: ModelAction::Final(reply.to_owned()),
                usage: ModelUsage {
                    input_tokens: 0,
                    output_tokens: 0,
                    cached_input_tokens: 0,
                    cost_micros: 0,
                },
            })
        })
    }
}

/// 发布模型服务槽的测试插件；撤回它相当于模型服务消失。
async fn mount_model(root: &Context, calls: Arc<AtomicUsize>) -> FiberHandle {
    let backend = ScriptedBackend(calls);
    root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "test-model-provider",
                    move |ctx: cordis_plugin_sdk::PluginRunContext,
                          backend: Arc<ScriptedBackend>| {
                        async move {
                            ctx.provide(Arc::new(ModelProviderService::new((*backend).clone())))
                                .map_err(std::io::Error::other)
                                .map(|_| ())
                        }
                    },
                ),
                backend,
            )
            .unwrap(),
        )
        .await
        .unwrap()
}

/// 挂载真实的配置、审批和解释组件，返回审批管理入口。
async fn mount_explanation(
    root: &Context,
    settings: &std::path::Path,
) -> (TestManager, FiberHandle) {
    root.plugin(
        SettingsPlugin,
        Some(write_user_settings(
            settings,
            r#"{"permissionExplainerEnabled":true}"#,
        )),
    )
    .await
    .unwrap();
    let (_, manager) = mount(
        root,
        Arc::new(TestClock::default()),
        ApprovalLimits::default(),
    )
    .await;
    let explainer = root
        .spawn(PreparedPlugin::prepare(PermissionExplanationPlugin, ()).unwrap())
        .await
        .unwrap();
    (manager, explainer)
}

async fn settle(handle: &FiberHandle) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while handle.state().state != FiberState::Active {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the explanation plugin did not become active");
}

/// 通过解释服务查询一次；组件重建期间服务可能短暂不可用，调用方按不可用处理。
async fn explain(root: &Context, id: &str) -> PermissionExplainOutcome {
    let Ok(service) = root.get::<ExplainPermissionService>() else {
        return UNAVAILABLE;
    };
    let id = id.to_owned();
    service
        .call_async(move |service, _| async move { service.explain_permission(&id).await })
        .await
        .unwrap_or(Ok(UNAVAILABLE))
        .unwrap()
}

async fn assert_pending(manager: &TestManager, id: &str) {
    let view = manager.get_permission_ask(id.to_owned()).await.unwrap();
    assert_eq!(view.state, AskState::Pending, "the approval was resolved");
    let page = manager
        .get_pending_permission_asks(PendingAskQuery {
            scope: view.scope.clone(),
            after: None,
            limit: 10,
        })
        .await
        .unwrap();
    assert!(
        page.requests.iter().any(|ask| ask.id == id),
        "the approval left the pending list"
    );
}

/// SDV for a model service that appears after the explanation component.
/// # Brief
/// Without a model the explanation reports model_unavailable and the model is not called. Once the
/// model service is published the same pending request gets an explanation.
#[tokio::test]
async fn sdv_explainer_late_model_keeps_pending_request() {
    let temp = tempfile::tempdir().unwrap();
    let runtime = runtime();
    let root = runtime.context();
    let (manager, explainer) = mount_explanation(&root, temp.path()).await;
    let id = manager
        .create_permission_ask(request("late-model"))
        .await
        .unwrap()
        .request
        .id;
    let calls = Arc::new(AtomicUsize::new(0));

    assert_eq!(explain(&root, &id).await, UNAVAILABLE);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_pending(&manager, &id).await;

    mount_model(&root, calls.clone()).await;
    settle(&explainer).await;
    assert_eq!(wait_for_state(&root, &id, generated()).await, generated());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_pending(&manager, &id).await;
}

/// SDV for replacing the model service while an approval is pending.
/// # Brief
/// With a model the explanation is generated. Removing the model makes the explanation unavailable
/// again without resolving the approval; publishing a new model restores explanations for the
/// same request, and the model is called once per explanation.
#[tokio::test]
async fn sdv_explainer_restart_does_not_resolve_approval() {
    let temp = tempfile::tempdir().unwrap();
    let runtime = runtime();
    let root = runtime.context();
    let (manager, explainer) = mount_explanation(&root, temp.path()).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let model = mount_model(&root, calls.clone()).await;
    settle(&explainer).await;
    let id = manager
        .create_permission_ask(request("restart-model"))
        .await
        .unwrap()
        .request
        .id;
    assert_eq!(explain(&root, &id).await, generated());

    // 撤回发布模型服务的插件：解释组件随之重建，审批组件不依赖模型，不受影响。
    model.dispose().await.unwrap();
    assert_eq!(wait_for_state(&root, &id, UNAVAILABLE).await, UNAVAILABLE);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "the retired model was called"
    );
    assert_pending(&manager, &id).await;

    mount_model(&root, calls.clone()).await;
    assert_eq!(wait_for_state(&root, &id, generated()).await, generated());
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_pending(&manager, &id).await;
}
/// 等待解释结果等于目标值；组件重建期间服务可能短暂不可用，因此重试到出现目标结果。
async fn wait_for_state(
    root: &Context,
    id: &str,
    expected: PermissionExplainOutcome,
) -> PermissionExplainOutcome {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let outcome = explain(root, id).await;
            if outcome == expected {
                return outcome;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or(UNAVAILABLE)
}
