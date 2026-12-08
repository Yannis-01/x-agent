//! 审批风险解释组件的生命周期：模型服务晚于组件出现、被撤回或重新发布时，审批请求不受影响。
use crate::support::{
    permission_approval::{TestClock, TestManager, mount, request},
    permission_evaluate::runtime,
    settings::write_user_settings,
};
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
use core_contracts::ModelRef;
use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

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

/// 按配置文件装配的方式挂载对话运行时；撤回返回的句柄相当于模型服务消失。
async fn mount_model(root: &Context, upstream: SocketAddr) -> FiberHandle {
    let config = CatalogConfig {
        default: ModelRef {
            provider_id: "first".into(),
            model_id: "model-a".into(),
        },
        providers: [ProviderRegistration {
            id: "first".into(),
            name: "first".into(),
            models: [(
                "model-a".into(),
                LoopbackModelProvider::new(upstream, "model-a", None).unwrap(),
            )]
            .into(),
        }]
        .into(),
    };
    root.spawn(PreparedPlugin::prepare(CatalogPlugin::default(), config).unwrap())
        .await
        .unwrap();
    root.spawn(PreparedPlugin::prepare(LlmRuntimePlugin, ()).unwrap())
        .await
        .unwrap()
}

/// 模型上游回复的解释 JSON 文本。
const EXPLANATION: &str = r#"{"explanation":"仅输出联调标记，不修改文件","reasoning":"检查工具权限解释链路","risk":"LOW"}"#;

/// 可控的模型上游：每次请求都返回固定的解释，并记录请求次数。
async fn fake_model_server() -> (SocketAddr, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let calls = counter.clone();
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
                calls.fetch_add(1, Ordering::SeqCst);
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
    (address, calls)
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
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_pending(&manager, &id).await;

    mount_model(&root, upstream).await;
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
    let (upstream, calls) = fake_model_server().await;
    let model = mount_model(&root, upstream).await;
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

    mount_model(&root, upstream).await;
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
