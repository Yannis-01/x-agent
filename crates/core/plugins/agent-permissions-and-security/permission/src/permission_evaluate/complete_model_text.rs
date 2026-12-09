//! 调用模型服务得到一段文本，供 auto 模式的分类器和审批风险解释共用。
use crate::contracts::permission::PermissionError;
use agent_runtime_contracts::TurnAdmissionScope;
use cordis_plugin_sdk::Context;
use core_contracts::{CallContext, ModelRef, ModelRole};
use futures_util::StreamExt;
use model_access_contracts::{
    LlmRuntimeService, ModelSelectionBackend, ModelSelectionError,
    inference::{
        AdapterCall, AdapterMessage, CallPurpose, Chunk, ContentBlock, MessageContent,
        ModelTargetOptions, PrepareCallOptions, Role, SystemBlock,
    },
};
use std::sync::Arc;
use std::time::{Duration, Instant};
use std::{future::Future, pin::Pin};

/// 文本生成结果；失败时只携带阶段类别，不携带模型原文。
pub type ModelTextFuture<'a> =
    Pin<Box<dyn Future<Output = Result<String, ModelTextError>> + Send + 'a>>;

/// 模型服务在哪个阶段不可用。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ModelTextStage {
    /// 服务查找失败。
    Lookup,
    /// 路由绑定失败。
    Bind,
    /// 请求准备失败。
    Prepare,
    /// 模型角色查询失败。
    Role,
}

/// 生成文本失败的原因类别；不包含提示词、入参、响应或路径。
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ModelTextError {
    /// 模型服务在指定阶段不可用。
    #[error("model service unavailable at {stage:?}")]
    Unavailable {
        /// 不可用的阶段。
        stage: ModelTextStage,
    },
    /// 模型调用返回错误。
    #[error("model call failed")]
    Failed,
    /// 模型调用超过等待上限。
    #[error("model call timed out")]
    Timeout,
    /// 模型没有返回文本。
    #[error("model returned no text")]
    EmptyResponse,
}

impl From<ModelTextError> for PermissionError {
    fn from(error: ModelTextError) -> Self {
        PermissionError::StoreFailure(error.to_string())
    }
}

/// 传入一段系统提示和一段用户内容，返回模型生成的文本。
pub trait CompleteModelText: Send + Sync {
    /// 生成一段文本；`session` 用来确定模型角色查询的范围。模型不可用、调用失败、超时或返回的内容不是文本时返回错误。
    fn complete_text<'a>(
        &'a self,
        session: Option<&'a str>,
        system: &'a str,
        user: &'a str,
    ) -> ModelTextFuture<'a>;
}

/// 通过模型模块生成文本。
///
/// 通过 `LlmRuntimeService` 调用配置中的默认模型。
#[derive(Clone)]
pub struct ModelServiceTextCompletion {
    context: Context,
    // 单次调用的最长等待时间。
    timeout: Duration,
    // 调用用途：模型运行时据此选择截止时间策略。
    purpose: CallPurpose,
    // 按这个角色向模型选择服务查询本次调用的模型；为空时使用作用域的默认模型。
    role: Option<ModelRole>,
}

impl ModelServiceTextCompletion {
    /// 使用插件所在的上下文创建；每次调用时再查找模型模块的服务。缺省按 auto 分类调用处理。
    pub fn new(context: Context) -> Self {
        Self {
            context,
            timeout: Duration::from_secs(60),
            purpose: CallPurpose::AutoClassifier,
            role: None,
        }
    }

    /// 设置单次调用的最长等待时间。
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// 设置调用用途；风险解释使用辅助调用，避免沿用分类器的短截止时间。
    pub fn with_purpose(mut self, purpose: CallPurpose) -> Self {
        self.purpose = purpose;
        self
    }

    /// 每次调用前按角色向模型选择服务查询模型；回退由模型选择服务负责。
    pub fn with_role(mut self, role: ModelRole) -> Self {
        self.role = Some(role);
        self
    }

    fn call_context(&self) -> CallContext {
        // TODO(调用上下文)：请求 ID、调用链 ID 和主体目前使用固定值，待确认权限模块应如何标记这类调用。
        // 不带会话、工作区和轮次：模型模块据此使用配置里的默认模型。
        CallContext::new(
            "permission.model".into(),
            "permission.model".into(),
            Instant::now() + self.timeout,
            "permission".into(),
        )
    }
}

/// 通过对话运行时服务生成文本：系统提示、用户内容，不带工具，收集回复里的文本。
async fn complete_with_runtime(
    runtime: &LlmRuntimeService,
    call: CallContext,
    system: &str,
    user: &str,
    purpose: CallPurpose,
    signal: core_contracts::CancellationToken,
    target: Option<ModelTargetOptions>,
) -> Result<String, ModelTextError> {
    let api = runtime
        .bind(call, None)
        .map_err(|_| ModelTextError::Unavailable {
            stage: ModelTextStage::Bind,
        })?;
    let prepared = api
        .prepare_call(
            Some(PrepareCallOptions {
                target,
                controls: None,
            }),
            None,
        )
        .await
        .map_err(|_| ModelTextError::Unavailable {
            stage: ModelTextStage::Prepare,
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
            Chunk::Finish(Err(failure)) => return Err(call_failure(failure.category)),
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
        session: Option<&'a str>,
        system: &'a str,
        user: &'a str,
    ) -> ModelTextFuture<'a> {
        Box::pin(async move {
            let runtime = self.context.get::<LlmRuntimeService>().map_err(|_| {
                ModelTextError::Unavailable {
                    stage: ModelTextStage::Lookup,
                }
            })?;
            let role_unavailable = || ModelTextError::Unavailable {
                stage: ModelTextStage::Role,
            };
            // 按角色查询本次要用的模型；查询结果原样使用，调用方不做回退。
            let target = match self.role {
                None => None,
                Some(role) => {
                    let selector = self
                        .context
                        .get::<model_selection_contracts::services::ModelSelector>()
                        .map_err(|_| role_unavailable())?;
                    let session = session.map(str::to_owned);
                    let resolve = |session: Option<String>| {
                        selector.call_async(move |selector, _| async move {
                            selector
                                .resolve_role(
                                    role,
                                    session.as_deref(),
                                    Some(TurnAdmissionScope::Launcher),
                                )
                                .map_err(|error| error)
                        })
                    };
                    let resolved = resolve(session.clone()).await;
                    // 会话不被模型侧识别时，这个会话只是无法用来优先接入方；不带会话再查询一次，
                    // 用哪个模型仍由模型侧决定。
                    let resolved = match resolved {
                        Ok(Err(ModelSelectionError::SessionNotFound)) => resolve(None).await,
                        other => other,
                    };
                    let model: ModelRef = resolved
                        .map_err(|_| role_unavailable())?
                        .map_err(|_| role_unavailable())?;
                    Some(ModelTargetOptions {
                        route: model.provider_id.clone(),
                        model_id: Some(model.model_id),
                    })
                }
            };
            let call = self.call_context();
            let (system, user) = (system.to_owned(), user.to_owned());
            let signal = core_contracts::CancellationToken::new();
            let cancel = signal.clone();
            let purpose = self.purpose;
            // 等待上限对本次调用生效；超时后取消本次运行时调用。
            match tokio::time::timeout(
                self.timeout,
                runtime.call_async(move |runtime, _| async move {
                    complete_with_runtime(&runtime, call, &system, &user, purpose, signal, target)
                        .await
                }),
            )
            .await
            {
                Ok(result) => result.map_err(|_| ModelTextError::Unavailable {
                    stage: ModelTextStage::Lookup,
                })?,
                Err(_) => {
                    cancel.cancel();
                    Err(ModelTextError::Timeout)
                }
            }
        })
    }
}

/// 把任意实现包装成共享的对象。
pub fn share(completion: impl CompleteModelText + 'static) -> Arc<dyn CompleteModelText> {
    Arc::new(completion)
}
