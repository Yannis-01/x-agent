//! goal 的模型文本适配器在真实调用链上的测试：`ModelServiceTextCompletion` 经真实的对话运行时
//! 和回环的模型上游完成一次调用。
//!
//! 写法照 permission 插件的 `tests/permission_model_completion.rs`：装配真实的
//! `LlmRuntimePlugin` 和 `LoopbackModelProvider`，在一个回环的 TCP 端口上回一段预设的响应。

use agent_runtime_contracts::TurnAdmissionScope;
use codeagent_plugin_cac_llm::{
    CatalogConfig, CatalogPlugin, LlmRuntimePlugin, ProviderRegistration,
};
use codeagent_plugin_execution_plans::goal::evaluation::{GoalEvaluator, ModelGoalEvaluator};
use codeagent_plugin_execution_plans::goal::model_text::{
    CompleteModelText, DEFAULT_TIMEOUT, ModelServiceTextCompletion, ModelTextError, ModelTextStage,
};
use codeagent_plugin_model_providers::LoopbackModelProvider;
use cordis_plugin_sdk::{
    Context, InjectSpec, Plugin, PluginRunContext, PreparedPlugin, Runtime, sdk::FunctionPlugin,
};
use core_contracts::{CancellationToken, ModelRef, ModelRole};
use model_access_contracts::{ModelSelectionBackend, ModelSelectionError, SessionModelChoice};
use model_selection_contracts::services::ModelSelector;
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

const REPLY: &str = r#"{"verdict":"satisfied","reason":"ok"}"#;

/// 非主模型角色的测试素材。
const SMALL: &str = "model-small";
/// 主模型，goal 评估与暂停验证按它解析。
const DEFAULT_MODEL: &str = "model-a";

/// 按指定的等待上限创建适配器的插件；插件声明了模型运行时和模型选择服务的可选依赖。
///
/// 适配器没有“构造时设置角色”这回事：角色在每次调用时给出（见 [`CompleteModelText::complete_text`]）。
#[derive(Clone)]
struct Holder {
    slot: Arc<Mutex<Option<ModelServiceTextCompletion>>>,
    timeout: Option<Duration>,
}

impl Plugin for Holder {
    type Config = Self;
    type Input = Self;
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        "test-goal-text-completion-holder"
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
        let selector = ctx
            .get::<ModelSelector>()
            .ok()
            .map(|reference| Arc::clone(reference.trace(ctx.context().clone()).original()));
        let completion =
            ModelServiceTextCompletion::new(ctx.context().clone()).with_selector(selector);
        let completion = match config.timeout {
            Some(timeout) => completion.with_timeout(timeout),
            None => completion,
        };
        *config.slot.lock().unwrap() = Some(completion);
        Ok(())
    }
}

/// 创建适配器（`timeout` 为空时用缺省的等待上限），并等待插件就绪。
async fn completion(root: &Context, timeout: Option<Duration>) -> ModelServiceTextCompletion {
    let slot = Arc::new(Mutex::new(None));
    let holder = Holder {
        slot: slot.clone(),
        timeout,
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

/// 评估器使用的适配器：缺省的等待上限。
async fn evaluator_completion(root: &Context) -> ModelServiceTextCompletion {
    completion(root, None).await
}

/// 按配置文件装配的方式挂载对话运行时：默认模型是 model-a，目录里另有 model-small。
async fn mount_runtime(root: &Context, upstream: SocketAddr) {
    let config = CatalogConfig {
        default: ModelRef {
            provider_id: Some("first".into()),
            model_id: DEFAULT_MODEL.into(),
        },
        providers: [ProviderRegistration {
            id: "first".into(),
            name: "first".into(),
            models: [
                (
                    DEFAULT_MODEL.into(),
                    LoopbackModelProvider::new(upstream, DEFAULT_MODEL, None).unwrap(),
                ),
                (
                    SMALL.into(),
                    LoopbackModelProvider::new(upstream, SMALL, None).unwrap(),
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

/// 回环模型上游的观察点：监听地址、收到的请求体，以及挂起的连接被对端关闭的次数。
#[derive(Clone, Default)]
struct Upstream {
    address: Option<SocketAddr>,
    bodies: Arc<Mutex<Vec<String>>>,
    closed_by_peer: Arc<AtomicUsize>,
    /// 每有一条挂起的连接被对端关闭，就通知一次。
    peer_closed: Arc<tokio::sync::Notify>,
}

impl Upstream {
    /// 监听地址。
    fn address(&self) -> SocketAddr {
        self.address.expect("the upstream is listening")
    }

    /// 收到的请求体。
    fn requests(&self) -> Vec<String> {
        self.bodies.lock().unwrap().clone()
    }

    /// 等到挂起的连接被对端关闭至少 `count` 次。
    async fn wait_for_peer_closes(&self, count: usize) {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if self.closed_by_peer.load(Ordering::SeqCst) >= count {
                    return;
                }
                self.peer_closed.notified().await;
            }
        })
        .await
        .expect("the runtime closes the model connection it no longer waits for");
    }
}

/// 可控的模型上游：读完请求后延迟回复 [`REPLY`]，或者保持连接但不回复。
///
/// `delay` 为空时立即回复；`hang` 为真时不回复。
async fn fake_model_server(delay: Option<Duration>, hang: bool) -> Upstream {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = Upstream {
        address: Some(listener.local_addr().unwrap()),
        ..Upstream::default()
    };
    let observed = upstream.clone();
    tokio::spawn(async move {
        loop {
            let Ok(Ok((mut stream, _))) =
                tokio::time::timeout(Duration::from_secs(30), listener.accept()).await
            else {
                return;
            };
            let upstream = observed.clone();
            tokio::spawn(async move {
                serve(&mut stream, delay, hang, upstream).await;
            });
        }
    });
    upstream
}

/// 读完一个请求，记下请求体，然后回复 [`REPLY`]（`hang` 为真时不回复）。
///
/// 挂起期间继续读连接：读到 0 字节说明对端关闭了这条连接，记下来。运行时不再等待一次调用时
/// 会关闭它的连接，测试据此判断调用是否被取消。
async fn serve(stream: &mut TcpStream, delay: Option<Duration>, hang: bool, upstream: Upstream) {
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
    upstream
        .bodies
        .lock()
        .unwrap()
        .push(String::from_utf8_lossy(&raw).into_owned());
    if hang {
        let mut sink = [0u8; 64];
        // 挂起，直到对端关闭连接（读到 0 字节，或读出错）。
        if let Ok(0) | Err(_) = stream.read(&mut sink).await {
            upstream.closed_by_peer.fetch_add(1, Ordering::SeqCst);
            upstream.peer_closed.notify_one();
        }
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

/// 一次角色查询的记录：查的角色，和查询时带上的会话。
type RoleQuery = (ModelRole, Option<String>);

/// 记录角色查询参数并返回指定结果的模型选择服务替身。
#[derive(Clone)]
struct FakeSelection {
    model: ModelRef,
    queries: Arc<Mutex<Vec<RoleQuery>>>,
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
        _: &core_contracts::ModelRouteScope,
    ) -> Result<ModelRef, ModelSelectionError> {
        Ok(self.model.clone())
    }
}

fn selection(model: &str) -> FakeSelection {
    FakeSelection {
        model: ModelRef {
            provider_id: Some("first".into()),
            model_id: model.into(),
        },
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

/// 请求体里一个 JSON 字段的字符串取值。请求体是 HTTP 请求的原文，字段用固定写法查找。
fn field_in(request: &str, name: &str) -> Option<String> {
    request
        .match_indices(&format!("\"{name}\":"))
        .find_map(|(start, found)| {
            let rest = &request[start + found.len()..];
            let rest = rest.trim_start();
            let value = rest.strip_prefix('"')?;
            let end = value.find('"')?;
            Some(value[..end].to_owned())
        })
}

/// 没有模型运行时时，适配器报告查找阶段不可用。
#[tokio::test]
async fn without_the_model_runtime_the_lookup_stage_is_unavailable() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let completion = completion(&runtime.context(), None).await;
    assert_eq!(
        completion
            .complete_text(
                ModelRole::Main,
                Some("s"),
                "system",
                "user",
                CancellationToken::new()
            )
            .await,
        Err(ModelTextError::Unavailable {
            stage: ModelTextStage::Lookup,
        })
    );
}

/// 适配器按调用方给出的主模型角色调用。
#[tokio::test]
async fn the_adapter_calls_the_main_model_resolved_for_the_role() {
    let upstream = fake_model_server(None, false).await;
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    mount_runtime(&runtime.context(), upstream.address()).await;
    mount_selection(&runtime.context(), selection(DEFAULT_MODEL)).await;
    let completion = evaluator_completion(&runtime.context()).await;
    let text = completion
        .complete_text(
            ModelRole::Main,
            Some("s"),
            "system",
            "user",
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(text, REPLY);

    let request = upstream.requests().remove(0);
    assert_eq!(
        field_in(&request, "model").as_deref(),
        Some(DEFAULT_MODEL),
        "{request}"
    );
    assert!(
        !request.contains(SMALL),
        "the non-main model is not used: {request}"
    );
}

/// 评估器的调用不受 auto 分类器 8 秒截止时间的限制（设计 7.1.2 节）。
///
/// 调用用途不作为请求字段发给上游，它在模型运行时内部决定截止时间策略。所以在真实调用链上
/// 用行为区分：上游延迟 9 秒回复。用途是 `Auxiliary` 时调用成功；用途是 `AutoClassifier` 时，
/// 运行时把截止时间压到 8 秒，调用超时。两个适配器用同一个上游，第二个断言说明这个延迟确实
/// 能区分两种用途。
#[tokio::test]
async fn an_evaluation_call_is_not_cut_off_by_the_auto_classifier_deadline() {
    let upstream = fake_model_server(Some(Duration::from_secs(9)), false).await;
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    mount_runtime(&runtime.context(), upstream.address()).await;
    mount_selection(&runtime.context(), selection(DEFAULT_MODEL)).await;

    let evaluation = evaluator_completion(&runtime.context()).await;
    assert_eq!(
        evaluation
            .complete_text(
                ModelRole::Main,
                Some("s"),
                "system",
                "user",
                CancellationToken::new()
            )
            .await,
        Ok(REPLY.to_owned()),
        "the evaluation call outlasts the auto classifier deadline"
    );

    let classifier = completion(&runtime.context(), None)
        .await
        .with_purpose(model_access_contracts::inference::CallPurpose::AutoClassifier);
    assert!(
        classifier
            .complete_text(
                ModelRole::Main,
                Some("s"),
                "system",
                "user",
                CancellationToken::new()
            )
            .await
            .is_err(),
        "the same upstream is too slow for the auto classifier purpose"
    );
    assert_eq!(upstream.requests().len(), 2);
}

/// 上游一直不回复时，适配器在等待上限处返回超时。
#[tokio::test]
async fn a_call_that_exceeds_the_limit_times_out() {
    let upstream = fake_model_server(None, true).await;
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    mount_runtime(&runtime.context(), upstream.address()).await;
    mount_selection(&runtime.context(), selection(DEFAULT_MODEL)).await;
    let completion = completion(&runtime.context(), Some(Duration::from_millis(200))).await;
    let started = std::time::Instant::now();
    let error = completion
        .complete_text(
            ModelRole::Main,
            Some("s"),
            "system",
            "user",
            CancellationToken::new(),
        )
        .await
        .expect_err("a model that never replies times out");
    assert_eq!(error, ModelTextError::Timeout);
    assert!(
        started.elapsed() < DEFAULT_TIMEOUT,
        "the shortened limit applies"
    );
    assert_eq!(upstream.requests().len(), 1);
    // 等待上限到了之后，上游的连接被对端关闭：适配器把同一个上限写进了调用上下文的截止
    // 时间，运行时按它收尾，这次模型调用不会在上游继续等下去。调用方取消时不会这样（取消
    // 信号只让运行时结束调用），所以被取消的调用会在上游占用到截止时间。
    upstream.wait_for_peer_closes(1).await;
}

/// 调用方的取消信号先触发时，适配器返回“已取消”而不是超时：评估期间用户按了中断。
#[tokio::test]
async fn a_cancelled_call_stops_before_the_limit() {
    let upstream = fake_model_server(None, true).await;
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    mount_runtime(&runtime.context(), upstream.address()).await;
    mount_selection(&runtime.context(), selection(DEFAULT_MODEL)).await;
    let completion = completion(&runtime.context(), Some(Duration::from_secs(30))).await;
    let cancel = CancellationToken::new();
    let session = "s";
    let call = completion.complete_text(
        ModelRole::Main,
        Some(session),
        "system",
        "user",
        cancel.clone(),
    );
    let started = std::time::Instant::now();
    // 让调用先发到上游，再取消。
    tokio::task::yield_now().await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    cancel.cancel();
    assert_eq!(
        call.await.expect_err("a cancelled call fails"),
        ModelTextError::Cancelled
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "cancelling does not wait for the limit"
    );
}

/// 调用开始之前取消信号就已经触发时，不发模型请求。
#[tokio::test]
async fn a_call_cancelled_before_it_starts_never_reaches_the_model() {
    let upstream = fake_model_server(None, false).await;
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    mount_runtime(&runtime.context(), upstream.address()).await;
    mount_selection(&runtime.context(), selection(DEFAULT_MODEL)).await;
    let completion = evaluator_completion(&runtime.context()).await;
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert_eq!(
        completion
            .complete_text(ModelRole::Main, Some("s"), "system", "user", cancel)
            .await,
        Err(ModelTextError::Cancelled)
    );
    assert!(upstream.requests().is_empty());
}

/// 没有配置模型选择服务，或角色查询失败时，适配器报告角色阶段不可用，不发模型请求。
#[tokio::test]
async fn an_unresolvable_role_reports_the_role_stage() {
    let upstream = fake_model_server(None, false).await;
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    mount_runtime(&runtime.context(), upstream.address()).await;
    let completion = evaluator_completion(&runtime.context()).await;
    assert_eq!(
        completion
            .complete_text(
                ModelRole::Main,
                Some("s"),
                "system",
                "user",
                CancellationToken::new()
            )
            .await,
        Err(ModelTextError::Unavailable {
            stage: ModelTextStage::Role,
        })
    );
    assert!(upstream.requests().is_empty());
}

/// 适配器把调用方的会话原样交给角色查询。
#[tokio::test]
async fn the_callers_session_is_passed_to_the_role_query() {
    let upstream = fake_model_server(None, false).await;
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    mount_runtime(&runtime.context(), upstream.address()).await;
    let selector = selection(DEFAULT_MODEL);
    mount_selection(&runtime.context(), selector.clone()).await;
    let completion = evaluator_completion(&runtime.context()).await;
    completion
        .complete_text(
            ModelRole::Main,
            Some("s1"),
            "system",
            "user",
            CancellationToken::new(),
        )
        .await
        .unwrap();
    completion
        .complete_text(
            ModelRole::Main,
            None,
            "system",
            "user",
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        *selector.queries.lock().unwrap(),
        vec![
            (ModelRole::Main, Some("s1".to_owned())),
            (ModelRole::Main, None)
        ]
    );
}

/// 按配置文件装配的方式挂好模型运行时和模型选择服务，再构造评估器。
///
/// 模型适配器只由上下文构造。角色是调用模型时的参数，只有评估器处在调用它的位置上：评估用哪个
/// 模型完全由评估器决定。返回的模型选择替身记录每一次角色查询，测试据此判断评估器有没有查询、
/// 查的是哪个角色。
async fn evaluator_without_an_adapter_role(root: &Context) -> (ModelGoalEvaluator, FakeSelection) {
    let upstream = fake_model_server(None, false).await;
    mount_runtime(root, upstream.address()).await;
    let selector = selection(DEFAULT_MODEL);
    mount_selection(root, selector.clone()).await;
    let completion = completion(root, None).await;
    (
        ModelGoalEvaluator::new(Arc::new(completion), ModelRole::Main),
        selector,
    )
}

#[tokio::test]
async fn the_evaluator_resolves_the_main_model_role_on_its_own() {
    // 角色是评估器的必填构造参数，并由评估器在每次调用模型时带上。当前生产装配使用主模型。
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (evaluator, selector) = evaluator_without_an_adapter_role(&runtime.context()).await;
    evaluator
        .evaluate(
            &"s".into(),
            "迁移到 Y",
            "[user]\n请迁移",
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        selector.queries.lock().unwrap().as_slice(),
        [(ModelRole::Main, Some("s".to_owned()))],
        "the evaluation asks the model selection service for the main model role"
    );
}

#[tokio::test]
async fn the_pause_validator_resolves_the_main_model_role_on_its_own() {
    // 暂停验证与评估走同一条路：生产装配同样使用主模型。
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (evaluator, selector) = evaluator_without_an_adapter_role(&runtime.context()).await;
    evaluator
        .validate_pause(
            &"s".into(),
            "迁移到 Y",
            "[user]\n请迁移",
            "需要凭据",
            false,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        selector.queries.lock().unwrap().as_slice(),
        [(ModelRole::Main, Some("s".to_owned()))],
        "the pause validation asks the model selection service for the main model role"
    );
}
