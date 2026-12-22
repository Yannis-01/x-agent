//! 把模型流的分片转换成模型回复事件并发布：`loop.llm_reply_started`、
//! `loop.llm_block_received`、`loop.llm_chunk_received` 和 `loop.llm_reply_completed`。
//!
//! 响应开始时先发布回复开始事件，之后同一次回复的内容块事件都归到这条消息上。每次尝试
//! 结束时都发布回复结束事件，载荷说明是成功完成、被放弃还是失败：被自动重试取代的尝试
//! 以被放弃结束，模型流出错以失败结束；运行被中止时仍以失败载荷收尾，但信封带
//! `reply_aborted` 标签，读侧据此输出稳定的中止语义。
//!
//! 流分片与事件的对应关系：`Chunk::Start` 发布回复开始；`Chunk::BlockStart` 登记内容块
//! 开始时间并按类型发布空状态；增量分片各发布一条小块事件；`Chunk::BlockCompleted` 发布
//! 该内容块的完整状态。适配器不发块开始分片时，第一个内容块分片照常兜底：开始时间取
//! 当时，空状态不再补发，块由完成分片收尾。
//!
//! 内部领域通知失败只记录日志；公开增量由宿主投影并沿执行 Scope 保存，确认失败会取消运行。

use crate::v2::loop_runtime::LoopEngine;
use agent_runtime_contracts::execution_and_scheduling::RunId;
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use cordis_plugin_sdk::Event as _;
use cordis_plugin_sdk::PluginRunContext;
use core_contracts::{SessionId, TurnId};
use model_access_contracts::inference::{
    BlockHeader, Chunk, ContentBlock, ContentBlockType, ReasoningDelta,
};
use std::collections::BTreeMap;

/// 本次运行选定的模型和模式，写进回复开始和结束事件；没有指定时相应字段为空。
#[derive(Clone, Default)]
pub(in crate::v2::loop_runtime) struct ReplyModel {
    /// 模型提供方标识。
    pub provider_id: String,
    /// 本次请求选择的模型标识。
    pub model_id: String,
    /// 本次请求的模型模式。
    pub mode: String,
}

/// 一次 Run 内的模型回复事件发布器：认定助手消息，按内容块发布事件，并在尝试结束时收尾。
pub(in crate::v2::loop_runtime) struct ReplyEventEmitter<'a> {
    /// 发布回复事件的宿主上下文。
    plugin_ctx: &'a PluginRunContext,
    /// 接收回复的会话标识。
    session_id: SessionId,
    /// 产生回复的运行标识。
    run_id: RunId,
    /// 产生回复的轮次标识。
    turn_id: TurnId,
    /// 当前这次模型回复的消息标识；这次回复里的所有内容块共用。
    message_id: String,
    /// 当前这次尝试的标识；流给出新的尝试标识时采用新的消息标识。
    attempt: Option<u32>,
    /// 已经开始的内容块及其开始时间（Unix 纪元起的毫秒数）。
    started_blocks: BTreeMap<u32, u64>,
    /// 当前这条回复是否已经发布过开始事件。
    announced: bool,
    /// 当前这次尝试是否已经发布过结束事件。
    finished: bool,
    /// 当前这次尝试没有完成的原因；没有记录时由收尾处给出默认说明。
    failure: Option<String>,
    /// 当前这次尝试是否因运行中止而结束；读侧据此使用中止错误载荷。
    aborted: bool,
    /// 认定这条回复时使用的模型和时刻，结束事件原样带出。
    announced_model_id: String,
    /// 发布回复开始事件的时间戳，单位为毫秒。
    announced_at_ms: u64,
    /// 本次运行选择的模型和模式。
    model: ReplyModel,
    /// 本轮每个工具调用对应的模型回复内容块的位置。
    tool_blocks: BTreeMap<String, ev::BlockLocation>,
}

impl<'a> ReplyEventEmitter<'a> {
    /// 为一次 Run 创建发布器；消息标识在第一次读到响应开始标记时得到。
    /// `model` 是本次运行选定的模型和模式，写进回复开始事件。
    pub(in crate::v2::loop_runtime) fn new(
        plugin_ctx: &'a PluginRunContext,
        session_id: SessionId,
        run_id: RunId,
        turn_id: TurnId,
        model: ReplyModel,
    ) -> Self {
        Self {
            plugin_ctx,
            session_id,
            run_id,
            turn_id,
            message_id: String::new(),
            attempt: None,
            started_blocks: BTreeMap::new(),
            tool_blocks: BTreeMap::new(),
            announced: false,
            finished: false,
            failure: None,
            aborted: false,
            announced_model_id: String::new(),
            announced_at_ms: 0,
            model,
        }
    }

    /// 本次模型回复成功结束：发布结果为成功完成的回复结束事件。
    pub(in crate::v2::loop_runtime) fn complete(&mut self) {
        self.finish(ev::LlmReplyOutcome::Completed);
    }

    /// 记录当前这次尝试没有完成的原因，结束事件里带给订阅方。
    pub(in crate::v2::loop_runtime) fn fail(&mut self, error: &str) {
        self.failure = Some(error.to_owned());
    }

    /// 记录当前这次尝试因运行中止而结束；对外输出中止语义，不泄露内部取消文案。
    pub(in crate::v2::loop_runtime) fn abort(&mut self) {
        self.aborted = true;
    }

    /// 取走本轮记录的工具调用位置，供工具执行阶段发布调用事件。
    pub(in crate::v2::loop_runtime) fn take_tool_blocks(
        &mut self,
    ) -> BTreeMap<String, ev::BlockLocation> {
        std::mem::take(&mut self.tool_blocks)
    }

    /// 当前这次模型回复的消息标识，写入会话时使用。
    ///
    /// 内容块完成分片到达时消息标识一定已经得到，因为发布器先于会话写入处理同一个分片。
    /// 仅有终态的回复没有流头，第一次读取标识时先分配，之后补发的块事件沿用它。
    pub(in crate::v2::loop_runtime) fn message_id(&mut self) -> &str {
        self.ensure_message_id();
        &self.message_id
    }

    /// 产出这次回复的提供方与模型标识：写入会话时挂到助手消息上，随转录落盘。
    ///
    /// 模型标识优先取回复开始时解析出的模型（含回退），还没有解析结果时退回本次运行选定的模型。
    pub(in crate::v2::loop_runtime) fn model_identity(&self) -> (&str, &str) {
        let model_id = if self.announced_model_id.is_empty() {
            self.model.model_id.as_str()
        } else {
            self.announced_model_id.as_str()
        };
        (self.model.provider_id.as_str(), model_id)
    }

    /// 处理一个流分片并发布对应的事件；不产生事件的分片在这里被忽略。
    ///
    /// 分片与事件一一对应：`Start` → 回复开始、`BlockStart` → 内容块空状态、
    /// 增量 → 小块事件、`BlockCompleted` → 内容块完整状态。
    pub(in crate::v2::loop_runtime) async fn on_chunk(&mut self, chunk: &Chunk) {
        match chunk {
            Chunk::Start(header) => self.begin_response(header),
            Chunk::BlockStart {
                block_index,
                r#type,
            } => {
                self.block_started(*block_index, r#type);
            }
            Chunk::TextDelta { block_index, text } => {
                self.emit_chunk(*block_index, ev::LlmChunkField::Text, text)
                    .await;
            }
            Chunk::ReasoningDelta { block_index, delta } => {
                let ReasoningDelta::Thinking { text, .. } = delta;
                self.emit_chunk(*block_index, ev::LlmChunkField::Thinking, text)
                    .await;
            }
            Chunk::ToolCallDelta { block_index, delta } => {
                self.emit_chunk(
                    *block_index,
                    ev::LlmChunkField::ToolInput,
                    &delta.partial_json,
                )
                .await;
            }
            Chunk::BlockCompleted { block_index, block } => {
                self.block_completed(*block_index, block);
            }
            _ => {}
        }
    }

    /// 响应开始：采用模型调用给出的消息标识；流给出新的尝试标识时，之后的内容块属于新的消息。
    ///
    /// 自动重试会让同一次请求里出现多个尝试，每次尝试有自己的消息标识；重试前后的内容不能拼成一条消息。
    ///
    /// 适配器不带响应开始标记、或者标记里没有消息标识时，在这里补一个（见
    /// [`Self::ensure_message_id`]）：缺了它，写回会话的每个内容块会被逐条编号成不同的消息，
    /// 客户端的内容块事件也对不上这条回复。
    fn begin_response(&mut self, header: &BlockHeader) {
        if self.attempt == Some(header.attempt_id) {
            return;
        }
        // 上一次尝试到此为止：它没有等到成功结束，以被放弃收尾。
        self.finish(ev::LlmReplyOutcome::Abandoned {
            reason: "model attempt was replaced by a retry".to_owned(),
        });
        self.attempt = Some(header.attempt_id);
        self.message_id = header.message_id.clone().unwrap_or_default();
        self.finished = false;
        self.failure = None;
        self.aborted = false;
        self.started_blocks.clear();
        self.announce_started(header.resolved_model_id.as_str());
    }

    /// 认定这次回复的助手消息：保证有消息标识，并发布一次回复开始事件。
    ///
    /// 每条回复只发布一次。`fallback_model_id` 是模型服务实际解析到的模型，本次运行没有指定
    /// 模型时用它。
    fn announce_started(&mut self, fallback_model_id: &str) {
        self.ensure_message_id();
        if self.announced {
            return;
        }
        self.announced = true;
        self.announced_at_ms = now_ms();
        let configured = self.model.model_id.as_str();
        self.announced_model_id = if configured.is_empty() {
            fallback_model_id.to_owned()
        } else {
            configured.to_owned()
        };
        // 对外公开事件：父消息（本轮的用户输入或工具结果）随信封标签带出，读侧整形
        // `message.created` 的 `info.parentID`。
        let mut started = ev::EventEnvelope::now(
            ev::LlmReplyStartedEvent::NAME,
            ev::LlmReplyStarted {
                session_id: self.session_id.clone(),
                run_id: self.run_id.clone(),
                turn_id: self.turn_id.clone(),
                message_id: self.message_id.clone(),
                provider_id: self.model.provider_id.clone(),
                model_id: self.announced_model_id.clone(),
                mode: self.model.mode.clone(),
            },
        )
        .with_source(ev::SOURCE)
        .with_session_id(self.session_id.to_string())
        .with_visibility(ev::LlmReplyStartedEvent::VISIBILITY);
        if let Some(parent) = crate::plugin::parent_for_assistant(self.session_id.as_str()) {
            started = started.with_tags(std::collections::BTreeMap::from([(
                crate::plugin::REPLY_PARENT_TAG.to_owned(),
                parent,
            )]));
        }
        let emitted = self.plugin_ctx.emit::<ev::LlmReplyStartedEvent>(started);
        LoopEngine::report_emit_failure("loop.llm_reply_started", emitted);
    }

    /// 结束当前这次尝试并发布回复结束事件。发布器被释放时也会调用，所以模型流出错、
    /// 运行被中止和提前返回都不会漏发。
    ///
    /// 结束原因为失败且记录过更具体的原因时，结束事件带记录的原因。
    fn finish(&mut self, outcome: ev::LlmReplyOutcome) {
        if !std::mem::take(&mut self.announced) || self.finished {
            return;
        }
        self.finished = true;
        let outcome = match (outcome, self.failure.take()) {
            (ev::LlmReplyOutcome::Failed { .. }, Some(recorded)) => {
                ev::LlmReplyOutcome::Failed { error: recorded }
            }
            (outcome, _) => outcome,
        };
        // 对外公开事件：父消息随信封标签带出，读侧整形失败收尾的 `message.updated`。
        let mut completed = ev::EventEnvelope::now(
            ev::LlmReplyCompletedEvent::NAME,
            ev::LlmReplyCompleted {
                session_id: self.session_id.clone(),
                run_id: self.run_id.clone(),
                turn_id: self.turn_id.clone(),
                message_id: self.message_id.clone(),
                provider_id: self.model.provider_id.clone(),
                model_id: self.announced_model_id.clone(),
                mode: self.model.mode.clone(),
                created_at_ms: self.announced_at_ms,
                outcome,
            },
        )
        .with_source(ev::SOURCE)
        .with_session_id(self.session_id.to_string())
        .with_visibility(ev::LlmReplyCompletedEvent::VISIBILITY);
        let mut tags = std::collections::BTreeMap::new();
        if let Some(parent) = crate::plugin::parent_for_assistant(self.session_id.as_str()) {
            tags.insert(crate::plugin::REPLY_PARENT_TAG.to_owned(), parent);
        }
        if self.aborted {
            tags.insert(
                crate::plugin::REPLY_ABORTED_TAG.to_owned(),
                "true".to_owned(),
            );
        }
        if !tags.is_empty() {
            completed = completed.with_tags(tags);
        }
        let emitted = self
            .plugin_ctx
            .emit::<ev::LlmReplyCompletedEvent>(completed);
        LoopEngine::report_emit_failure("loop.llm_reply_completed", emitted);
    }

    /// 保证这次回复有消息标识：没有时补一个，同一次尝试的所有内容块共用。
    fn ensure_message_id(&mut self) {
        if self.message_id.is_empty() {
            self.message_id = next_message_id();
        }
    }

    /// 返回内容块的开始时间。
    ///
    /// 块第一次出现时把当前时间记为开始时间；之后沿用第一次记下的值。适配器没有给出
    /// 块开始分片时，这条消息也在这里才被认定。
    fn block_started_at_ms(&mut self, block_index: u32) -> u64 {
        // 适配器没有给出响应开始标记时，这条消息在第一个内容块分片到达时才被认定。
        self.announce_started("");
        *self
            .started_blocks
            .entry(block_index)
            .or_insert_with(now_ms)
    }

    /// 内容块开始分片：登记开始时间，并按块类型发布空状态。
    ///
    /// 已经出现过的块是重复的开始分片，只保留第一次记下的时间，不再发布。工具调用块
    /// 没有空状态：调用标识和参数要等块完成才有。
    fn block_started(&mut self, block_index: u32, r#type: &ContentBlockType) {
        if self.started_blocks.contains_key(&block_index) {
            return;
        }
        let started_at_ms = self.block_started_at_ms(block_index);
        let content = match r#type {
            ContentBlockType::Text => Some(text_content("")),
            ContentBlockType::Reasoning => Some(reasoning_content("", None)),
            _ => None,
        };
        if let Some(content) = content {
            self.emit_block(block_index, started_at_ms, None, content);
        }
    }

    /// 内容块完成时发布它的完整状态，并记下工具调用所在的内容块。
    ///
    /// 块在此之前的分片里没有出现过时，开始时间取当前时间，所以这样的块起止时间相同。
    pub(in crate::v2::loop_runtime) fn block_completed(
        &mut self,
        block_index: u32,
        block: &ContentBlock,
    ) {
        let started_at_ms = self.block_started_at_ms(block_index);
        let ended_at_ms = now_ms();
        if let ContentBlock::ToolUse { id, .. } = block {
            self.tool_blocks.insert(
                id.clone(),
                ev::BlockLocation {
                    message_id: self.message_id.clone(),
                    part_id: part_id(block_index),
                    started_at_ms,
                },
            );
        }
        if let Some(content) = completed_content(block) {
            self.emit_block(block_index, started_at_ms, Some(ended_at_ms), content);
        }
    }

    /// 发布一个内容块的完整状态。
    fn emit_block(
        &self,
        block_index: u32,
        started_at_ms: u64,
        ended_at_ms: Option<u64>,
        content: ev::LlmBlockContent,
    ) {
        let payload = ev::LlmBlockReceived {
            session_id: self.session_id.clone(),
            run_id: self.run_id.clone(),
            turn_id: self.turn_id.clone(),
            block: ev::LlmBlock {
                message_id: self.message_id.clone(),
                part_id: part_id(block_index),
                started_at_ms,
                ended_at_ms,
                content,
            },
        };
        // 公开内容块由总线在接收侧监听同一事件并落盘，发布方不等待持久化结果。
        let event = ev::EventEnvelope::now(ev::LlmBlockReceivedEvent::NAME, payload)
            .with_source(ev::SOURCE)
            .with_session_id(self.session_id.to_string())
            .with_visibility(ev::LlmBlockReceivedEvent::VISIBILITY);
        let emitted = self.plugin_ctx.emit::<ev::LlmBlockReceivedEvent>(event);
        LoopEngine::report_emit_failure("loop.llm_block_received", emitted);
    }

    /// 发布一个小块；`field` 说明它属于内容块的哪一部分。
    ///
    /// 公开分片由总线在接收侧监听同一事件并落盘，发布方不等待持久化结果。
    async fn emit_chunk(&mut self, block_index: u32, field: ev::LlmChunkField, chunk: &str) {
        // 无 Start / BlockStart 的流也必须先认定回复，展示钩子和增量沿用同一标识。
        self.announce_started("");
        // MessageDisplay：文本增量展示前派发可等待变换；Some 替换展示文本。
        let display_delta = if field == ev::LlmChunkField::Text {
            self.plugin_ctx
                .waterfall::<ev::MessageDisplayWaterfall, _, _>(
                    ev::MessageDisplayInput {
                        session_id: self.session_id.clone(),
                        run_id: self.run_id.clone(),
                        turn_id: self.turn_id.clone(),
                        message_id: self.message_id.clone(),
                        part_id: part_id(block_index),
                        delta: chunk.to_owned(),
                        final_batch: false,
                    },
                    |_| async { Ok(None) },
                )
                .await
                .unwrap_or(None)
        } else {
            None
        };
        let payload = ev::LlmChunkReceived {
            session_id: self.session_id.clone(),
            run_id: self.run_id.clone(),
            turn_id: self.turn_id.clone(),
            message_id: self.message_id.clone(),
            part_id: part_id(block_index),
            field,
            chunk: chunk.to_owned(),
            display_delta,
        };
        let event = ev::EventEnvelope::now(ev::LlmChunkReceivedEvent::NAME, payload)
            .with_source(ev::SOURCE)
            .with_session_id(self.session_id.to_string())
            .with_visibility(ev::LlmChunkReceivedEvent::VISIBILITY);
        let emitted = self.plugin_ctx.emit::<ev::LlmChunkReceivedEvent>(event);
        LoopEngine::report_emit_failure("loop.llm_chunk_received", emitted);
    }
}

impl Drop for ReplyEventEmitter<'_> {
    /// 为尚未结束的回复尝试补发失败事件。
    fn drop(&mut self) {
        self.finish(ev::LlmReplyOutcome::Failed {
            error: if self.aborted {
                "request was aborted".to_owned()
            } else {
                "model attempt ended before the reply completed".to_owned()
            },
        });
    }
}

/// 内容块在事件里的标识，形如 `prt_<块索引>`。
fn part_id(block_index: u32) -> String {
    format!("prt_{block_index}")
}

/// 正文块开始时的状态：文字为空。
fn text_content(text: &str) -> ev::LlmBlockContent {
    ev::LlmBlockContent::Text {
        text: text.to_owned(),
    }
}

/// 推理块的状态：文字、模型给出的签名（放进载荷的 `signature`）。
fn reasoning_content(thinking: &str, signature: Option<&str>) -> ev::LlmBlockContent {
    ev::LlmBlockContent::Reasoning {
        text: thinking.to_owned(),
        signature: signature.map(str::to_owned),
    }
}

/// 按内容块的种类构造完成时的状态；只有正文、推理和工具调用有内容块事件。
fn completed_content(block: &ContentBlock) -> Option<ev::LlmBlockContent> {
    match block {
        ContentBlock::Text { text, .. } => Some(text_content(text)),
        ContentBlock::Thinking {
            thinking,
            signature,
        } => Some(reasoning_content(thinking, signature.as_deref())),
        ContentBlock::ToolUse {
            id, name, input, ..
        } => Some(ev::LlmBlockContent::Tool {
            call_id: id.clone(),
            tool: name.clone(),
            input: input.clone(),
        }),
        _ => None,
    }
}

/// 当前时间，Unix 纪元起的毫秒数；系统时间早于纪元时为 0。
pub(in crate::v2::loop_runtime) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|passed| u64::try_from(passed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// 回复标识的分配序号；与事件无关，只在适配器没给出消息标识时使用。
static MESSAGE_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 分配一个新的回复标识，形如 `msg_<毫秒>_<序号>`。
///
/// 只在适配器没给出消息标识时使用：时间戳带上进程内的序号，同一进程里不会重复，跨进程重启
/// 也不会与已落盘的消息重号。
fn next_message_id() -> String {
    use std::sync::atomic::Ordering;
    let sequence = MESSAGE_SEQUENCE.fetch_add(1, Ordering::Relaxed) + 1;
    format!("msg_{}_{sequence}", now_ms())
}
