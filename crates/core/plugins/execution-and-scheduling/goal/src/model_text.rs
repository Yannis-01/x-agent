//! 调用模型服务得到一段文本，供 goal 的评估器和暂停验证器使用。
//!
//! 接口与 permission 插件里 auto 分类器用的同名接口保持一致，goal 不能依赖那个插件，所以在这里
//! 另写一份。与它的差别（设计 7.1.2 节）：
//!
//! | 环节 | 本模块的做法 |
//! |---|---|
//! | 调用用途 | 缺省是 [`CallPurpose::Auxiliary`]。`AutoClassifier` 的调用被限制在 8 秒内 |
//! | 取消信号 | 由调用方传入。用户在评估期间按中断时，评估器据此提前结束 |
//! | 等待上限 | 缺省 60 秒，超时后取消这次调用 |
//! | 调用上下文的来源标识 | `goal.model` |
//! | 输入长度 | 不截断 |
//!
//! 与 permission 的版本另有一处不同：模型角色不是适配器的构造参数，而是每次调用的参数
//! （[`CompleteModelText::complete_text`]）。goal 的评估器和暂停验证器使用的角色由装配方给出，角色
//! 作为调用参数就没有“调用时漏掉”的可能。
//!
//! 日志和错误里只有调用的结果类别和出错的阶段，不含提示词、证据和模型的回复。

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cordis_plugin_sdk::Context;
use core_contracts::{CallContext, CancellationToken, ModelRole};
use futures_util::StreamExt;
use model_access_contracts::{
    LlmRuntimeService, ModelSelectionBackend, ModelSelectionError,
    inference::{
        AdapterCall, AdapterMessage, CallPurpose, Chunk, ContentBlock, CoreError, MessageContent,
        ModelTargetOptions, PrepareCallOptions, Role, SystemBlock,
    },
};
use model_selection_contracts::services::ModelSelector;

/// 文本生成结果；失败时只有出错的类别，没有模型原文。
pub type ModelTextFuture<'a> =
    Pin<Box<dyn Future<Output = Result<String, ModelTextError>> + Send + 'a>>;

/// 模型服务在哪个阶段不可用。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ModelTextStage {
    /// 找不到模型服务。
    Lookup,
    /// 路由绑定失败。
    Bind,
    /// 请求准备失败。
    Prepare,
    /// 按角色查询模型失败。
    Role,
}

/// 生成文本失败的原因类别。不包含提示词、入参、响应或本机路径。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ModelTextError {
    /// 模型服务在指定的阶段不可用。
    Unavailable {
        /// 不可用的阶段。
        stage: ModelTextStage,
    },
    /// 模型调用返回错误。
    Failed,
    /// 模型调用超过了等待上限。
    Timeout,
    /// 模型没有返回文本。
    EmptyResponse,
    /// 调用方在模型返回之前取消了这次调用。
    Cancelled,
}

impl ModelTextError {
    pub(super) fn diagnostic_type(&self) -> &'static str {
        match self {
            Self::Unavailable { stage } => match stage {
                ModelTextStage::Lookup => "lookup_unavailable",
                ModelTextStage::Bind => "bind_unavailable",
                ModelTextStage::Prepare => "prepare_unavailable",
                ModelTextStage::Role => "role_unavailable",
            },
            Self::Failed => "failed",
            Self::Timeout => "timeout",
            Self::EmptyResponse => "empty_response",
            Self::Cancelled => "cancelled",
        }
    }
}

impl std::fmt::Display for ModelTextError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            Self::Unavailable { stage } => match stage {
                ModelTextStage::Lookup => "model service unavailable at lookup",
                ModelTextStage::Bind => "model service unavailable at bind",
                ModelTextStage::Prepare => "model service unavailable at prepare",
                ModelTextStage::Role => "model service unavailable at role",
            },
            Self::Failed => "model call failed",
            Self::Timeout => "model call timed out",
            Self::EmptyResponse => "model returned no text",
            Self::Cancelled => "model call was cancelled",
        };
        f.write_str(text)
    }
}

impl std::error::Error for ModelTextError {}

/// 传入一段系统提示和一段用户内容，返回模型生成的文本。
pub trait CompleteModelText: Send + Sync {
    /// 生成一段文本。
    ///
    /// `role` 是这次调用使用的模型角色：实现按它向模型选择服务查询要用的模型。角色由调用方每次
    /// 给出，不放在实现的构造参数里，调用方因此无法漏掉它。
    /// `session` 用来确定模型角色查询的范围。模型不可用、调用失败、超时、返回的内容不是文本，
    /// 或 `cancel` 在模型返回之前被取消时，返回错误。
    fn complete_text<'a>(
        &'a self,
        role: ModelRole,
        session: Option<&'a str>,
        system: &'a str,
        user: &'a str,
        cancel: CancellationToken,
    ) -> ModelTextFuture<'a>;
}

/// 把任意实现包装成共享的对象。
pub fn share(completion: impl CompleteModelText + 'static) -> Arc<dyn CompleteModelText> {
    Arc::new(completion)
}

/// 单次调用的缺省等待上限（设计 7.1.2 节、Q-06）。
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

/// 调用上下文的来源标识。
const SOURCE: &str = "goal.model";

/// goal 模型调用的日志 target。
const LOG_TARGET: &str = "codeagent_execution_goal";

/// 模型角色的固定类别名，用于日志，不记录提示词或响应。
fn model_role_name(role: ModelRole) -> &'static str {
    match role {
        ModelRole::Main => "main",
        ModelRole::Small => "small",
        ModelRole::Deep => "deep",
        ModelRole::Vl => "vl",
        ModelRole::Classifier => "classifier",
    }
}

/// 通过模型服务生成文本：系统提示加用户内容，不带工具，收集回复里的文本。
///
/// 每次调用要用的模型角色由调用方在 [`CompleteModelText::complete_text`] 里给出。
#[derive(Clone)]
pub struct ModelServiceTextCompletion {
    context: Context,
    /// 装配时钉住的模型选择服务。缺席时按角色阶段不可用报告。
    selector: Option<Arc<ModelSelector>>,
    /// 单次调用的最长等待时间。
    timeout: Duration,
    /// 调用用途：模型运行时据此选择截止时间策略。
    purpose: CallPurpose,
}

impl ModelServiceTextCompletion {
    /// 使用插件所在的上下文创建。每次调用时再查找模型模块的服务。
    ///
    /// 缺省的调用用途是 [`CallPurpose::Auxiliary`]，缺省的等待上限是 [`DEFAULT_TIMEOUT`]。
    pub fn new(context: Context) -> Self {
        Self {
            context,
            selector: None,
            timeout: DEFAULT_TIMEOUT,
            purpose: CallPurpose::Auxiliary,
        }
    }

    /// 设置装配时解析出的模型选择服务。
    ///
    /// 目标评估器会活过插件装配期，不能按调用边界持有 `ServiceRef`；这里钉住服务实例。
    pub fn with_selector(mut self, selector: Option<Arc<ModelSelector>>) -> Self {
        self.selector = selector;
        self
    }

    /// 设置单次调用的最长等待时间。
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// 设置调用用途。
    pub fn with_purpose(mut self, purpose: CallPurpose) -> Self {
        self.purpose = purpose;
        self
    }

    fn call_context(&self) -> CallContext {
        // 评估是旁路调用，不属于某一次模型请求或某一条调用链：请求标识和调用链标识各用一个新
        // 生成的值，调用方用固定的来源标识。不带会话、工作区和轮次：模型模块据此使用配置里的
        // 默认模型，本次调用使用哪个模型由调用方给定的角色查询决定。
        CallContext::new(
            core_contracts::RequestId::new(uuid::Uuid::new_v4().to_string()),
            core_contracts::TraceId::new(uuid::Uuid::new_v4().to_string()),
            Instant::now() + self.timeout,
            SOURCE.into(),
        )
    }
}

/// 按角色查询本次调用要用的模型；查询结果原样使用，调用方不做回退。
async fn resolve_target(
    selector: &Arc<ModelSelector>,
    role: ModelRole,
    session: Option<&str>,
) -> Result<ModelTargetOptions, ModelTextError> {
    let role_unavailable = || ModelTextError::Unavailable {
        stage: ModelTextStage::Role,
    };
    let session = session.map(str::to_owned);
    let resolve = |session: Option<String>| {
        let session = session;
        async move { selector.resolve_role(role, session.as_deref(), None) }
    };
    let model = match resolve(session.clone()).await {
        Err(ModelSelectionError::SessionNotFound) => {
            agent_telemetry::event!(
                Debug,
                "goal model role session not found; retrying without session",
            );
            tracing::debug!(
                target: LOG_TARGET,
                role = model_role_name(role),
                "goal model role session not found; retrying without session"
            );
            resolve(None).await
        }
        other => other,
    };
    let model = match model {
        Ok(model) => model,
        Err(error) => {
            agent_telemetry::event!(Warn, "goal model role resolution failed");
            tracing::warn!(
                target: LOG_TARGET,
                role = model_role_name(role),
                "error.type" = match error {
                    ModelSelectionError::SessionNotFound => "session_not_found",
                    ModelSelectionError::ModelUnavailable => "model_unavailable",
                    ModelSelectionError::Conflict => "conflict",
                    ModelSelectionError::RecoveryRequired => "recovery_required",
                    ModelSelectionError::Unavailable => "unavailable",
                },
                "goal model role resolution failed"
            );
            return Err(role_unavailable());
        }
    };
    Ok(ModelTargetOptions {
        route: model.provider_id.clone(),
        model_id: Some(model.model_id),
    })
}

/// 不透传提供方设置的不可用原因码。
fn model_error_type(error: CoreError) -> &'static str {
    match error {
        CoreError::Unavailable { .. } => "unavailable",
        CoreError::InvalidConfig => "invalid_config",
        CoreError::DuplicateRoute => "duplicate_route",
        CoreError::Cancelled => "cancelled",
        CoreError::Timeout => "timeout",
        CoreError::PermissionDenied => "permission_denied",
        _ => "unknown",
    }
}

/// 通过对话运行时服务生成文本：系统提示、用户内容，不带工具，收集回复里的文本。
async fn complete_with_runtime(
    runtime: &LlmRuntimeService,
    call: CallContext,
    system: &str,
    user: &str,
    purpose: CallPurpose,
    signal: CancellationToken,
    target: ModelTargetOptions,
) -> Result<String, ModelTextError> {
    let api = runtime.bind(call, None).map_err(|error| {
        agent_telemetry::event!(Warn, "goal model runtime bind failed");
        tracing::warn!(
            target: LOG_TARGET,
            { "error.type" = model_error_type(error) },
            "goal model runtime bind failed"
        );
        ModelTextError::Unavailable {
            stage: ModelTextStage::Bind,
        }
    })?;
    let prepared = api
        .prepare_call(
            Some(PrepareCallOptions {
                target: Some(target),
                controls: None,
            }),
            None,
        )
        .await
        .map_err(|error| {
            agent_telemetry::event!(Warn, "goal model call preparation failed");
            tracing::warn!(
                target: LOG_TARGET,
                { "error.type" = model_error_type(error) },
                "goal model call preparation failed"
            );
            ModelTextError::Unavailable {
                stage: ModelTextStage::Prepare,
            }
        })?;
    let request = AdapterCall {
        messages: vec![AdapterMessage {
            role: Role::User,
            content: MessageContent::Text(user.to_owned()),
        }],
        system: vec![SystemBlock {
            text: system.to_owned(),
            cache_control: None,
        }],
        tools: Vec::new(),
        metadata: Default::default(),
        purpose,
        budget: None,
        task_budget: None,
        signal,
    };
    let mut chunks = prepared.stream(request);
    // 回复文本可能以增量或完整内容块的形式到达；终态里的内容块优先，没有时再用增量。
    let mut deltas = String::new();
    let mut completed = None;
    while let Some(chunk) = chunks.next().await {
        match chunk {
            Chunk::TextDelta { text, .. } => deltas.push_str(&text),
            Chunk::BlockCompleted {
                block: ContentBlock::Text { text, .. },
                ..
            } => completed.get_or_insert_with(String::new).push_str(&text),
            Chunk::Finish(Err(failure)) => {
                agent_telemetry::event!(Warn, "goal model stream failed");
                tracing::warn!(
                    target: LOG_TARGET,
                    error_category = ?failure.category,
                    "goal model stream failed"
                );
                return Err(call_failure(failure.category));
            }
            Chunk::Finish(Ok(reply)) => {
                let mut text = String::new();
                for block in reply.content {
                    if let ContentBlock::Text { text: part, .. } = block {
                        text.push_str(&part);
                    }
                }
                completed = Some(text);
            }
            _ => {}
        }
    }
    let text = completed.unwrap_or_default();
    let text = if text.trim().is_empty() { deltas } else { text };
    if text.trim().is_empty() {
        return Err(ModelTextError::EmptyResponse);
    }
    Ok(text)
}

/// `call_async` 在调用开始之前返回的错误：模型服务虽然登记在总线上，这次调用却没有被接受。
/// 原因细节留在进程内，这里只按查找阶段不可用归类。
fn lookup_unavailable() -> Result<String, ModelTextError> {
    agent_telemetry::event!(Warn, "goal model runtime call was rejected");
    tracing::warn!(
        target: LOG_TARGET,
        { "error.type" = "service_call_failed" },
        "goal model runtime call was rejected"
    );
    Err(ModelTextError::Unavailable {
        stage: ModelTextStage::Lookup,
    })
}

/// 模型调用失败时按类别区分超时和其他失败，不保留失败原文。
fn call_failure(category: core_contracts::ErrorCategory) -> ModelTextError {
    if category == core_contracts::ErrorCategory::Timeout {
        ModelTextError::Timeout
    } else {
        ModelTextError::Failed
    }
}

impl CompleteModelText for ModelServiceTextCompletion {
    fn complete_text<'a>(
        &'a self,
        role: ModelRole,
        session: Option<&'a str>,
        system: &'a str,
        user: &'a str,
        cancel: CancellationToken,
    ) -> ModelTextFuture<'a> {
        Box::pin(async move {
            let runtime = self.context.get::<LlmRuntimeService>().map_err(|_| {
                ModelTextError::Unavailable {
                    stage: ModelTextStage::Lookup,
                }
            })?;
            let selector = self
                .selector
                .as_ref()
                .ok_or_else(|| ModelTextError::Unavailable {
                    stage: ModelTextStage::Role,
                })?;
            let target = resolve_target(selector, role, session).await?;
            let call = self.call_context();
            let (system, user) = (system.to_owned(), user.to_owned());
            let purpose = self.purpose;
            // 传给模型层的取消信号由这里取消：等待超时，或调用方的取消信号先触发。
            let signal = CancellationToken::new();
            let model_signal = signal.clone();
            let model_call = runtime.call_async(move |runtime, _| async move {
                complete_with_runtime(
                    &runtime,
                    call,
                    &system,
                    &user,
                    purpose,
                    model_signal,
                    target,
                )
                .await
            });
            tokio::pin!(model_call);
            // 调用方取消、等待超时、模型调用自己有了结果：三者里谁先到。前两个分支都不带结果，
            // 是哪一个是下面按取消信号判断的，所以不要求轮询顺序。
            let first = tokio::select! {
                _ = cancel.cancelled() => None,
                _ = tokio::time::sleep(self.timeout) => None,
                // `call_async` 自己返回的错误发生在调用开始之前（例如运行时不接受这次的调用
                // 上下文），按查找阶段不可用归类；调用开始之后的错误已经由
                // `complete_with_runtime` 按阶段分类。
                result = &mut model_call => Some(result.unwrap_or_else(|_| lookup_unavailable())),
            };
            if let Some(result) = first {
                return result;
            }
            // 不再等模型的回复，但这次调用要在返回之前结束：取消传给模型层的信号，再等运行时
            // 把它收尾。不取消信号的话，运行时要到自己的截止时间才结束这次调用，那可能是很久
            // 之后。运行时看到信号后很快以“已取消”结束。
            //
            // 取消信号让运行时结束这次调用，但不会让它关闭已经发往上游的请求：那要等运行时的
            // 截止时间（见 `call_context`）。所以等待上限不能设得很长，否则被取消的调用会在上游
            // 继续占用到截止时间。
            signal.cancel();
            let _ = model_call.await;
            // 取消信号已经触发时一律按“已取消”报告：用户按了中断，不是等待超时。
            Err(if cancel.is_cancelled() {
                ModelTextError::Cancelled
            } else {
                ModelTextError::Timeout
            })
        })
    }
}
