//! auto 模式通过真实的模型服务插件判断操作是否安全：
//! 权限插件挂载时探测模型服务，判断时经 Cordis 服务槽调用模型。
pub mod support;
use agent_runtime_contracts::TurnAdmissionScope;
use codeagent_plugin_cac_llm::{LlmRuntimePlugin, model_catalog};
use codeagent_plugin_model_access::ModelProviderPlugin;
use codeagent_plugin_permission::PermissionEvaluatePlugin;
use codeagent_plugin_permission::contracts::permission::{
    FrozenToolCall, PermissionDecision, PermissionError,
};
use cordis_plugin_sdk::{
    Context, FiberHandle, FiberState, PluginRunContext, PreparedPlugin, sdk::FunctionPlugin,
};
use core_contracts::{
    CallContext, ErrorCategory, KernelMessage, KernelModelProvider, KernelModelRequest,
    ModelAction, ModelAdapter, ModelChunk, ModelChunkStream, ModelFailure, ModelProviderInfo,
    ModelRef, ModelReply, ModelRole, ModelRouteScope, ModelUsage,
};
use model_access_contracts::{ModelSelectionBackend, ModelSelectionError, SessionModelChoice};
use model_selection_contracts::services::ModelSelector;
use serde_json::json;
use std::sync::{Arc, Mutex};
use support::permission_evaluate::{
    evaluate_request, mount_launch_mode, request, runtime, set_mode,
};

type Reply = Result<&'static str, ErrorCategory>;
const ALLOW: Reply = Ok(r#"{"decision":"allow"}"#);
const DENY: Reply = Ok(r#"{"decision":"deny"}"#);
const ASK: Reply = Ok(r#"{"decision":"ask"}"#);
const UNAVAILABLE_READ_ONLY: &str = "auto mode classifier unavailable: read-only operation allowed";
const UNAVAILABLE_ASK: &str = "auto mode classifier unavailable: asking the user instead";
const UNAVAILABLE_DENY: &str = "auto mode classifier unavailable: write operation denied";

/// 按顺序给出回复的模型端口，并记下每次收到的系统提示、用户内容和调用主体。
#[derive(Clone)]
struct ScriptedProvider {
    replies: Arc<Mutex<Vec<Reply>>>,
    calls: Arc<Mutex<Vec<(String, String, String)>>>,
}

impl ScriptedProvider {
    fn new(replies: &[Reply]) -> Self {
        Self {
            replies: Arc::new(Mutex::new(replies.to_vec())),
            calls: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn calls(&self) -> Vec<(String, String, String)> {
        self.calls.lock().unwrap().clone()
    }

    fn reply(
        &self,
        request: KernelModelRequest<'_>,
        context: CallContext,
    ) -> Result<ModelReply, ModelFailure> {
        let system = match request.messages.first() {
            Some(KernelMessage::System(text)) => text.clone(),
            _ => String::new(),
        };
        let user = match request.messages.get(1) {
            Some(KernelMessage::User(text)) => text.clone(),
            _ => String::new(),
        };
        self.calls
            .lock()
            .unwrap()
            .push((context.subject_id.as_str().to_owned(), system, user));
        let mut replies = self.replies.lock().unwrap();
        let reply = replies
            .first()
            .copied()
            .expect("auto mode called the model more times than the test scripted");
        let _ = replies.remove(0);
        let reply = reply.map_err(ModelFailure::from)?;
        Ok(ModelReply {
            action: ModelAction::Final(reply.to_owned()),
            usage: ModelUsage {
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
                cost_micros: 0,
            },
        })
    }
}

impl ModelAdapter for ScriptedProvider {
    fn stream<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> ModelChunkStream<'a> {
        Box::pin(futures_util::stream::once(async move {
            ModelChunk::Finish(self.reply(request, context))
        }))
    }
}

struct LegacyProviderProbe;

impl KernelModelProvider for LegacyProviderProbe {
    async fn complete(
        &self,
        _: KernelModelRequest<'_>,
        _: CallContext,
    ) -> Result<ModelReply, ModelFailure> {
        panic!("permission evaluation dispatched to the retired provider entry point");
    }
}

/// 内置规则没有覆盖的写操作：规则没有结论，交给 auto 模式，也就是交给模型判断。
fn write_call() -> FrozenToolCall {
    request(
        "Bash",
        json!({ "command": "cargo build", "isReadOnly": false }),
    )
}

fn code(result: &Result<PermissionDecision, PermissionError>) -> &'static str {
    match result {
        Ok(PermissionDecision::Allow { .. }) => "allow",
        Ok(PermissionDecision::Deny { .. }) => "deny",
        Ok(PermissionDecision::Ask(_)) => "ask",
        Err(_) => "error",
    }
}

fn reasons(result: &Result<PermissionDecision, PermissionError>) -> String {
    match result {
        Ok(PermissionDecision::Allow { reasons })
        | Ok(PermissionDecision::Deny { reasons, .. }) => reasons.join(" | "),
        Ok(PermissionDecision::Ask(details)) => details.reasons.join(" | "),
        Err(_) => String::new(),
    }
}

/// 会话切到 auto 模式后判断一次写操作。
async fn decide(root: &Context) -> Result<PermissionDecision, PermissionError> {
    set_mode(root, "auto").await;
    evaluate_request(root, Default::default(), write_call()).await
}

async fn mount_model(root: &Context, provider: ScriptedProvider) -> FiberHandle {
    let model = ModelRef {
        provider_id: Some("scripted".into()),
        model_id: "classifier".into(),
    };
    let info = ModelProviderInfo {
        id: model.provider_id.clone().unwrap(),
        name: "Scripted".into(),
        models: vec![model.model_id.clone()],
        default_model: model.model_id.clone(),
    };
    let adapter: Arc<dyn ModelAdapter> = Arc::new(provider);
    let catalog = model_catalog(model.clone(), vec![info], [(model, adapter)].into());
    root.spawn(PreparedPlugin::prepare(LlmRuntimePlugin::for_fixed_catalog(catalog), ()).unwrap())
        .await
        .unwrap()
}

async fn mount_permission(root: &Context) -> FiberHandle {
    root.spawn(PreparedPlugin::prepare(PermissionEvaluatePlugin, Default::default()).unwrap())
        .await
        .unwrap()
}

/// 按给定的启动方式挂载权限插件。
async fn mount_permission_with(root: &Context, interactive: bool) -> FiberHandle {
    let config = codeagent_plugin_permission::PermissionConfig {
        interactive,
        ..Default::default()
    };
    root.spawn(PreparedPlugin::prepare(PermissionEvaluatePlugin, config).unwrap())
        .await
        .unwrap()
}

/// 记录角色查询并返回指定模型的模型选择服务替身。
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
    queries
}

/// 模型服务出现或消失后 Cordis 会重启依赖它的权限插件；等它重新变为 Active。
async fn settle(permission: &FiberHandle) {
    for _ in 0..100 {
        if permission.state().state == FiberState::Active {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("permission plugin did not become active again");
}

/// 模型服务先挂载、权限插件后挂载：规则没有结论的写操作由模型的回复决定。
#[tokio::test]
async fn auto_mode_decides_by_the_mounted_model_service() {
    let runtime = runtime();
    let root = runtime.context();
    let provider = ScriptedProvider::new(&[ALLOW, DENY, ASK, DENY, DENY, DENY]);
    mount_model(&root, provider.clone()).await;
    assert!(
        root.get::<model_access_contracts::services::LlmRuntime>()
            .is_err()
    );
    mount_selection(&root, "scripted", "classifier").await;
    mount_permission(&root).await;

    assert_eq!(code(&decide(&root).await), "allow");
    assert_eq!(code(&decide(&root).await), "deny");
    assert_eq!(code(&decide(&root).await), "ask");

    // 模型收到的是分类提示和本次工具调用，调用主体标记为权限模块。
    let calls = provider.calls();
    assert_eq!(calls.len(), 3);
    assert!(calls.iter().all(|(subject, _, _)| subject == "permission"));
    assert!(
        calls[0].1.contains("分类器"),
        "system prompt: {}",
        calls[0].1
    );
    assert!(
        calls[0].2.contains(r#"工具名：Bash"#),
        "user: {}",
        calls[0].2
    );
    assert!(calls[0].2.contains("cargo build"), "user: {}", calls[0].2);

    // 模型连续三次拒绝后不再让它判断，直接询问用户。
    assert_eq!(code(&decide(&root).await), "deny");
    assert_eq!(code(&decide(&root).await), "deny");
    let limited = decide(&root).await;
    assert_eq!(code(&limited), "ask");
    assert!(
        reasons(&limited).contains("denial limit reached"),
        "{}",
        reasons(&limited)
    );
    assert_eq!(provider.calls().len(), 6);
}

/// 模型调用失败与没有分类器走同一个降级分支：交互场景下写操作交给用户确认，
/// 只读操作放行；不会当成允许，也不会让权限判断整体报错。
#[tokio::test]
async fn auto_mode_degrades_when_the_model_fails() {
    let runtime = runtime();
    let root = runtime.context();
    let provider = ScriptedProvider::new(&[
        Err(ErrorCategory::Unavailable),
        Err(ErrorCategory::ResourceExhausted),
        Ok(r#"{"decision":"allow"}"#),
        Ok("完全看不懂"),
    ]);
    mount_model(&root, provider.clone()).await;
    mount_selection(&root, "scripted", "classifier").await;
    mount_permission(&root).await;

    // 前两次模型调用失败：写操作转人工确认，理由说明分类器不可用。
    let first = decide(&root).await;
    assert_eq!(code(&first), "ask");
    assert!(
        reasons(&first).contains(UNAVAILABLE_ASK),
        "{}",
        reasons(&first)
    );
    let second = decide(&root).await;
    assert_eq!(code(&second), "ask");
    // 模型恢复正常后按它的回复判断。
    assert_eq!(code(&decide(&root).await), "allow");
    // 模型给出了无法解析的内容：交给用户确认。
    assert_eq!(code(&decide(&root).await), "ask");
    assert_eq!(provider.calls().len(), 4);
}

/// 模型调用失败时，只读操作照常放行，不依赖分类器的结论。
#[tokio::test]
async fn auto_mode_allows_read_only_operations_when_the_model_fails() {
    let runtime = runtime();
    let root = runtime.context();
    let provider = ScriptedProvider::new(&[Err(ErrorCategory::Timeout)]);
    mount_model(&root, provider.clone()).await;
    mount_selection(&root, "scripted", "classifier").await;
    mount_permission(&root).await;

    set_mode(&root, "auto").await;
    // 带目标路径的读取才会进入模式判断并调用分类器；没有路径的只读调用在此之前就已放行。
    let read = request(
        "Read",
        json!({ "file_path": "readme.md", "isReadOnly": true, "resolvedFilePath": "/work/project/readme.md" }),
    );
    let allowed = evaluate_request(&root, Default::default(), read).await;
    assert_eq!(code(&allowed), "allow");
    assert!(
        reasons(&allowed).contains(UNAVAILABLE_READ_ONLY),
        "{}",
        reasons(&allowed)
    );
    // 规则没有结论时仍会先尝试分类器；失败后才按只读放行。
    assert_eq!(provider.calls().len(), 1, "{:?}", provider.calls());
}

/// 非交互启动时分类器不可用的写操作直接拒绝，分类码是 `auto_classifier_no_verdict`。
#[tokio::test]
async fn auto_mode_denies_writes_without_interaction_when_the_model_fails() {
    let runtime = runtime();
    let root = runtime.context();
    mount_launch_mode(&root, core_runtime_services::LaunchMode::NonInteractiveCli).await;
    let provider = ScriptedProvider::new(&[Err(ErrorCategory::Unavailable)]);
    mount_model(&root, provider.clone()).await;
    mount_selection(&root, "scripted", "classifier").await;
    mount_permission(&root).await;

    let denied = decide(&root).await;
    assert_eq!(code(&denied), "deny");
    assert!(
        reasons(&denied).contains(UNAVAILABLE_DENY),
        "{}",
        reasons(&denied)
    );
    let Ok(PermissionDecision::Deny {
        code: Some(code), ..
    }) = &denied
    else {
        panic!("a write operation without a classifier must be denied: {denied:?}")
    };
    assert_eq!(code, "auto_classifier_no_verdict");
}

/// 规则已经拒绝的操作不会交给模型。
#[tokio::test]
async fn auto_mode_does_not_call_the_model_for_operations_denied_by_rules() {
    let runtime = runtime();
    let root = runtime.context();
    let provider = ScriptedProvider::new(&[ALLOW]);
    mount_model(&root, provider.clone()).await;
    mount_permission(&root).await;

    set_mode(&root, "auto").await;
    let removed = request(
        "Bash",
        json!({ "command": "rm -rf /tmp", "isReadOnly": false }),
    );
    let result = evaluate_request(&root, Default::default(), removed).await;
    assert_eq!(code(&result), "deny");
    assert!(provider.calls().is_empty(), "{:?}", provider.calls());
}

/// 旧模型服务存在时，auto 模式也只接受对话运行时：交互场景下写操作转人工确认。
#[tokio::test]
async fn auto_mode_without_llm_runtime_asks_for_writes() {
    let runtime = runtime();
    let root = runtime.context();
    root.spawn(PreparedPlugin::prepare(ModelProviderPlugin::new(), LegacyProviderProbe).unwrap())
        .await
        .unwrap();
    mount_permission(&root).await;

    let written = decide(&root).await;
    assert_eq!(code(&written), "ask");
    assert!(
        reasons(&written).contains(UNAVAILABLE_ASK),
        "{}",
        reasons(&written)
    );
    set_mode(&root, "auto").await;
    let read = request(
        "Read",
        json!({ "file_path": "readme.md", "isReadOnly": true }),
    );
    assert_eq!(
        code(&evaluate_request(&root, Default::default(), read).await),
        "allow"
    );
}

/// 权限插件先挂载、模型服务后挂载：Cordis 重启权限插件后，auto 模式使用后挂载的模型。
#[tokio::test]
async fn auto_mode_uses_a_model_service_mounted_later() {
    let runtime = runtime();
    let root = runtime.context();
    mount_selection(&root, "scripted", "classifier").await;
    let permission = mount_permission(&root).await;
    let provider = ScriptedProvider::new(&[ALLOW]);
    mount_model(&root, provider.clone()).await;
    settle(&permission).await;

    assert_eq!(code(&decide(&root).await), "allow");
    assert_eq!(provider.calls().len(), 1);
}

/// 模型服务被卸载后写操作回到转人工确认；新的模型服务挂载后 auto 模式改用它，权限插件不需要人工重启。
#[tokio::test]
async fn auto_mode_follows_model_service_replacements() {
    let runtime = runtime();
    let root = runtime.context();
    let first = ScriptedProvider::new(&[ALLOW]);
    let model = mount_model(&root, first.clone()).await;
    mount_selection(&root, "scripted", "classifier").await;
    let permission = mount_permission(&root).await;
    assert_eq!(code(&decide(&root).await), "allow");

    model.dispose().await.unwrap();
    settle(&permission).await;
    let without_model = decide(&root).await;
    assert_eq!(code(&without_model), "ask");
    assert!(
        reasons(&without_model).contains(UNAVAILABLE_ASK),
        "{}",
        reasons(&without_model)
    );
    assert_eq!(first.calls().len(), 1);

    let second = ScriptedProvider::new(&[DENY, DENY]);
    mount_model(&root, second.clone()).await;
    settle(&permission).await;
    let replaced = decide(&root).await;
    assert_eq!(code(&replaced), "deny");
    assert!(
        !reasons(&replaced).contains(UNAVAILABLE_ASK),
        "{}",
        reasons(&replaced)
    );
    assert!(
        reasons(&replaced).contains("classifier denied"),
        "{}",
        reasons(&replaced)
    );
    assert_eq!(first.calls().len(), 1);
    assert_eq!(second.calls().len(), 1);
}

/// 一个最小的本机假模型服务：记下收到的请求，回复一段固定的模型文本。
async fn fake_model_server(reply: &'static str) -> (std::net::SocketAddr, Arc<Mutex<Vec<String>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let received = requests.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let received = received.clone();
            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut buffer = [0u8; 4096];
                let mut body_length = None;
                let mut header_end = None;
                loop {
                    let Ok(size) = stream.read(&mut buffer).await else {
                        return;
                    };
                    if size == 0 {
                        return;
                    }
                    raw.extend_from_slice(&buffer[..size]);
                    if header_end.is_none()
                        && let Some(position) =
                            raw.windows(4).position(|window| window == b"\r\n\r\n")
                    {
                        header_end = Some(position + 4);
                        let headers =
                            String::from_utf8_lossy(&raw[..position]).to_ascii_lowercase();
                        body_length = headers
                            .lines()
                            .find_map(|line| line.strip_prefix("content-length:"))
                            .and_then(|value| value.trim().parse::<usize>().ok())
                            .or(Some(0));
                    }
                    if let (Some(start), Some(length)) = (header_end, body_length)
                        && raw.len() >= start + length
                    {
                        break;
                    }
                }
                received
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&raw).into_owned());
                let body = format!(
                    r#"{{"choices":[{{"message":{{"role":"assistant","content":{reply}}},"finish_reason":"stop"}}],"usage":{{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}}}"#
                );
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
    (address, requests)
}

/// 按配置文件装配的方式挂载模型模块（模型目录和对话运行时），再挂载权限插件。
async fn mount_catalog_models(root: &Context, upstream: std::net::SocketAddr) {
    use codeagent_plugin_cac_llm::{CatalogConfig, CatalogPlugin, ProviderRegistration};
    use codeagent_plugin_model_providers::LoopbackModelProvider;
    let route =
        codeagent_plugin_model_providers::LoopbackModelProvider::new(upstream, "model-a", None)
            .unwrap();
    let config = CatalogConfig {
        default: core_contracts::ModelRef {
            provider_id: Some("first".into()),
            model_id: "model-a".into(),
        },
        providers: [ProviderRegistration {
            id: "first".into(),
            name: "first".into(),
            models: [("model-a".into(), route)].into(),
        }]
        .into(),
    };
    root.spawn(PreparedPlugin::prepare(CatalogPlugin::default(), config).unwrap())
        .await
        .unwrap();
    root.spawn(PreparedPlugin::prepare(LlmRuntimePlugin, ()).unwrap())
        .await
        .unwrap();
    mount_selection(root, "first", "model-a").await;
    mount_permission(root).await;
}

/// 按配置文件装配模型时，auto 模式通过模型模块调用配置里的默认模型，并按它的回复判断。
#[tokio::test]
async fn auto_mode_uses_the_default_model_of_the_model_catalog() {
    for (reply, expected) in [
        (r#""{\"decision\":\"deny\"}""#, "deny"),
        (r#""{\"decision\":\"allow\"}""#, "allow"),
    ] {
        let runtime = runtime();
        let root = runtime.context();
        let (upstream, requests) = fake_model_server(reply).await;
        mount_catalog_models(&root, upstream).await;

        let decision = decide(&root).await;
        assert_eq!(code(&decision), expected, "{reply}");

        // 请求发给了配置里的默认模型，内容是分类提示和本次工具调用。
        let requests = requests.lock().unwrap().clone();
        assert_eq!(requests.len(), 1, "{requests:?}");
        assert!(
            requests[0].contains(r#""model":"model-a""#),
            "{}",
            requests[0]
        );
        assert!(requests[0].contains("cargo build"), "{}", requests[0]);
    }
}

/// SDV for the small model used by the auto classifier.
/// # Brief
/// The auto classifier asks the selection service for the Small role with the session of the
/// evaluated call and sends the returned model to the model runtime instead of the default model.
#[tokio::test]
async fn sdv_auto_classifier_uses_the_resolved_small_model() {
    let (upstream, requests) = fake_model_server(r#""{\"decision\":\"allow\"}""#).await;
    let runtime = runtime();
    let root = runtime.context();
    let route =
        codeagent_plugin_model_providers::LoopbackModelProvider::new(upstream, "model-small", None)
            .unwrap();
    let default_route =
        codeagent_plugin_model_providers::LoopbackModelProvider::new(upstream, "model-a", None)
            .unwrap();
    let config = codeagent_plugin_cac_llm::CatalogConfig {
        default: ModelRef {
            provider_id: Some("first".into()),
            model_id: "model-a".into(),
        },
        providers: [codeagent_plugin_cac_llm::ProviderRegistration {
            id: "first".into(),
            name: "first".into(),
            models: [
                ("model-a".into(), default_route),
                ("model-small".into(), route),
            ]
            .into(),
        }]
        .into(),
    };
    root.spawn(
        PreparedPlugin::prepare(codeagent_plugin_cac_llm::CatalogPlugin::default(), config)
            .unwrap(),
    )
    .await
    .unwrap();
    root.spawn(PreparedPlugin::prepare(LlmRuntimePlugin, ()).unwrap())
        .await
        .unwrap();
    let queries = mount_selection(&root, "first", "model-small").await;
    mount_permission(&root).await;

    let decision = decide(&root).await;
    assert_eq!(code(&decision), "allow");
    let requests = requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert!(
        requests[0].contains(r#""model":"model-small""#),
        "{requests:?}"
    );
    assert_eq!(
        queries.lock().unwrap().as_slice(),
        [(
            ModelRole::Small,
            Some(crate::support::permission_evaluate::scope().session)
        )]
    );
}
