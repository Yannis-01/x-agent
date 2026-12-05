//! 调用模型服务得到一段文本，供 auto 模式的分类器和审批风险解释共用。
use crate::contracts::permission::{PermissionError, PermissionFuture};
use cordis_plugin_sdk::Context;
use core_contracts::{
    CallContext, KernelMessage, KernelModelProvider, KernelModelRequest, ModelAction,
};
use futures_util::StreamExt;
use model_access_contracts::{
    LlmRuntimeService,
    inference::{
        AdapterCall, AdapterMessage, CallPurpose, Chunk, ContentBlock, MessageContent, Role,
        SystemBlock,
    },
    services::ModelProviderService,
};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// 传入一段系统提示和一段用户内容，返回模型生成的文本。
pub trait CompleteModelText: Send + Sync {
    /// 生成一段文本；模型不可用或返回的内容不是文本时返回错误。
    fn complete_text<'a>(&'a self, system: &'a str, user: &'a str) -> PermissionFuture<'a, String>;
}

/// 通过模型模块生成文本。
///
/// 优先使用对话运行时服务 `LlmRuntimeService`：按配置文件装配模型时模型模块发布的是它，
/// 不指定模型时它使用配置里的默认模型。没有它时（例如以 Worker Provider 方式启动）
/// 再使用模型服务槽 `ModelProviderService`。
pub struct ModelServiceTextCompletion {
    context: Context,
    // 单次调用的最长等待时间。
    timeout: Duration,
}

impl ModelServiceTextCompletion {
    /// 使用插件所在的上下文创建；每次调用时再查找模型模块的服务。
    pub fn new(context: Context) -> Self {
        Self {
            context,
            timeout: Duration::from_secs(60),
        }
    }

    /// 设置单次调用的最长等待时间。
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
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

fn unavailable() -> PermissionError {
    PermissionError::StoreFailure("model service is unavailable".into())
}

fn model_error(error: impl std::fmt::Debug) -> PermissionError {
    PermissionError::StoreFailure(format!("{error:?}"))
}

/// 通过对话运行时服务生成文本：系统提示、用户内容，不带工具，收集回复里的文本。
async fn complete_with_runtime(
    runtime: &LlmRuntimeService,
    call: CallContext,
    system: &str,
    user: &str,
) -> Result<String, PermissionError> {
    let api = runtime.bind(call, None).map_err(model_error)?;
    let prepared = api.prepare_call(None, None).await.map_err(model_error)?;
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
        params: Default::default(),
        metadata: Default::default(),
        purpose: CallPurpose::AutoClassifier,
        budget: None,
        task_budget: None,
        signal: core_contracts::CancellationToken::new(),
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
            Chunk::Finish(Err(failure)) => return Err(model_error(failure)),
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
        return Err(PermissionError::StoreFailure(
            "model returned no text".into(),
        ));
    }
    Ok(text)
}

/// 通过模型服务槽生成文本。
async fn complete_with_provider(
    provider: &ModelProviderService,
    call: CallContext,
    system: &str,
    user: &str,
) -> Result<String, PermissionError> {
    let messages = [
        KernelMessage::System(system.to_owned()),
        KernelMessage::User(user.to_owned()),
    ];
    let reply = provider
        .complete(
            KernelModelRequest {
                messages: &messages,
                remaining_tokens: 2_000,
                remaining_cost_micros: 1_000_000,
            },
            call,
        )
        .await
        .map_err(model_error)?;
    match reply.action {
        ModelAction::Final(text) => Ok(text),
        _ => Err(PermissionError::StoreFailure(
            "model returned no text".into(),
        )),
    }
}

impl CompleteModelText for ModelServiceTextCompletion {
    fn complete_text<'a>(&'a self, system: &'a str, user: &'a str) -> PermissionFuture<'a, String> {
        Box::pin(async move {
            let timeout = self.timeout;
            let call = self.call_context();
            let (system, user) = (system.to_owned(), user.to_owned());
            if let Ok(runtime) = self.context.get::<LlmRuntimeService>() {
                let text = tokio::time::timeout(
                    timeout,
                    runtime.call_async(move |runtime, _| async move {
                        complete_with_runtime(&runtime, call, &system, &user).await
                    }),
                )
                .await
                .map_err(|_| {
                    PermissionError::StoreFailure("model service did not reply in time".into())
                })?
                .map_err(|_| unavailable())??;
                return Ok(text);
            }
            let provider = self
                .context
                .get::<ModelProviderService>()
                .map_err(|_| unavailable())?;
            provider
                .call_async(move |provider, _| async move {
                    complete_with_provider(&provider, call, &system, &user).await
                })
                .await
                .map_err(|_| unavailable())?
        })
    }
}

/// 把任意实现包装成共享的对象。
pub fn share(completion: impl CompleteModelText + 'static) -> Arc<dyn CompleteModelText> {
    Arc::new(completion)
}
