//! 调用模型服务得到一段文本，供 auto 模式的分类器和审批风险解释共用。
use cordis_plugin_sdk::Context;
use core_contracts::{
    CallContext, KernelMessage, KernelModelProvider, KernelModelRequest, ModelAction,
};
use model_access_contracts::services::ModelProviderService;
use permission_approval_contracts::permission::{PermissionError, PermissionFuture};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// 传入一段系统提示和一段用户内容，返回模型生成的文本。
pub trait CompleteModelText: Send + Sync {
    /// 生成一段文本；模型不可用或返回的内容不是文本时返回错误。
    fn complete_text<'a>(&'a self, system: &'a str, user: &'a str) -> PermissionFuture<'a, String>;
}

/// 通过模型服务（ModelProviderService）生成文本。
pub struct ModelServiceTextCompletion {
    context: Context,
    // 单次调用的最长等待时间。
    timeout: Duration,
}

impl ModelServiceTextCompletion {
    /// 使用插件所在的上下文创建；每次调用时再查找模型服务。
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
}

fn unavailable() -> PermissionError {
    PermissionError::StoreFailure("model service is unavailable".into())
}

impl CompleteModelText for ModelServiceTextCompletion {
    fn complete_text<'a>(&'a self, system: &'a str, user: &'a str) -> PermissionFuture<'a, String> {
        Box::pin(async move {
            let service = self
                .context
                .get::<ModelProviderService>()
                .map_err(|_| unavailable())?;
            let timeout = self.timeout;
            let (system, user) = (system.to_owned(), user.to_owned());
            service
                .call_async(move |s, _| {
                    // TODO(调用上下文)：请求 ID、调用链 ID 和主体目前使用固定值，待确认权限模块应如何标记这类调用。
                    let call = CallContext::new(
                        "permission.model".into(),
                        "permission.model".into(),
                        Instant::now() + timeout,
                        "permission".into(),
                    );
                    async move {
                        let messages = [
                            KernelMessage::System(system.clone()),
                            KernelMessage::User(user.clone()),
                        ];
                        let reply = s
                            .complete(
                                KernelModelRequest {
                                    messages: &messages,
                                    remaining_tokens: 2_000,
                                    remaining_cost_micros: 1_000_000,
                                },
                                call,
                            )
                            .await
                            .map_err(|error| PermissionError::StoreFailure(format!("{error:?}")))?;
                        match reply.action {
                            ModelAction::Final(text) => Ok(text),
                            _ => Err(PermissionError::StoreFailure(
                                "model returned no text".into(),
                            )),
                        }
                    }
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
