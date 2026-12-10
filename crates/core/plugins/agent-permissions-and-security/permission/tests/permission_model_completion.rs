//! 模型文本适配器的调用用途、等待上限和角色查询：解释使用辅助调用，两项能力按模型侧解析出的小模型发起调用。
use agent_runtime_contracts::TurnAdmissionScope;
use codeagent_plugin_cac_llm::{
    CatalogConfig, CatalogPlugin, LlmRuntimePlugin, ProviderRegistration,
};
use codeagent_plugin_model_providers::LoopbackModelProvider;
use codeagent_plugin_permission::permission_evaluate::complete_model_text::{
    CompleteModelText, ModelServiceTextCompletion, ModelTextError, ModelTextStage,
};
use cordis_plugin_sdk::{
    Context, InjectSpec, Plugin, PluginRunContext, PreparedPlugin, Runtime, sdk::FunctionPlugin,
};
use core_contracts::{ModelRef, ModelRole, ModelRouteScope};
use model_access_contracts::{
    ModelSelectionBackend, ModelSelectionError, SessionModelChoice, inference::CallPurpose,
};
use model_selection_contracts::services::ModelSelector;
use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

const EXPLAIN_TIMEOUT: Duration = Duration::from_secs(480);
const REPLY: &str = r#"{"decision":"allow"}"#;

/// 在真实的插件上下文里创建适配器；插件声明了模型运行时和模型选择服务的可选依赖。
#[derive(Clone)]
struct Holder {
    slot: Arc<Mutex<Option<ModelServiceTextCompletion>>>,
    timeout: Duration,
    purpose: CallPurpose,
    role: Option<ModelRole>,
}

impl Plugin for Holder {
    type Config = Self;
    type Input = Self;
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        "test-text-completion-holder"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .optional::<model_access_contracts::LlmRuntimeService>()
            .optional::<ModelSelector>()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let completion = ModelServiceTextCompletion::new(ctx.context().clone())
            .with_timeout(config.timeout)
            .with_purpose(config.purpose);
        let completion = match config.role {
            Some(role) => completion.with_role(role),
            None => completion,
        };
        *config.slot.lock().unwrap() = Some(completion);
        Ok(())
    }
}

/// 按指定的用途、等待上限和角色创建适配器，并等待插件就绪。
async fn completion(
    root: &Context,
    timeout: Duration,
    purpose: CallPurpose,
    role: Option<ModelRole>,
) -> ModelServiceTextCompletion {
    let slot = Arc::new(Mutex::new(None));
    let holder = Holder {
        slot: slot.clone(),
        timeout,
        purpose,
        role,
    };
    root.spawn(PreparedPlugin::prepare(holder.clone(), holder).unwrap())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(completion) = slot.lock().unwrap().clone() {
                return completion;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the completion adapter was not created")
}

/// 解释使用的适配器：辅助调用、480 秒等待上限、按小模型角色调用。
async fn explanation(root: &Context) -> ModelServiceTextCompletion {
    completion(
        root,
        EXPLAIN_TIMEOUT,
        CallPurpose::Auxiliary,
        Some(ModelRole::Small),
    )
    .await
}

/// 按配置文件装配的方式挂载对话运行时：默认模型是 model-a，目录里另有 model-small。
async fn mount_runtime(root: &Context, upstream: SocketAddr) {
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
    root.spawn(PreparedPlugin::prepare(LlmRuntimePlugin, ()).unwrap())
        .await
        .unwrap();
}

/// 可控的模型上游：读完请求后延迟回复，或者保持连接但不回复。返回监听地址和收到的请求体。
async fn fake_model_server(
    delay: Option<Duration>,
    hang: bool,
) -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let bodies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = bodies.clone();
    tokio::spawn(async move {
        loop {
            let Ok(Ok((mut stream, _))) =
                tokio::time::timeout(Duration::from_secs(30), listener.accept()).await
            else {
                return;
            };
            let bodies = recorded.clone();
            tokio::spawn(async move { serve(&mut stream, delay, hang, bodies).await });
        }
    });
    (address, bodies)
}

async fn serve(
    stream: &mut TcpStream,
    delay: Option<Duration>,
    hang: bool,
    bodies: Arc<Mutex<Vec<String>>>,
) {
    let mut raw = Vec::new();
    let mut buffer = [0u8; 4096];
    // 读完请求头和请求体。
    loop {
        let Ok(read) = stream.read(&mut buffer).await else {
            return;
        };
        if read == 0 {
            return;
        }
        raw.extend_from_slice(&buffer[..read]);
        if let Some(header_end) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&raw[..header_end]).to_ascii_lowercase();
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
    if hang {
        std::future::pending::<()>().await;
        return;
    }
    if let Some(delay) = delay {
        tokio::time::sleep(delay).await;
    }
    let content = serde_json::to_string(REPLY).unwrap();
    let body = format!(
        r#"{{"choices":[{{"message":{{"role":"assistant","content":{content}}},"finish_reason":"stop"}}],"usage":{{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}}}"#
    );
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// 记录角色查询参数并返回指定结果的模型选择服务替身。
#[derive(Clone)]
struct FakeSelection {
    model: ModelRef,
    fail: bool,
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
        if self.fail {
            Err(ModelSelectionError::ModelUnavailable)
        } else {
            Ok(self.model.clone())
        }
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

fn model(id: &str) -> ModelRef {
    ModelRef {
        provider_id: Some("first".into()),
        model_id: id.into(),
    }
}

fn selection(model: ModelRef, fail: bool) -> FakeSelection {
    FakeSelection {
        model,
        fail,
        queries: Arc::new(Mutex::new(Vec::new())),
    }
}

/// 发布模型选择服务的测试插件。
async fn mount_selection(root: &Context, selection: FakeSelection) {
    root.spawn(
        PreparedPlugin::prepare(
            FunctionPlugin::new(
                "test-model-selection",
                move |ctx: PluginRunContext, selection: Arc<FakeSelection>| async move {
                    ctx.provide(Arc::new(ModelSelector::new((*selection).clone())))
                        .map_err(std::io::Error::other)
                        .map(|_| ())
                },
            ),
            selection,
        )
        .unwrap(),
    )
    .await
    .unwrap();
}

/// SDV for completing text without the model runtime.
/// # Brief
/// When the model runtime is not available the adapter reports the lookup stage as unavailable.
#[tokio::test]
async fn sdv_completion_without_model_reports_the_lookup_stage() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let completion = completion(
        &runtime.context(),
        EXPLAIN_TIMEOUT,
        CallPurpose::Auxiliary,
        None,
    )
    .await;
    assert_eq!(
        completion.complete_text(None, "system", "user").await,
        Err(ModelTextError::Unavailable {
            stage: ModelTextStage::Lookup,
        })
    );
}

/// SDV for the waiting limit of the completion adapter.
/// # Brief
/// A model that never replies is still awaited shortly before a two second limit and reports a
/// timeout once the limit passes.
#[tokio::test]
async fn sdv_completion_honors_the_timeout() {
    let (upstream, _) = fake_model_server(None, true).await;
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    mount_runtime(&runtime.context(), upstream).await;
    let completion = completion(
        &runtime.context(),
        Duration::from_secs(2),
        CallPurpose::Auxiliary,
        None,
    )
    .await;
    let task = tokio::spawn(async move { completion.complete_text(None, "system", "user").await });
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(
        !task.is_finished(),
        "the runtime entry stopped before the limit"
    );
    assert_eq!(task.await.unwrap(), Err(ModelTextError::Timeout));
}

/// SDV for the call purpose of risk explanations.
/// # Brief
/// A model that replies after 9 seconds is too slow for the auto classifier entry but fast enough
/// for the auxiliary entry used by risk explanations.
#[tokio::test]
async fn sdv_explanation_uses_auxiliary_deadline() {
    let (upstream, requests) = fake_model_server(Some(Duration::from_secs(9)), false).await;
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    mount_runtime(&runtime.context(), upstream).await;
    mount_selection(&runtime.context(), selection(model("model-small"), false)).await;

    let classifier = completion(
        &runtime.context(),
        EXPLAIN_TIMEOUT,
        CallPurpose::AutoClassifier,
        None,
    )
    .await;
    assert!(
        classifier
            .complete_text(None, "system", "user")
            .await
            .is_err()
    );

    let explanation = explanation(&runtime.context()).await;
    assert_eq!(
        explanation.complete_text(None, "system", "user").await,
        Ok(REPLY.to_owned())
    );
    assert_eq!(requests.lock().unwrap().len(), 2);
}

/// SDV for calls that use the small model resolved by the model selection service.
/// # Brief
/// The adapter asks the selection service for the Small role and sends the returned model to the
/// model runtime. The default model is not used.
#[tokio::test]
async fn sdv_completion_uses_the_resolved_small_model() {
    let (upstream, requests) = fake_model_server(None, false).await;
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    mount_runtime(&runtime.context(), upstream).await;
    mount_selection(&runtime.context(), selection(model("model-small"), false)).await;
    let completion = explanation(&runtime.context()).await;
    assert_eq!(
        completion.complete_text(None, "system", "user").await,
        Ok(REPLY.to_owned())
    );
    let requests = requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].contains(r#""model":"model-small""#),
        "{requests:?}"
    );
    assert!(
        !requests[0].contains(r#""model":"model-a""#),
        "{requests:?}"
    );
}

/// SDV for the model returned by the model side's own fallback.
/// # Brief
/// When the selection service returns a model that is not declared as Small, the adapter uses
/// that model as is and does not pick another one.
#[tokio::test]
async fn sdv_completion_uses_the_model_returned_by_fallback() {
    let (upstream, requests) = fake_model_server(None, false).await;
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    mount_runtime(&runtime.context(), upstream).await;
    let selector = selection(model("model-a"), false);
    mount_selection(&runtime.context(), selector.clone()).await;
    let completion = explanation(&runtime.context()).await;
    assert_eq!(
        completion.complete_text(None, "system", "user").await,
        Ok(REPLY.to_owned())
    );
    let requests = requests.lock().unwrap().clone();
    assert!(requests[0].contains(r#""model":"model-a""#), "{requests:?}");
    assert_eq!(
        selector.queries.lock().unwrap().len(),
        1,
        "the caller must ask the model side"
    );
}

/// SDV for a failing role resolution.
/// # Brief
/// When the selection service reports an error, or is not mounted, the adapter reports the role
/// stage as unavailable and never sends a model request.
#[tokio::test]
async fn sdv_completion_reports_unavailable_when_role_resolution_fails() {
    let expected = Err(ModelTextError::Unavailable {
        stage: ModelTextStage::Role,
    });
    for mounted in [true, false] {
        let (upstream, requests) = fake_model_server(None, false).await;
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        mount_runtime(&runtime.context(), upstream).await;
        if mounted {
            mount_selection(&runtime.context(), selection(model("model-small"), true)).await;
        }
        let completion = explanation(&runtime.context()).await;
        assert_eq!(
            completion.complete_text(None, "system", "user").await,
            expected,
            "mounted: {mounted}"
        );
        assert!(requests.lock().unwrap().is_empty(), "mounted: {mounted}");
    }
}

/// SDV for the session passed to role resolution.
/// # Brief
/// The adapter always asks for the Small role and passes the caller's session through: the given
/// session when there is one, and no session when there is none.
#[tokio::test]
async fn sdv_completion_passes_the_session_to_role_resolution() {
    let (upstream, _) = fake_model_server(None, false).await;
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    mount_runtime(&runtime.context(), upstream).await;
    let selector = selection(model("model-small"), false);
    mount_selection(&runtime.context(), selector.clone()).await;
    let completion = explanation(&runtime.context()).await;
    completion
        .complete_text(Some("s1"), "system", "user")
        .await
        .unwrap();
    completion
        .complete_text(None, "system", "user")
        .await
        .unwrap();
    assert_eq!(
        *selector.queries.lock().unwrap(),
        vec![
            (ModelRole::Small, Some("s1".to_owned())),
            (ModelRole::Small, None)
        ]
    );
}
