//! 测试用假模型：注册进真实 `LlmRuntime` 目录的 `ModelAdapter`，录下收到的请求并按脚本回复。
//!
//! 单元测试与装配测试共用：请求内容与调用上下文都从录下的记录断言。

use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use core_contracts::{
    CallContext, ErrorCategory, KernelMessage, KernelModelRequest, ModelAction, ModelAdapter,
    ModelChunk, ModelChunkStream, ModelFailure, ModelProviderInfo, ModelReply, ModelRole,
    SessionId, TextOperation, TextToolCall, TurnId,
};
use futures_util::stream;
use model_access_contracts::services::LlmRuntime;

use crate::support::model_ref;

/// 假模型收到的一次调用：请求内容，以及调用上下文里与本次调用有关的字段。
#[derive(Clone, Debug)]
pub struct RecordedModelCall {
    pub model: &'static str,
    pub messages: Vec<KernelMessage>,
    pub remaining_tokens: u64,
    pub session_id: Option<SessionId>,
    pub turn_id: Option<TurnId>,
    pub single_shot: bool,
    pub max_attempts: Option<NonZeroU32>,
    pub deadline: Instant,
    pub received_at: Instant,
}

/// 所有假模型共用的调用记录。
pub type ModelCallLog = Arc<Mutex<Vec<RecordedModelCall>>>;

/// 假模型的回复脚本。
#[derive(Clone, Copy)]
pub enum Reply {
    /// 立即回复一段文本。
    Text(&'static str),
    /// 等待一段时间后再回复文本，用来观察调用方是否等待、是否取消。
    After(Duration, &'static str),
    /// 回复一个工具调用，而不是文本。
    Tool,
    /// 调用失败。
    Fail,
    /// 永不回复。
    Hang,
}

/// 假模型适配器：录下请求，按脚本回复。
#[derive(Clone)]
pub struct FakeModel {
    model_id: &'static str,
    role: ModelRole,
    reply: Reply,
    calls: ModelCallLog,
}

impl FakeModel {
    /// 这个模型的调用记录。
    pub fn calls(&self) -> ModelCallLog {
        self.calls.clone()
    }
}

impl ModelAdapter for FakeModel {
    fn model_roles(&self) -> &[ModelRole] {
        std::slice::from_ref(&self.role)
    }

    fn stream<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> ModelChunkStream<'a> {
        self.calls.lock().unwrap().push(RecordedModelCall {
            model: self.model_id,
            messages: request.messages.to_vec(),
            remaining_tokens: request.remaining_tokens,
            session_id: context.session_id.clone(),
            turn_id: context.turn_id.clone(),
            single_shot: context.model_single_shot(),
            max_attempts: context.model_max_attempts(),
            deadline: context.deadline,
            received_at: Instant::now(),
        });
        match self.reply {
            Reply::Text(text) => finished(Ok(text_reply(ModelAction::Final(text.into())))),
            Reply::After(delay, text) => Box::pin(stream::once(async move {
                tokio::time::sleep(delay).await;
                ModelChunk::Finish(Ok(text_reply(ModelAction::Final(text.into()))))
            })),
            Reply::Tool => finished(Ok(text_reply(ModelAction::TextTool(TextToolCall {
                call_id: "call-1".into(),
                operation: TextOperation::SaveArtifact,
                text: "not a title".into(),
            })))),
            Reply::Fail => finished(Err(ModelFailure::from(ErrorCategory::Unavailable))),
            Reply::Hang => Box::pin(stream::pending()),
        }
    }
}

fn text_reply(action: ModelAction) -> ModelReply {
    ModelReply {
        action,
        usage: Default::default(),
    }
}

fn finished(result: Result<ModelReply, ModelFailure>) -> ModelChunkStream<'static> {
    Box::pin(stream::iter([ModelChunk::Finish(result)]))
}

/// 在 `test` 接入下声明一个假模型，它的调用记进 `calls`。
pub fn fake_model(
    model_id: &'static str,
    role: ModelRole,
    reply: Reply,
    calls: &ModelCallLog,
) -> FakeModel {
    FakeModel {
        model_id,
        role,
        reply,
        calls: calls.clone(),
    }
}

/// 用一组假模型构造真实目录：第一个模型是部署默认。
pub fn fake_catalog(models: &[FakeModel]) -> LlmRuntime {
    let routes = models
        .iter()
        .map(|model| {
            (
                model_ref(model.model_id),
                Arc::new(model.clone()) as Arc<dyn ModelAdapter>,
            )
        })
        .collect::<BTreeMap<_, _>>();
    LlmRuntime::new(
        model_ref(models[0].model_id),
        vec![ModelProviderInfo {
            id: "test".into(),
            name: "test provider".into(),
            models: models
                .iter()
                .map(|model| model.model_id.to_owned())
                .collect(),
            default_model: models[0].model_id.to_owned(),
        }],
        routes,
    )
}

/// 假模型收到的用户消息文本（系统提示之后的唯一一条消息）。
pub fn user_text(call: &RecordedModelCall) -> &str {
    match call.messages.as_slice() {
        [KernelMessage::System(_), KernelMessage::User(text)] => text,
        other => panic!("请求应是系统提示加一条用户消息，实际：{other:?}"),
    }
}

/// 目前为止录下的调用。
pub fn recorded_calls(log: &ModelCallLog) -> Vec<RecordedModelCall> {
    log.lock().unwrap().clone()
}
