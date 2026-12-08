//! 把模型流的分片转换成 `message.created`、`message.part.updated` 和 `message.part.delta`
//! 事件并发布。
//!
//! 响应开始时先发布一次助手消息开始事件（`message.created`），客户端据此认定这一轮的助手消息；
//! 之后同一次回复的内容块事件都归到这条消息上。一次已经认定、却没有等到成功结束的尝试在
//! 结束时以失败收尾（`message.updated`，`finish` 为 `failed`）：被重试取代、模型流出错和运行被
//! 中止都走这条路径。
//!
//! 模型流只在响应开始时给出一个开始标记，没有逐块的开始标记，所以每个内容块按下面的
//! 顺序产生事件：
//!
//! - 正文块或推理块的第一个增量到达时，发布该块的“开始”快照（文字为空）。
//! - 每个增量分片各发布一个 `message.part.delta`。
//! - 完成分片到达时，发布该块的完整快照（`message.part.updated`）。
//!
//! 事件属于通知，发布失败只记录日志，不打断模型请求。

use super::part_snapshot::{
    PartIdentity, PartTime, now_ms, reasoning_completed, reasoning_started, text_completed,
    text_started, tool_ready,
};
use agent_runtime_events::{
    AssistantMessageFailed, AssistantMessageFailedEvent, AssistantMessageStarted,
    AssistantMessageStartedEvent, MessagePartDeltaEvent, MessagePartUpdatedEvent,
};
use cordis_plugin_sdk::PluginRunContext;
use core_wire::events::message::{
    EventMessagePartDelta, EventMessagePartDeltaProperties, EventMessagePartDeltaType,
    EventMessagePartUpdated, EventMessagePartUpdatedProperties, EventMessagePartUpdatedType, Part,
};
use model_access_contracts::inference::{BlockHeader, Chunk, ContentBlock, ReasoningDelta};
use std::collections::BTreeMap;

/// 文本增量的字段名。
const FIELD_TEXT: &str = "text";
/// 推理增量的字段名。
const FIELD_THINKING: &str = "thinking";
/// 工具输入增量的字段名。
const FIELD_TOOL_INPUT: &str = "tool_input";

/// 本次运行选定的模型和模式，写进助手消息开始事件；没有指定时相应字段为空。
#[derive(Clone, Default)]
pub(super) struct ReplyModel {
    pub provider_id: String,
    pub model_id: String,
    pub mode: String,
}

/// 一次 Run 内的 part 事件发布器：跟踪当前这次模型回复，认定助手消息，并按内容块发布事件。
pub(super) struct PartEventEmitter<'a> {
    /// 发布事件使用的宿主运行上下文。
    plugin_ctx: &'a PluginRunContext,
    /// 事件所属的会话标识。
    session_id: String,
    /// 当前这次模型回复的消息标识，由模型调用在响应开始时给出；这次回复里的所有内容块共用。
    message_id: String,
    /// 当前这次模型回复的尝试标识；流给出新的尝试标识时采用新的消息标识。
    attempt: Option<u32>,
    /// 当前这次模型回复里已经开始的内容块，以及各自的开始时间（Unix 纪元起的毫秒数）。
    started_blocks: BTreeMap<u32, u64>,
    /// 当前这条助手消息是否已经发布过开始事件。
    announced: bool,
    /// 当前这次尝试是否已经成功结束；成功结束的尝试不再收尾。
    settled: bool,
    /// 当前这次尝试没有完成的原因；没有更具体的原因时由收尾处给出默认说明。
    failure: Option<String>,
    /// 认定当前这条助手消息时使用的模型和时刻，收尾时原样带出。
    announced_model_id: String,
    announced_at_ms: u64,
    /// 本次运行选定的模型和模式。
    model: ReplyModel,
    /// 本轮每个工具调用所在的内容块：客户端之后收到的工具终态要更新到同一个内容块上。
    tool_parts: BTreeMap<String, ToolPartLocation>,
}

/// 一个工具调用对应的内容块的位置，以及模型开始输出这个块的时间。
#[derive(Clone)]
pub(super) struct ToolPartLocation {
    pub session_id: String,
    pub message_id: String,
    pub part_id: String,
    pub started_at_ms: u64,
}

impl<'a> PartEventEmitter<'a> {
    /// 为一次 Run 创建发布器；消息标识在第一次读到响应开始标记时得到。
    /// `model` 是本次运行选定的模型和模式，写进助手消息开始事件。
    pub(super) fn new(
        plugin_ctx: &'a PluginRunContext,
        session_id: &str,
        model: ReplyModel,
    ) -> Self {
        Self {
            plugin_ctx,
            session_id: session_id.to_owned(),
            message_id: String::new(),
            attempt: None,
            started_blocks: BTreeMap::new(),
            tool_parts: BTreeMap::new(),
            announced: false,
            settled: false,
            failure: None,
            announced_model_id: String::new(),
            announced_at_ms: 0,
            model,
        }
    }

    /// 本次模型回复成功结束：这条助手消息不再需要收尾。
    pub(super) fn settle(&mut self) {
        self.settled = true;
    }

    /// 记录当前这次尝试没有完成的原因，收尾时写给客户端。
    pub(super) fn fail(&mut self, error: &str) {
        self.failure = Some(error.to_owned());
    }

    /// 取走本轮记录的工具调用位置，供工具执行阶段发布终态。
    pub(super) fn take_tool_parts(&mut self) -> BTreeMap<String, ToolPartLocation> {
        std::mem::take(&mut self.tool_parts)
    }

    /// 处理一个流分片并发布对应的事件；不产生事件的分片在这里被忽略。
    pub(super) fn on_chunk(&mut self, chunk: &Chunk) {
        match chunk {
            Chunk::BlockStart(header) => self.begin_response(header),
            Chunk::TextDelta { block_index, text } => {
                let (identity, started_at_ms, just_started) = self.begin_block(*block_index);
                if just_started {
                    self.emit_updated(text_started(&identity, started_at_ms));
                }
                self.emit_delta(&identity, FIELD_TEXT, text);
            }
            Chunk::ReasoningDelta { block_index, delta } => {
                let ReasoningDelta::Thinking { text, .. } = delta;
                let (identity, started_at_ms, just_started) = self.begin_block(*block_index);
                if just_started {
                    self.emit_updated(reasoning_started(&identity, started_at_ms));
                }
                self.emit_delta(&identity, FIELD_THINKING, text);
            }
            Chunk::ToolCallDelta { block_index, delta } => {
                let (identity, _, _) = self.begin_block(*block_index);
                self.emit_delta(&identity, FIELD_TOOL_INPUT, &delta.partial_json);
            }
            Chunk::BlockCompleted { block_index, block } => {
                self.complete_block(*block_index, block);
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
    /// 客户端的 part 事件也对不上这条回复。
    fn begin_response(&mut self, header: &BlockHeader) {
        if self.attempt == Some(header.attempt_id) {
            return;
        }
        // 上一次尝试到此为止：它没有等到成功结束，按它认定过的助手消息收尾。
        self.abandon("model attempt was replaced by a retry");
        self.attempt = Some(header.attempt_id);
        self.message_id = header.message_id.clone().unwrap_or_default();
        self.settled = false;
        self.failure = None;
        self.started_blocks.clear();
        // 响应开始就认定这条助手消息：此时还没有任何正文。
        self.announce_started(header.resolved_model_id.as_str());
    }

    /// 认定这次回复的助手消息：保证有消息标识，并发布一次助手消息开始事件。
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
        let model_id = self.announced_model_id.as_str();
        let emitted =
            self.plugin_ctx
                .emit::<AssistantMessageStartedEvent>(AssistantMessageStarted {
                    session_id: self.session_id.clone(),
                    message_id: self.message_id.clone(),
                    provider_id: self.model.provider_id.clone(),
                    model_id: model_id.to_owned(),
                    mode: self.model.mode.clone(),
                });
        self.report_failure("message.created", emitted);
    }

    /// 结束当前这次尝试：它对外认定过、却没有成功结束，发布这条助手消息的失败通知。
    ///
    /// `default_error` 在没有记录到更具体的原因时使用。发布器被释放时也会走到这里，所以模型流
    /// 出错、运行被中止和提前返回都不会漏掉。
    fn abandon(&mut self, default_error: &str) {
        let announced = std::mem::take(&mut self.announced);
        if !announced || self.settled {
            return;
        }
        let error = self
            .failure
            .clone()
            .unwrap_or_else(|| default_error.to_owned());
        let emitted = self
            .plugin_ctx
            .emit::<AssistantMessageFailedEvent>(AssistantMessageFailed {
                session_id: self.session_id.clone(),
                message_id: self.message_id.clone(),
                provider_id: self.model.provider_id.clone(),
                model_id: self.announced_model_id.clone(),
                mode: self.model.mode.clone(),
                created_at_ms: self.announced_at_ms,
                error,
            });
        self.report_failure("message.updated", emitted);
    }

    /// 保证这次回复有消息标识：没有时补一个，同一次尝试的所有内容块共用。
    fn ensure_message_id(&mut self) {
        if self.message_id.is_empty() {
            self.message_id = next_message_id();
        }
    }

    /// 返回内容块的身份和开始时间，并说明这个分片是否是该块的第一个分片。
    ///
    /// 块第一次出现时把当前时间记为开始时间；之后沿用第一次记下的值。
    fn begin_block(&mut self, block_index: u32) -> (PartIdentity, u64, bool) {
        // 适配器没有给出响应开始标记时，这条消息在第一个内容块分片到达时才被认定。
        self.announce_started("");
        let mut just_started = false;
        let started_at_ms = *self.started_blocks.entry(block_index).or_insert_with(|| {
            just_started = true;
            now_ms()
        });
        (self.identity(block_index), started_at_ms, just_started)
    }

    /// 内容块完成时发布它的完整快照。
    ///
    /// 块在此之前的分片里没有出现过时，开始时间取当前时间，所以这样的块起止时间相同。
    fn complete_block(&mut self, block_index: u32, block: &ContentBlock) {
        let (identity, started_at_ms, _) = self.begin_block(block_index);
        let time = PartTime {
            started_at_ms,
            ended_at_ms: now_ms(),
        };
        if let ContentBlock::ToolUse { id, .. } = block {
            self.tool_parts.insert(
                id.clone(),
                ToolPartLocation {
                    session_id: identity.session_id.clone(),
                    message_id: identity.message_id.clone(),
                    part_id: identity.part_id.clone(),
                    started_at_ms,
                },
            );
        }
        if let Some(part) = completed_part(&identity, block, time) {
            self.emit_updated(part);
        }
    }

    /// 构造内容块在事件里的身份。
    fn identity(&self, block_index: u32) -> PartIdentity {
        PartIdentity {
            session_id: self.session_id.clone(),
            message_id: self.message_id.clone(),
            part_id: part_id(block_index),
        }
    }

    /// 当前这次模型回复的消息标识，写入会话时使用。
    ///
    /// 内容块完成分片到达时消息标识一定已经得到，因为发布器先于会话写入处理同一个分片。
    pub(super) fn message_id(&self) -> &str {
        &self.message_id
    }

    /// 发布一个增量事件；`field` 说明增量属于哪一种内容。
    fn emit_delta(&self, identity: &PartIdentity, field: &str, delta: &str) {
        let emitted = self
            .plugin_ctx
            .emit::<MessagePartDeltaEvent>(EventMessagePartDelta {
                id: next_event_id(),
                field_type: EventMessagePartDeltaType::MessagePartDelta,
                properties: EventMessagePartDeltaProperties {
                    session_id: identity.session_id.clone(),
                    message_id: identity.message_id.clone(),
                    part_id: identity.part_id.clone(),
                    field: field.to_owned(),
                    delta: delta.to_owned(),
                    display_delta: None,
                    agent_id: None,
                    background_query: None,
                },
            });
        self.report_failure("message.part.delta", emitted);
    }

    /// 发布一个内容块快照事件；`part` 是内容块在这一刻的完整状态。
    fn emit_updated(&self, part: Part) {
        let emitted = emit_part_updated(self.plugin_ctx, &self.session_id, part);
        self.report_failure("message.part.updated", emitted);
    }

}

/// 发布一条内容块快照事件。工具执行阶段在发布器已经释放之后更新工具的终态，所以发布逻辑放在这里共用。
pub(super) fn emit_part_updated(
    plugin_ctx: &PluginRunContext,
    session_id: &str,
    part: Part,
) -> Result<(), cordis_plugin_sdk::DispatchError> {
    plugin_ctx
        .emit::<MessagePartUpdatedEvent>(EventMessagePartUpdated {
            id: next_event_id(),
            field_type: EventMessagePartUpdatedType::MessagePartUpdated,
            properties: EventMessagePartUpdatedProperties {
                session_id: session_id.to_owned(),
                part,
                time: now_ms() as f64,
                task_id: None,
                agent_id: None,
                background_query: None,
            },
        })
}

impl Drop for PartEventEmitter<'_> {
    fn drop(&mut self) {
        self.abandon("model attempt ended before the reply completed");
    }
}

impl PartEventEmitter<'_> {
    /// 事件发布失败时记录一条调试日志；通知事件失败不影响模型请求。
    fn report_failure(&self, event: &str, emitted: Result<(), cordis_plugin_sdk::DispatchError>) {
        if let Err(error) = emitted {
            tracing::debug!(
                target: super::LOG_TARGET,
                event,
                error = ?error,
                "part_event_emit_failed"
            );
        }
    }
}

/// 内容块在事件里的标识，形如 `prt_<块索引>`。
fn part_id(block_index: u32) -> String {
    format!("prt_{block_index}")
}

/// 按内容块的种类构造完成时的快照。
///
/// 只有正文、推理和工具调用有对应的 part；其他内容块返回 `None`，不发布事件。
fn completed_part(identity: &PartIdentity, block: &ContentBlock, time: PartTime) -> Option<Part> {
    match block {
        ContentBlock::Text { text, .. } => Some(text_completed(identity, text, time)),
        ContentBlock::Thinking {
            thinking,
            signature,
        } => Some(reasoning_completed(
            identity,
            thinking,
            signature.as_deref(),
            time,
        )),
        ContentBlock::ToolUse {
            id, name, input, ..
        } => Some(tool_ready(identity, id, name, input, time.started_at_ms)),
        _ => None,
    }
}

/// 事件标识的分配序号；在进程内递增，让每个事件的标识都不相同。
static EVENT_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 分配下一个事件标识，形如 `evt_<序号>`。
fn next_event_id() -> String {
    use std::sync::atomic::Ordering;
    let sequence = EVENT_SEQUENCE.fetch_add(1, Ordering::Relaxed) + 1;
    format!("evt_{sequence}")
}

/// 回复标识的分配序号；与事件标识分开计数。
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
