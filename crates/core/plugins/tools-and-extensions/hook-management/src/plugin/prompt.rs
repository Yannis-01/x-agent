//! prompt 型 hook 的模型补全：经 `LlmRuntimeService` 做一次无工具的文本补全。
use core_contracts::CallContext;
use futures_util::StreamExt;
use model_access_contracts::LlmRuntimeService;
use model_access_contracts::inference::{
    AdapterCall, AdapterMessage, CallPurpose, Chunk, ContentBlock, MessageContent,
    ModelTargetOptions, PrepareCallOptions, Role, SystemBlock,
};
use std::sync::Arc;
use std::time::{Duration, Instant};

const PROMPT_TIMEOUT: Duration = Duration::from_secs(600);

/// 一次 prompt 型 hook 的补全请求。
pub(super) struct PromptCall {
    pub prompt: String,
    pub model: Option<String>,
}

/// 返回补全文本；失败只携带类别，不携带模型原文。
pub(super) async fn complete(
    runtime: Arc<LlmRuntimeService>,
    call: PromptCall,
) -> Result<String, &'static str> {
    let target = call.model.map(|model_id| ModelTargetOptions {
        route: None,
        model_id: Some(model_id),
    });
    let context = CallContext::new(
        "hook.prompt".into(),
        "hook.prompt".into(),
        Instant::now() + PROMPT_TIMEOUT,
        "hook".into(),
    );
    let prompt = call.prompt;
    let signal = core_contracts::CancellationToken::new();
    let cancel = signal.clone();
    let outcome = tokio::time::timeout(PROMPT_TIMEOUT, async move {
            let api = runtime.bind(context, None).map_err(|_| "bind")?;
            let prepared = api
                .prepare_call(
                    Some(PrepareCallOptions {
                        target,
                        controls: None,
                    }),
                    None,
                )
                .await
                .map_err(|_| "prepare")?;
            let request = AdapterCall {
                messages: vec![AdapterMessage {
                    role: Role::User,
                    content: MessageContent::Text(prompt),
                }],
                system: vec![SystemBlock {
                    text: "You are a helpful assistant.".to_owned(),
                    cache_control: None,
                }],
                tools: Vec::new(),
                metadata: Default::default(),
                purpose: CallPurpose::Auxiliary,
                budget: None,
                task_budget: None,
                signal,
            };
            let mut chunks = prepared.stream(request);
            let mut deltas = String::new();
            let mut completed = None;
            while let Some(chunk) = chunks.next().await {
                match chunk {
                    Chunk::TextDelta { text, .. } => deltas.push_str(&text),
                    Chunk::BlockCompleted {
                        block: ContentBlock::Text { text, .. },
                        ..
                    } => completed.get_or_insert_with(String::new).push_str(&text),
                    Chunk::Finish(Err(_)) => return Err("call"),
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
                Err("empty")
            } else {
                Ok(text)
            }
        })
        .await;
    match outcome {
        Ok(Ok(text)) => Ok(text),
        Ok(Err(reason)) => Err(reason),
        Err(_) => {
            cancel.cancel();
            Err("timeout")
        }
    }
}
