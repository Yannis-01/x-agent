//! 审批风险解释组件的生命周期：模型服务晚于组件出现、被撤回或重新发布时，审批请求不受影响。
use crate::support::{
    permission_approval::{TestClock, TestManager, mount, request, scope},
    permission_evaluate::runtime,
    settings::write_user_settings,
};
use agent_runtime_contracts::TurnAdmissionScope;
use codeagent_plugin_cac_llm::{
    CatalogConfig, CatalogPlugin, LlmRuntimePlugin, ProviderRegistration,
};
use codeagent_plugin_configuration_and_feature_flags::SettingsPlugin;
use codeagent_plugin_model_providers::LoopbackModelProvider;
use codeagent_plugin_permission_approval::contracts::permission_approval::{
    AskState, ExplainPermission, ManagePermissionApproval, PendingAskQuery,
    PermissionExplainFailure, PermissionExplainOutcome, PermissionExplanation, PermissionRisk,
};
use codeagent_plugin_permission_approval::contracts::services::permission_approval::ExplainPermissionService;
use codeagent_plugin_permission_approval::{ApprovalLimits, PermissionExplanationPlugin};
use cordis_plugin_sdk::{Context, FiberHandle, FiberState, PreparedPlugin};
use core_contracts::{ModelRef, ModelRole, ModelRouteScope};
use model_access_contracts::{ModelSelectionBackend, ModelSelectionError, SessionModelChoice};
use model_selection_contracts::services::ModelSelector;
use std::{net::SocketAddr, sync::Arc, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// 解释成功时的固定结果。
fn generated() -> PermissionExplainOutcome {
    PermissionExplainOutcome::Generated(PermissionExplanation {
        text: "仅输出联调标记，不修改文件".into(),
        risk: PermissionRisk::Low,
        risk_desc: "检查工具权限解释链路".into(),
    })
}

use std::sync::Mutex;

const UNAVAILABLE: PermissionExplainOutcome =
    PermissionExplainOutcome::Unavailable(PermissionExplainFailure::ModelUnavailable);

/// 按配置文件装配的方式挂载对话运行时；撤回返回的句柄相当于模型服务消失。
async fn mount_model(
    root: &Context,
    upstream: SocketAddr,
) -> (FiberHandle, Arc<Mutex<Vec<(ModelRole, Option<String>)>>>) {
    let config = CatalogConfig {
        default: ModelRef {
            provider_id: Some("first".into()),
            model_id: "model-a".into(),
        },
        providers: [ProviderRegistration {
            id: "first".into(),
            name: "first".into(),
            models: [
                (
                    "model-a".into(),
                    LoopbackModelProvider::new(upstream, "model-a", None).unwrap(),
                ),
                (
                    "model-small".into(),
                    LoopbackModelProvider::new(upstream, "model-small", None).unwrap(),
                ),
            ]
            .into(),
        }]
        .into(),
    };
    root.spawn(PreparedPlugin::prepare(CatalogPlugin::default(), config).unwrap())
        .await
        .unwrap();
    let handle = root
        .spawn(PreparedPlugin::prepare(LlmRuntimePlugin, ()).unwrap())
        .await
        .unwrap();
    let queries = mount_selection(root, "first", "model-small").await;
    (handle, queries)
}

/// 模型上游回复的解释 JSON 文本。
const EXPLANATION: &str = r#"{"explanation":"仅输出联调标记，不修改文件","reasoning":"检查工具权限解释链路","risk":"LOW"}"#;

/// 返回固定模型并记录角色查询的模型选择服务替身。
#[derive(Clone)]
struct FakeSelection {
    model: ModelRef,
    queries: Arc<Mutex<Vec<(ModelRole, Option<String>)>>>,
}

impl ModelSelectionBackend for FakeSelection {
    fn current(
        &self,
        _: &str,
        _: TurnAdmissionScope<'_>,
    ) -> Result<SessionModelChoice, ModelSelectionError> {
        Err(ModelSelectionError::Unavailable)
    }

    fn select_for_session(
        &self,
        _: &str,
        _: TurnAdmissionScope<'_>,
        _: &ModelRef,
    ) -> Result<(), ModelSelectionError> {
        Err(ModelSelectionError::Unavailable)
    }

    fn restore_default(
        &self,
        _: &str,
        _: TurnAdmissionScope<'_>,
    ) -> Result<ModelRef, ModelSelectionError> {
        Err(ModelSelectionError::Unavailable)
    }

    fn resolve_role(
        &self,
        role: ModelRole,
        session_id: Option<&str>,
        _: Option<TurnAdmissionScope<'_>>,
    ) -> Result<ModelRef, ModelSelectionError> {
        self.queries
            .lock()
            .unwrap()
            .push((role, session_id.map(str::to_owned)));
        Ok(self.model.clone())
    }

    fn default_preference(
        &self,
        _: TurnAdmissionScope<'_>,
    ) -> Result<Option<ModelRef>, ModelSelectionError> {
        Err(ModelSelectionError::Unavailable)
    }

    fn set_default(
        &self,
        _: TurnAdmissionScope<'_>,
        _: Option<&ModelRef>,
    ) -> Result<(), ModelSelectionError> {
        Err(ModelSelectionError::Unavailable)
    }

    fn initial_model(&self, _: TurnAdmissionScope<'_>) -> Result<ModelRef, ModelSelectionError> {
        Ok(self.model.clone())
    }

    fn initial_model_for(
        &self,
        _: TurnAdmissionScope<'_>,
        _: &ModelRouteScope,
    ) -> Result<ModelRef, ModelSelectionError> {
        Ok(self.model.clone())
    }
}

/// 发布模型选择服务的测试插件，返回它记录的角色查询。
async fn mount_selection(
    root: &Context,
    provider_id: &str,
    model_id: &str,
) -> Arc<Mutex<Vec<(ModelRole, Option<String>)>>> {
    let selection = FakeSelection {
        model: ModelRef {
            provider_id: Some(provider_id.into()),
            model_id: model_id.into(),
        },
        queries: Arc::new(Mutex::new(Vec::new())),
    };
    let queries = selection.queries.clone();
    root
        .spawn(
            PreparedPlugin::prepare(
                cordis_plugin_sdk::sdk::FunctionPlugin::new(
                    "test-model-selection",
                    move |ctx: cordis_plugin_sdk::PluginRunContext,
                          selection: Arc<FakeSelection>| {
                        async move {
                            ctx.provide(Arc::new(ModelSelector::new((*selection).clone())))
                                .map_err(std::io::Error::other)
                                .map(|_| ())
                        }
                    },
                ),
                selection,
            )
            .unwrap(),
        )
        .await
        .unwrap();
    queries
}

/// 可控的模型上游：每次请求都返回固定的解释，并记录请求次数。
async fn fake_model_server() -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let bodies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = bodies.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let bodies = recorded.clone();
            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut buffer = [0u8; 4096];
                loop {
                    let Ok(read) = stream.read(&mut buffer).await else {
                        return;
                    };
                    if read == 0 {
                        return;
                    }
                    raw.extend_from_slice(&buffer[..read]);
                    if let Some(header_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        let headers =
                            String::from_utf8_lossy(&raw[..header_end]).to_ascii_lowercase();
                        let length = headers
                            .lines()
                            .find_map(|line| line.strip_prefix("content-length:"))
                            .and_then(|value| value.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if raw.len() >= header_end + 4 + length {
                            break;
                        }
                    }
                }
                bodies
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&raw).into_owned());
                let body = serde_json::json!({
                    "choices": [{"message": {"role": "assistant", "content": EXPLANATION}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
                })
                .to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    (address, bodies)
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
    let (upstream, calls) = fake_model_server().await;

    assert_eq!(explain(&root, &id).await, UNAVAILABLE);
    assert_eq!(calls.lock().unwrap().len(), 0);
    assert_pending(&manager, &id).await;

    let _ = mount_model(&root, upstream).await;
    settle(&explainer).await;
    assert_eq!(wait_for_state(&root, &id, generated()).await, generated());
    assert_eq!(calls.lock().unwrap().len(), 1);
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
    let (upstream, calls) = fake_model_server().await;
    let (model, _) = mount_model(&root, upstream).await;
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
        calls.lock().unwrap().len(),
        1,
        "the retired model was called"
    );
    assert_pending(&manager, &id).await;

    let _ = mount_model(&root, upstream).await;
    assert_eq!(wait_for_state(&root, &id, generated()).await, generated());
    assert_eq!(calls.lock().unwrap().len(), 2);
    // 每次解释都发给模型选择服务返回的小模型，而不是默认模型。
    assert!(
        calls
            .lock()
            .unwrap()
            .iter()
            .all(|body| body.contains(r#""model":"model-small""#)),
        "{:?}",
        calls.lock().unwrap()
    );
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

/// SDV for the session the explanation passes to role resolution.
/// # Brief
/// The explanation asks the selection service for the Small role with the session of the approval
/// request. An approval without a session is resolved without a session.
#[tokio::test]
async fn sdv_explanation_passes_the_approval_session_to_role_resolution() {
    let temp = tempfile::tempdir().unwrap();
    let runtime = runtime();
    let root = runtime.context();
    let (manager, explainer) = mount_explanation(&root, temp.path()).await;
    let (upstream, _) = fake_model_server().await;
    let (_, queries) = mount_model(&root, upstream).await;
    settle(&explainer).await;
    let with_session = manager
        .create_permission_ask(request("role-with-session"))
        .await
        .unwrap()
        .request
        .id;
    let mut without = request("role-without-session");
    without.scope.session = None;
    let without_session = manager
        .create_permission_ask(without)
        .await
        .unwrap()
        .request
        .id;

    // 模型选择服务晚于解释组件挂载，组件会重建一次；等到重建完成后再比较。
    assert_eq!(
        wait_for_state(&root, &with_session, generated()).await,
        generated()
    );
    assert_eq!(
        wait_for_state(&root, &without_session, generated()).await,
        generated()
    );
    let queries = queries.lock().unwrap().clone();
    assert_eq!(queries.len(), 2, "{queries:?}");
    assert_eq!(queries[0], (ModelRole::Small, scope().session));
    assert_eq!(queries[1], (ModelRole::Small, None));
}
