//! 模型文本适配器的调用用途和等待上限：两个模型入口受同一个等待上限约束，解释使用辅助调用。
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
use core_contracts::{
    CallContext, ErrorCategory, KernelModelRequest, ModelAction, ModelChunkStream, ModelRef,
    ModelReply, ModelUsage, TextProviderIdentity,
};
use model_access_contracts::{
    ModelFuture,
    inference::CallPurpose,
    services::{ModelBackend, ModelProviderService},
};
use std::{
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

const EXPLAIN_TIMEOUT: Duration = Duration::from_secs(480);
const REPLY: &str = r#"{"decision":"allow"}"#;

/// 发布模型服务槽的测试后端：可以延迟回复或一直不回复。
#[derive(Clone)]
struct DelayedBackend {
    delay: Option<Duration>,
    calls: Arc<AtomicUsize>,
}

impl ModelBackend for DelayedBackend {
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
        let delay = self.delay;
        let calls = self.calls.clone();
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            if let Some(delay) = delay {
                tokio::time::sleep(delay).await;
            } else {
                std::future::pending::<()>().await;
            }
            Ok(ModelReply {
                action: ModelAction::Final(REPLY.to_owned()),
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

/// 在真实的插件上下文里创建适配器；插件声明了两个模型服务的可选依赖。
#[derive(Clone)]
struct Holder {
    slot: Arc<Mutex<Option<ModelServiceTextCompletion>>>,
    timeout: Duration,
    purpose: CallPurpose,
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
            .optional::<ModelProviderService>()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        *config.slot.lock().unwrap() = Some(
            ModelServiceTextCompletion::new(ctx.context().clone())
                .with_timeout(config.timeout)
                .with_purpose(config.purpose),
        );
        Ok(())
    }
}

/// 等待插件上下文里的适配器就绪。
async fn completion(
    root: &Context,
    timeout: Duration,
    purpose: CallPurpose,
) -> ModelServiceTextCompletion {
    let slot = Arc::new(Mutex::new(None));
    root.spawn(
        PreparedPlugin::prepare(
            Holder {
                slot: slot.clone(),
                timeout,
                purpose,
            },
            Holder {
                slot: slot.clone(),
                timeout,
                purpose,
            },
        )
        .unwrap(),
    )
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

async fn mount_provider(root: &Context, backend: DelayedBackend) {
    root.spawn(
        PreparedPlugin::prepare(
            FunctionPlugin::new(
                "test-model-provider",
                move |ctx: PluginRunContext, backend: Arc<DelayedBackend>| async move {
                    ctx.provide(Arc::new(ModelProviderService::new((*backend).clone())))
                        .map_err(std::io::Error::other)
                        .map(|_| ())
                },
            ),
            backend,
        )
        .unwrap(),
    )
    .await
    .unwrap();
}

/// 按配置文件装配的方式挂载对话运行时，模型指向本机的可控上游。
async fn mount_runtime(root: &Context, upstream: SocketAddr) {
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
        .unwrap();
}

/// 可控的模型上游：读完请求后延迟回复，或者保持连接但不回复。返回监听地址和请求计数。
async fn fake_model_server(delay: Option<Duration>, hang: bool) -> (SocketAddr, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    tokio::spawn(async move {
        loop {
            let Ok(Ok((mut stream, _))) =
                tokio::time::timeout(Duration::from_secs(30), listener.accept()).await
            else {
                return;
            };
            let calls = counter.clone();
            tokio::spawn(async move { serve(&mut stream, delay, hang, calls).await });
        }
    });
    (address, calls)
}

async fn serve(
    stream: &mut TcpStream,
    delay: Option<Duration>,
    hang: bool,
    calls: Arc<AtomicUsize>,
) {
    let mut raw = Vec::new();
    let mut buffer = [0u8; 4096];
    // 读完请求头和请求体；模型请求没有请求体以外的分帧。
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
    calls.fetch_add(1, Ordering::SeqCst);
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

/// SDV for completing text without any model service.
/// # Brief
/// When neither model service is available the adapter reports the lookup stage as unavailable.
#[tokio::test]
async fn sdv_completion_without_model_reports_the_lookup_stage() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let completion = completion(&runtime.context(), EXPLAIN_TIMEOUT, CallPurpose::Auxiliary).await;
    assert_eq!(
        completion.complete_text("system", "user").await,
        Err(ModelTextError::Unavailable {
            stage: ModelTextStage::Lookup,
        })
    );
}

/// SDV for the waiting limit on both model entries.
/// # Brief
/// With the explanation's 480 second limit, replies at 9, 61 and 479 seconds succeed, and a model
/// that never replies is still awaited at 479 seconds and reports a timeout at 480 seconds. The
/// clock is paused, so the test does not wait in real time.
#[tokio::test]
async fn sdv_completion_timeout_covers_both_backends() {
    tokio::time::pause();

    // 模型服务槽入口。
    for delay in [9, 61, 479] {
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let calls = Arc::new(AtomicUsize::new(0));
        mount_provider(
            &runtime.context(),
            DelayedBackend {
                delay: Some(Duration::from_secs(delay)),
                calls: calls.clone(),
            },
        )
        .await;
        let completion =
            completion(&runtime.context(), EXPLAIN_TIMEOUT, CallPurpose::Auxiliary).await;
        assert_eq!(
            completion.complete_text("system", "user").await,
            Ok(REPLY.to_owned()),
            "{delay}s"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
    // 一直不回复的模型：479 秒时仍在等待，480 秒时报告超时。
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    mount_provider(
        &runtime.context(),
        DelayedBackend {
            delay: None,
            calls: Arc::new(AtomicUsize::new(0)),
        },
    )
    .await;
    let completion = completion(&runtime.context(), EXPLAIN_TIMEOUT, CallPurpose::Auxiliary).await;
    let mut task = tokio::spawn(async move { completion.complete_text("system", "user").await });
    tokio::time::advance(Duration::from_secs(479)).await;
    let early = tokio::time::timeout(Duration::from_millis(50), &mut task).await;
    assert!(
        early.is_err(),
        "the call stopped before 479 seconds: {early:?}"
    );
    tokio::time::advance(Duration::from_secs(2)).await;
    assert_eq!(task.await.unwrap(), Err(ModelTextError::Timeout));
}

/// SDV for the waiting limit on the conversation runtime entry.
/// # Brief
/// The model runtime entry goes through a real HTTP transport whose own timers follow the paused
/// clock, so this entry is checked in real time: a model that never replies is still awaited
/// shortly before a two second limit and reports a timeout once the limit passes.
#[tokio::test]
async fn sdv_completion_runtime_entry_honors_the_timeout() {
    let (upstream, _) = fake_model_server(None, true).await;
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    mount_runtime(&runtime.context(), upstream).await;
    let limit = Duration::from_secs(2);
    let completion = completion(&runtime.context(), limit, CallPurpose::Auxiliary).await;
    let task = tokio::spawn(async move { completion.complete_text("system", "user").await });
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
    let (upstream, calls) = fake_model_server(Some(Duration::from_secs(9)), false).await;
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    mount_runtime(&runtime.context(), upstream).await;

    let classifier = completion(
        &runtime.context(),
        EXPLAIN_TIMEOUT,
        CallPurpose::AutoClassifier,
    )
    .await;
    assert!(classifier.complete_text("system", "user").await.is_err());

    let explanation = completion(&runtime.context(), EXPLAIN_TIMEOUT, CallPurpose::Auxiliary).await;
    assert_eq!(
        explanation.complete_text("system", "user").await,
        Ok(REPLY.to_owned())
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}
