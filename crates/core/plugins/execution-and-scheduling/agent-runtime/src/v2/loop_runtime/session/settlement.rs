//! 把运行中产生的对话写回会话：轮次循环开始前写入用户输入，模型回复里每个内容块完成时各写入一条消息，
//! 工具调用结束后把每个工具结果各写入一条消息。
//!
//! 模型回复的用量（usage）在流结束才拿到，所以只有本次回复的最后一个内容块带用量写入；
//! 这条带用量的消息是后续上下文计量的锚点（见 `context-token-meter` 的 usage 锚点回溯）。

use crate::v2::input_origin::{
    INPUT_KIND_META_KEY, INPUT_ORIGIN_META_KEY, INPUT_ORIGIN_SYSTEM, INPUT_PLUGIN_META_KEY,
};
use crate::v2::loop_runtime::tools::result::result_text;
use crate::v2::loop_runtime::{LoopContext, LoopEngine};
use crate::v2::runtime::recovery;
use agent_runtime_contracts::execution_and_scheduling::RecoveryPhase;
use agent_runtime_contracts::execution_and_scheduling::{
    ErrorPhase, InputOrigin, LoopErrorReason, ToolResult,
};
use context_management_contracts::session::MessageExt;
use context_management_contracts::{
    SessionId, ToolCallId,
    context::context_token_meter::NormalizedTokenUsage,
    session::{
        AppendMessageError, ConversationMessage, ConversationMessageExt, Message, MessageBlock,
        MessageId, MessageWriteError, service::SessionService,
    },
};
use cordis_plugin_sdk::{PluginRunContext, ServiceLookupError, ServiceRef};
use core_runtime_services::recovery::{TurnBoundary, TurnPoint, with_turn_boundary};
use model_access_contracts::inference::{ContentBlock, ModelUsage, StopReason};
use serde_json::Value;

/// 助手消息扩展元数据里的提供方标识：转录落盘时搬进消息体的 `providerId`。
pub const MODEL_PROVIDER_ID_META_KEY: &str = "providerId";
/// 助手消息扩展元数据里的模型标识：转录落盘时搬进消息体的 `modelId`。
pub const MODEL_ID_META_KEY: &str = "modelId";
/// 真实用户提示的元数据键：随转录条目顶层落盘，外部据此决定展示方式。
pub const USER_PROMPT_META_KEY: &str = "isUserPrompt";

/// 区分新增、恢复及未完成写入。
pub(in crate::v2::loop_runtime) enum InputWrite {
    Written,
    Restored,
    Failed,
}

impl LoopEngine {
    /// 在轮次循环开始前把本次运行的用户输入写入会话，并记下这条消息的标识。
    ///
    /// 输入由 Runtime 自己产生（任务通知）时按 `LoopInput.is_mute` 标记静音：消息照常落盘，
    /// 但会话服务不广播它的消息事件，客户端不会把它当用户说过的话。
    ///
    /// 会话服务是必需依赖：没有宿主上下文、服务未发布或未声明、写入失败，都记为循环开始阶段的
    /// 错误并结束本次运行。
    pub(in crate::v2::loop_runtime) async fn append_user_input(
        &self,
        ctx: &mut LoopContext,
    ) -> InputWrite {
        let sessions = match self.plugin_ctx.as_ref().map(session_service) {
            Some(Ok(sessions)) => sessions,
            Some(Err((reason, error))) => {
                ctx.record_error(ErrorPhase::LoopStart, reason, error);
                ctx.fail();
                return InputWrite::Failed;
            }
            None => {
                ctx.record_error(
                    ErrorPhase::LoopStart,
                    LoopErrorReason::HandlerFailed,
                    SESSION_SERVICE_REQUIRED.to_owned(),
                );
                ctx.fail();
                return InputWrite::Failed;
            }
        };
        let session_id = ctx.input.session_id.clone();
        let mut message = input_message(
            ctx.prompt().text.as_str(),
            &ctx.input.origin,
            &ctx.input.submission_id.to_string(),
        );
        message.head_mut().is_mute = ctx.input.is_mute.unwrap_or(false);
        match self.resume_user_input(ctx, &sessions, &message) {
            Ok(Some(uuid)) => {
                ctx.internal.first_message_id = Some(uuid);
                return InputWrite::Restored;
            }
            Ok(None) => {}
            Err(()) => {
                ctx.internal.input_uncertain = true;
                ctx.record_error(
                    ErrorPhase::LoopStart,
                    LoopErrorReason::HandlerFailed,
                    "saved transcript does not match the claimed attempt".to_owned(),
                );
                ctx.fail();
                return InputWrite::Failed;
            }
        }
        match append_message(&sessions, &session_id, message.clone()).await {
            Ok(first_message_id) => {
                ctx.internal.first_message_id = Some(first_message_id);
                InputWrite::Written
            }
            Err(error) => {
                // 写入响应丢失时只能依靠唯一、同内容的消息事实判定成功。
                match written_input(&sessions, &session_id, &message) {
                    Ok(Some(uuid)) => {
                        ctx.internal.first_message_id = Some(uuid);
                        return InputWrite::Written;
                    }
                    Ok(None) => {}
                    Err(()) => ctx.internal.input_uncertain = true,
                }
                ctx.record_error(ErrorPhase::LoopStart, LoopErrorReason::HandlerFailed, error);
                ctx.fail();
                InputWrite::Failed
            }
        }
    }

    /// 运行被用户中止时把终止说明写进会话：轮次结算开始处写一次，运行结束前再补写一次。
    ///
    /// 停止状态已登记中断，或者运行令牌已取消，都按“被用户中止”处理：令牌只在受理中止时被取消，
    /// Pending 阶段被取消的运行不会进入轮次结算。
    /// 同一次运行最多写一条。会话服务缺失或写入失败记为结算阶段的错误，运行照常结束。
    pub(in crate::v2::loop_runtime) async fn append_interruption_notice(
        &self,
        ctx: &mut LoopContext,
    ) {
        if ctx.internal.settlement.interruption_notice_written || ctx.internal.handed_off {
            return;
        }
        let interrupted = ctx.interrupted() || ctx.is_cancelled();
        if !interrupted {
            return;
        }
        let Some(plugin_ctx) = self.plugin_ctx.as_ref() else {
            return;
        };
        let sessions = match session_service(plugin_ctx) {
            Ok(sessions) => sessions,
            Err((reason, error)) => {
                let message = format!("the interruption notice was not written: {error}");
                ctx.internal.settlement.interruption_notice_written = true;
                ctx.record_error(ErrorPhase::Finalize, reason, message);
                return;
            }
        };
        ctx.internal.settlement.interruption_notice_written = true;
        if let Err(error) = append_settling(ctx, &sessions, interruption_message(), false).await {
            let message = format!("the interruption notice was not written: {error}");
            ctx.record_error(
                ErrorPhase::Finalize,
                LoopErrorReason::HandlerFailed,
                message,
            );
        }
    }

    /// 把监听器在上一轮结束时请求的轮间通知写进会话；这一轮已经开始，模型在本轮请求里能看到它。
    ///
    /// 没有待写入的通知时什么也不做。没有会话服务时通知丢弃：模型看不到它，也不记错误。
    /// 写入失败只记一条错误，通知丢弃，不设置停止信号，运行照常进行。
    pub(in crate::v2::loop_runtime) async fn append_notice(&self, ctx: &mut LoopContext) {
        let Some(notice) = ctx.pending_notice.take() else {
            return;
        };
        let Some(plugin_ctx) = self.plugin_ctx.as_ref() else {
            return;
        };
        let sessions = match session_service(plugin_ctx) {
            Ok(sessions) => sessions,
            Err((_, error)) => {
                record_notice_failure(ctx, error);
                return;
            }
        };
        if let Err(error) =
            append_message(&sessions, &ctx.input.session_id, notice_message(&notice)).await
        {
            record_notice_failure(ctx, error);
        }
    }
}

/// 记下一条轮间通知没有写进会话。
///
/// 错误只记到运行报告上，不归到当前 Turn：写入发生在两个 Turn 之间，新的 Turn 已经开启，
/// 归到它上面会被当成这一轮出错。通知丢失不影响模型的工作，所以不设置停止信号。
fn record_notice_failure(ctx: &mut LoopContext, error: String) {
    ctx.record_run_error(
        ErrorPhase::TurnEnd,
        LoopErrorReason::AfterHook,
        format!("the loop notice could not be written: {error}"),
    );
}

/// 结算写入超过时限时的错误说明；调用方在前面加上是哪一条写入没有写成。
///
/// 文字里的时长必须与 [`SETTLEMENT_TIMEOUT`](crate::v2::loop_runtime::context::SETTLEMENT_TIMEOUT) 保持一致。
const SETTLEMENT_TIMEOUT_ERROR: &str = "the settlement writes exceeded their time limit of 3s";

/// 一次结算写入没有写成的原因。
enum SettlementWriteError {
    /// 写入超过了结算时限的剩余时间，循环不再等它。
    TimedOut,
    /// 会话服务拒绝了这次写入，或者服务调用本身出错。
    Failed(String),
}

impl std::fmt::Display for SettlementWriteError {
    /// 生成可写入运行报告的会话结算失败说明。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TimedOut => f.write_str(SETTLEMENT_TIMEOUT_ERROR),
            Self::Failed(error) => f.write_str(error),
        }
    }
}

/// 把一条消息写入会话；运行被取消后只允许用到结算时限的剩余时间。
///
/// 没有被取消的运行不受时限约束。被取消后，超过剩余时间的写入按超时返回：
/// 循环不再等这次写入，它是否落盘由会话服务决定。
///
/// 结算写入只需要知道成败，不保留回执里的消息标识。
async fn append_settling(
    ctx: &mut LoopContext,
    sessions: &ServiceRef<SessionService>,
    message: Message,
    retry_stale: bool,
) -> Result<(), SettlementWriteError> {
    let Some(left) = ctx.settle_budget() else {
        return append_settling_write(retry_stale, sessions, &ctx.input.session_id, message)
            .await
            .map(|_| ())
            .map_err(SettlementWriteError::Failed);
    };
    match tokio::time::timeout(
        left,
        append_settling_write(retry_stale, sessions, &ctx.input.session_id, message),
    )
    .await
    {
        Ok(result) => result.map(|_| ()).map_err(SettlementWriteError::Failed),
        Err(_) => Err(SettlementWriteError::TimedOut),
    }
}

async fn append_settling_write(
    retry_stale: bool,
    sessions: &ServiceRef<SessionService>,
    session_id: &SessionId,
    message: Message,
) -> Result<String, String> {
    if retry_stale {
        append_message_retry_stale(sessions, session_id, message).await
    } else {
        append_message(sessions, session_id, message).await
    }
}

/// 会话服务缺失时的错误说明；会话服务是 Loop 的必需依赖。
pub(in crate::v2::loop_runtime) const SESSION_SERVICE_REQUIRED: &str =
    "session service is required";

/// 取会话写入服务。会话服务是必需依赖：未发布或未声明时按处理失败返回。
pub(in crate::v2::loop_runtime) fn session_service(
    plugin_ctx: &PluginRunContext,
) -> Result<ServiceRef<SessionService>, (LoopErrorReason, String)> {
    plugin_ctx
        .get::<SessionService>()
        .map_err(|error| match error {
            ServiceLookupError::Missing { .. } | ServiceLookupError::Undeclared { .. } => (
                LoopErrorReason::HandlerFailed,
                SESSION_SERVICE_REQUIRED.to_owned(),
            ),
            error => (LoopErrorReason::HandlerFailed, error.to_string()),
        })
}

/// 向会话追加一条消息：先读取当前修订，再以它为预期修订条件写入；成功时返回会话服务给的
/// 回执里这条消息的 `uuid`，失败时返回错误描述。
///
/// 消息的 `uuid` 留空时由会话服务补全，回执里的值就是补全后的那个。
pub(in crate::v2::loop_runtime) async fn append_message(
    sessions: &ServiceRef<SessionService>,
    session_id: &SessionId,
    message: Message,
) -> Result<String, String> {
    append_message_once(sessions, session_id, message)
        .await
        .map_err(|error| error.to_string())
}

/// Retry one optimistic-concurrency failure with a fresh session revision.
///
/// Tool execution has already happened when its result is settled. An unrelated
/// append between the revision read and this append must not turn that completed
/// tool call into a failed turn. Other errors remain failures.
async fn append_message_retry_stale(
    sessions: &ServiceRef<SessionService>,
    session_id: &SessionId,
    message: Message,
) -> Result<String, String> {
    match append_message_once(sessions, session_id, message.clone()).await {
        Err(AppendFailure::StaleRevision) => append_message_once(sessions, session_id, message)
            .await
            .map_err(|error| error.to_string()),
        result => result.map_err(|error| error.to_string()),
    }
}

#[derive(Debug)]
enum AppendFailure {
    StaleRevision,
    Other(String),
}

impl std::fmt::Display for AppendFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::StaleRevision => formatter.write_str("stale session revision"),
            Self::Other(error) => formatter.write_str(error),
        }
    }
}

fn append_failure(error: AppendMessageError) -> AppendFailure {
    match error {
        AppendMessageError::Write(MessageWriteError::StaleRevision { .. }) => {
            AppendFailure::StaleRevision
        }
        error => AppendFailure::Other(format!("{error:?}")),
    }
}

async fn append_message_once(
    sessions: &ServiceRef<SessionService>,
    session_id: &SessionId,
    message: Message,
) -> Result<String, AppendFailure> {
    sessions
        .call_async(|sessions, _| async move {
            let revision = sessions
                .api
                .get_session_messages(session_id, None)
                .map_err(|error| AppendFailure::Other(format!("{error:?}")))?
                .revision;
            sessions
                .api
                .append_message(session_id, message, Some(revision))
                .await
                .map_err(append_failure)
        })
        .await
        .map_err(|error| AppendFailure::Other(error.to_string()))?
        .map(|receipt| receipt.uuid.to_string())
}

/// 模型回复里一个已完成的内容块对应的助手消息，一个内容块一条消息。
/// `message_id` 是这次模型回复的标识，与内容块事件里的 `messageID` 相同；
/// 只有思考、正文和工具调用会写入会话，其他内容块返回 `None`。
pub(in crate::v2::loop_runtime) fn block_message(
    block: &ContentBlock,
    message_id: &str,
) -> Option<Message> {
    let block = match block {
        ContentBlock::Text { text, .. } => MessageBlock::Text { text: text.clone() },
        ContentBlock::Thinking { thinking, .. } => MessageBlock::Thinking {
            thinking: thinking.clone(),
        },
        ContentBlock::ToolUse {
            id, name, input, ..
        } => MessageBlock::ToolUse {
            id: ToolCallId::new(id.clone()),
            name: name.clone(),
            input: input.clone(),
        },
        _ => return None,
    };
    let mut message = conversation_message(Message::Assistant, vec![block]);
    message.head_mut().id = MessageId(message_id.to_owned());
    Some(message)
}

/// 给模型回复块对应的消息挂上本次回复的用量。
///
/// `ModelUsage` 的缓存命中是输入 token 的**子集**，而会话用量契约里的 `input_tokens`
/// 不含缓存命中（上下文估算按 input + cache_creation + cache_read 求和）：不拆开会让
/// 缓存命中被算两次，所以写入前把命中部分从输入里减掉、单独记进 `cache_read`。
pub(in crate::v2::loop_runtime) fn with_usage(mut message: Message, usage: ModelUsage) -> Message {
    if let Some(body) = message.conversation_mut() {
        body.usage = Some(NormalizedTokenUsage {
            input_tokens: usage.input_tokens.saturating_sub(usage.cached_input_tokens),
            output_tokens: usage.output_tokens,
            // OpenAI 兼容协议没有缓存创建口径，缓存命中以外的输入都算普通输入。
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: usage.cached_input_tokens,
        });
    }
    message
}

/// 把模型回复里一个已完成的内容块写入会话，消息带上这次回复的标识 `message_id`；
/// `usage` 只在本次回复的最后一个内容块上给出。
/// 该内容块不需要写入时，什么也不做。
#[allow(
    clippy::too_many_arguments,
    reason = "会话、回复标识、内容块、用量与模型标识一一对应，合成参数结构反而要跨模块传递"
)]
pub(in crate::v2::loop_runtime) async fn append_completed_block(
    sessions: &ServiceRef<SessionService>,
    session_id: &SessionId,
    message_id: &str,
    block: &ContentBlock,
    usage: Option<ModelUsage>,
    stop: Option<&StopReason>,
    (provider_id, model_id): (&str, &str),
) -> Result<(), String> {
    let Some(message) = block_message(block, message_id) else {
        return Ok(());
    };
    let message = match usage {
        Some(usage) => with_usage(message, usage),
        None => message,
    };
    // 只有本次回复的最后一个可写块带停止原因；成功、失败、中止、断流与被重试取代
    // 都要留下可区分的终态，读侧据此决定 finish 是 completed 还是 error。
    let message = match stop {
        Some(reason) => with_stop_reason(message, reason),
        None => message,
    };
    let message = with_model_identity(message, provider_id, model_id);
    append_message(sessions, session_id, message)
        .await
        .map(|_| ())
}

/// 把模型停止原因写到助手消息上；供应方自定义值原样保留。
fn with_stop_reason(mut message: Message, reason: &StopReason) -> Message {
    if let Some(body) = message.conversation_mut() {
        body.stop_reason = Some(finish_name(reason));
    }
    message
}

/// 与调用记录使用相同的模型终止原因；供应方自定义的值不能折叠成 `other`。
fn finish_name(reason: &StopReason) -> String {
    match reason {
        StopReason::EndTurn => "end_turn",
        StopReason::MaxTokens => "max_tokens",
        StopReason::StopSequence => "stop_sequence",
        StopReason::ToolUse => "tool_use",
        StopReason::PauseTurn => "pause_turn",
        StopReason::Compaction => "compaction",
        StopReason::Refusal => "refusal",
        StopReason::ContextWindowExceeded => "context_window_exceeded",
        StopReason::Other(value) => return value.clone(),
        other => return format!("{other:?}"),
    }
    .to_owned()
}

/// 给助手消息挂上产出它的提供方与模型标识：转录落盘时搬进消息体的 `providerId` / `modelId`。
///
/// 空标识不写：没有选定模型（或没有解析结果）时不伪造模型名。
fn with_model_identity(mut message: Message, provider_id: &str, model_id: &str) -> Message {
    if let Some(body) = message.conversation_mut() {
        if !provider_id.is_empty() {
            body.head.meta.insert(
                MODEL_PROVIDER_ID_META_KEY.to_owned(),
                Value::from(provider_id),
            );
        }
        if !model_id.is_empty() {
            body.head
                .meta
                .insert(MODEL_ID_META_KEY.to_owned(), Value::from(model_id));
        }
    }
    message
}

/// 把本轮的工具结果按调用顺序逐条写入会话，一个结果一条消息。
///
/// 运行被取消后，写入受结算时限约束（见 [`append_settling`]）；
/// 时限用完时后面的结果不再写入，每个没有写成的结果各记一条工具执行阶段的错误，
/// 循环继续处理下一个结果并正常返回：超时只会发生在被中止的运行里，这一轮本来就不会成功。
///
/// 会话服务拒绝写入或服务调用出错时立即返回错误，已经写入的结果不回滚；
/// 返回的错误说明里带上出错的工具调用 ID。
pub(in crate::v2::loop_runtime) async fn append_tool_results(
    ctx: &mut LoopContext,
    sessions: &ServiceRef<SessionService>,
    calls: &[ContentBlock],
    results: &[ToolResult],
) -> Result<(), String> {
    for (call, result) in calls.iter().zip(results) {
        let ContentBlock::ToolUse { id, .. } = call else {
            unreachable!("tool calls only contain ToolUse blocks");
        };
        let mut message = tool_result_message(id, result);
        if let Some(attempt) = ctx.internal.recovery_attempt
            && matches!(result, ToolResult::Completed(data) if !data.is_error)
        {
            use core_runtime_services::recovery::{TOOL_RECEIPT_META, tool_receipt};
            let tag = tool_receipt(
                ctx.input.session_id.as_str(),
                &ctx.input.submission_id.to_string(),
                attempt,
                &ctx.input.run_id.to_string(),
                id,
            );
            message
                .head_mut()
                .meta
                .insert(TOOL_RECEIPT_META.to_owned(), Value::String(tag));
        }
        if let Err(error) = append_settling(ctx, sessions, message, true).await {
            let message = format!("tool result {id} was not written: {error}");
            match error {
                SettlementWriteError::TimedOut => {
                    ctx.record_error(
                        ErrorPhase::ToolExecution,
                        LoopErrorReason::HandlerFailed,
                        message,
                    );
                }
                SettlementWriteError::Failed(_) => return Err(message),
            }
        }
    }
    Ok(())
}

/// 一个工具结果对应的工具消息：角色为工具，内容是一个工具结果块。
///
/// 结果带文字时原样写入；没有文字的取消、跳过和结果未知按固定说明写入。
/// 除“已完成”外的结果都标记为出错。
fn tool_result_message(tool_use_id: &str, result: &ToolResult) -> Message {
    let is_error = !matches!(result, ToolResult::Completed(data) if !data.is_error);
    conversation_message(
        Message::Tool,
        vec![MessageBlock::ToolResult {
            tool_use_id: ToolCallId::new(tool_use_id.to_owned()),
            content: Value::String(result_text(result).to_owned()),
            is_error,
        }],
    )
}

/// 一条对话消息：`wrap` 选用消息类型（`Message::User`、`Message::Tool` 等）。标识、UUID 和
/// 时间戳留空，由会话服务在写入时补全。
///
/// 例外是模型回复块对应的助手消息：它们的标识由 Loop 指定（见 [`block_message`]），其余字段仍留空。
/// 追加输入也使用这个构造函数。
pub(in crate::v2::loop_runtime) fn conversation_message(
    wrap: fn(ConversationMessage) -> Message,
    content: Vec<MessageBlock>,
) -> Message {
    wrap(ConversationMessage::new(content))
}

/// 本次运行输入对应的用户消息，只包含输入正文；`origin` 决定它是否带来源标记。
///
/// 类型始终是用户：组装模型请求时按用户消息发送，模型能看到它。
/// 用户提交的输入是一条普通消息；插件生成的输入由 [`system_origin_message`] 标记。
pub(in crate::v2::loop_runtime) fn user_message(text: &str, origin: &InputOrigin) -> Message {
    let message = plain_user_message(text);
    match origin {
        InputOrigin::User => prompt_message(message),
        InputOrigin::System { plugin, kind } => system_origin_message(message, plugin, kind),
    }
}

/// 带上受理编号的用户输入消息。
///
/// 受理回执把受理编号作为这次输入的 `message_id` 交给客户端，客户端据此把后续的助手回复
/// 归到这次输入上。这条消息沿用同一个标识，事件里的消息标识才与回执一致。
pub(in crate::v2::loop_runtime) fn input_message(
    text: &str,
    origin: &InputOrigin,
    submission_id: &str,
) -> Message {
    let mut message = user_message(text, origin);
    message.head_mut().id = MessageId(submission_id.to_owned());
    message
}

/// 核对不确定的写入，只有查无该提交时才能判断确实未写。
fn written_input(
    sessions: &ServiceRef<SessionService>,
    sid: &SessionId,
    expected: &Message,
) -> Result<Option<String>, ()> {
    let view = sessions
        .call(|service, _| service.api.get_session_messages(sid, None))
        .map_err(|_| ())?
        .map_err(|_| ())?;
    let mut found = view
        .messages
        .iter()
        .filter(|message| message.head().id == expected.head().id);
    let Some(saved) = found.next() else {
        return Ok(None);
    };
    let (Message::User(saved), Message::User(expected)) = (saved, expected) else {
        return Err(());
    };
    if found.next().is_some()
        || saved.head.uuid.is_empty()
        || saved.head.is_mute != expected.head.is_mute
        || saved.synthesized != expected.synthesized
        || !matches!(
            (saved.content.as_slice(),expected.content.as_slice()),
            ([MessageBlock::Text{text:saved_text}],[MessageBlock::Text{text:expected_text}])
                if saved_text==expected_text
        )
    {
        return Err(());
    }
    Ok(Some(saved.head.uuid.clone()))
}

/// 用户提交的输入：在消息头里标成真实用户提示，随转录落盘。
///
/// 是否展示、是否作为用户提示处理由外部读取方决定；运行时只记录来源事实，不从内容推断。
fn prompt_message(mut message: Message) -> Message {
    if let Some(body) = message.conversation_mut() {
        body.head
            .meta
            .insert(USER_PROMPT_META_KEY.to_owned(), Value::Bool(true));
    }
    message
}

/// 不带任何标记的用户消息，正文是一段文字。
fn plain_user_message(text: &str) -> Message {
    conversation_message(
        Message::User,
        vec![MessageBlock::Text {
            text: text.to_owned(),
        }],
    )
}

/// 给一条用户消息加上插件生成输入的标记：它是合成的，`meta` 记下来源。
///
/// `synthesized` 标明它不是用户输入的；`meta` 的三个键供客户端、导出工具和监听器识别来源。
fn system_origin_message(mut message: Message, plugin: &str, kind: &str) -> Message {
    if let Some(body) = message.conversation_mut() {
        body.synthesized = true;
        body.head.meta.insert(
            INPUT_ORIGIN_META_KEY.to_owned(),
            Value::String(INPUT_ORIGIN_SYSTEM.to_owned()),
        );
        body.head.meta.insert(
            INPUT_PLUGIN_META_KEY.to_owned(),
            Value::String(plugin.to_owned()),
        );
        body.head.meta.insert(
            INPUT_KIND_META_KEY.to_owned(),
            Value::String(kind.to_owned()),
        );
    }
    message
}

/// 用户中止一次运行后写进会话的终止说明。
pub(in crate::v2::loop_runtime) const INTERRUPTION_NOTICE: &str = "[Request interrupted by user]";

/// 会话消息 `meta` 里标记轮间通知的键：值是 `true`。
///
/// 轮间通知和插件生成的输入都是合成的用户消息，靠 `meta` 里的键区分：通知带这个键，
/// 插件生成的输入带 `inputKind`。
pub const LOOP_NOTICE_META_KEY: &str = "loopNotice";

/// 构造一条轮间通知：一条合成的用户消息，正文是监听器给出的文字，带轮间通知标记。
///
/// 角色是用户，组装模型请求时按用户消息发送，模型能看到它；
/// `synthesized` 标明它不是用户输入的，`meta` 供客户端和导出识别。
fn notice_message(notice: &str) -> Message {
    let mut message = plain_user_message(notice);
    if let Some(body) = message.conversation_mut() {
        body.synthesized = true;
        body.head.meta.insert(
            LOOP_NOTICE_META_KEY.to_owned(),
            Value::String("true".to_owned()),
        );
    }
    message
}

/// 构造终止说明：一条合成的用户消息，带 `agentInterrupted` 标记。
///
/// 类型是用户，组装模型请求时按用户消息发送，与仓内压缩摘要的写法一致；
/// `synthesized` 标明它不是用户输入的，`meta` 供导出和读取会话历史的一方识别。
pub(in crate::v2::loop_runtime) fn interruption_message() -> Message {
    let mut body = ConversationMessage::new(vec![MessageBlock::Text {
        text: INTERRUPTION_NOTICE.to_owned(),
    }]);
    body.synthesized = true;
    // 终止说明只给模型看：会话服务不发布它的消息事件，客户端不会实时收到它。
    body.head.is_mute = true;
    body.head.meta.insert(
        "agentInterrupted".to_owned(),
        Value::String("user".to_owned()),
    );
    Message::User(body)
}

impl LoopEngine {
    // An unstarted queued input and a continuation can both have attempt > 1.
    // Require the journal to corroborate the transcript before skipping a write.
    /// 核验已写入的用户消息和恢复记录，避免重复追加输入。
    fn resume_user_input(
        &self,
        ctx: &mut LoopContext,
        sessions: &ServiceRef<SessionService>,
        expected: &Message,
    ) -> Result<Option<String>, ()> {
        let plugin = self.plugin_ctx.as_ref().ok_or(())?;
        ctx.internal.recovery_attempt = recovery::attempt(plugin, &ctx.input).map_err(|_| ())?;
        if !matches!(ctx.internal.recovery_attempt, Some(n) if n > 1) {
            return Ok(None);
        }
        let view = sessions
            .call(|svc, _| svc.api.get_session_messages(&ctx.input.session_id, None))
            .map_err(|_| ())?
            .map_err(|_| ())?;
        let mut matches = view
            .messages
            .iter()
            .filter(|m| m.head().id == expected.head().id);
        let existing = matches.next();
        if matches.next().is_some() {
            return Err(());
        }
        let (candidate, digest) = match (existing, expected) {
            (Some(Message::User(saved)), Message::User(input)) => {
                let (
                    [MessageBlock::Text { text: saved_text }],
                    [
                        MessageBlock::Text {
                            text: expected_text,
                        },
                    ],
                ) = (saved.content.as_slice(), input.content.as_slice())
                else {
                    return Err(());
                };
                if saved_text != expected_text
                    || saved.head.is_mute != input.head.is_mute
                    || saved.synthesized != input.synthesized
                {
                    return Err(());
                }
                if let Some(pending) = crate::v2::loop_runtime::recovery::approval::pending_call(
                    &view.messages,
                    &saved.head.uuid,
                ) {
                    self.restore_approval(ctx, pending)?;
                    return Ok(Some(saved.head.uuid.clone()));
                }
                let (digest, _) = turn_receipt(&view.messages, &saved.head.uuid).ok_or(())?;
                (Some(saved.head.uuid.clone()), Some(digest))
            }
            (None, _) => (None, None),
            _ => return Err(()),
        };
        with_turn_boundary(TurnBoundary::Verify(digest), || {
            recovery::checkpoint(
                plugin,
                &ctx.input.session_id,
                &ctx.input.submission_id,
                Some(&ctx.input.run_id),
                RecoveryPhase::Running,
            )
        })
        .map_err(|_| ())?;
        Ok(candidate)
    }

    /// 为已完成的轮次登记可恢复的会话边界。
    pub(in crate::v2::loop_runtime) fn stage_turn(&self, ctx: &LoopContext) {
        let Some(plugin) = self.plugin_ctx.as_ref() else {
            return;
        };
        let Some(first) = ctx.internal.first_message_id.as_deref() else {
            return;
        };
        if ctx.blocked()
            || ctx.progress.usage.unknown_requests != 0
            || !ctx.progress.errors.is_empty()
            || ctx.internal.recovery_attempt.is_none()
        {
            return;
        }
        let Ok(service) = session_service(plugin) else {
            return;
        };
        let Ok(Ok(view)) =
            service.call(|svc, _| svc.api.get_session_messages(&ctx.input.session_id, None))
        else {
            return;
        };
        let Some((digest, completed_calls)) = turn_receipt(&view.messages, first) else {
            return;
        };
        let usage = &ctx.progress.usage.known;
        let Ok(turns) = u32::try_from(ctx.progress.turns.len()) else {
            return;
        };
        let point = TurnPoint {
            digest,
            turns,
            tools: usage.tool_calls,
            tokens: usage.prompt_tokens.saturating_add(usage.completion_tokens),
            completed_calls,
        };
        // A missed checkpoint leaves the run non-replayable. The independent
        // permit immediately before the model call is mandatory in either case.
        let _ = with_turn_boundary(TurnBoundary::Prepare(point), || {
            recovery::checkpoint(
                plugin,
                &ctx.input.session_id,
                &ctx.input.submission_id,
                Some(&ctx.input.run_id),
                RecoveryPhase::Waiting,
            )
        });
    }
}

/// 核对每项工具调用都有唯一的成功结果，返回会话摘要和已完成的调用标识。
pub(in crate::v2::loop_runtime) fn turn_receipt(
    messages: &[Message],
    first: &str,
) -> Option<(String, Vec<String>)> {
    use std::collections::BTreeSet;
    let start = messages.iter().position(|m| m.head().uuid == first)?;
    if first.is_empty() || !matches!(messages[start], Message::User(_)) {
        return None;
    }
    let mut pending = BTreeSet::new();
    let mut completed = BTreeSet::new();
    for message in &messages[start + 1..] {
        match message {
            Message::Assistant(a) if !a.is_api_error => {
                for block in &a.content {
                    if let MessageBlock::ToolUse { id, .. } = block {
                        let id = id.as_str().to_owned();
                        if completed.contains(&id) || !pending.insert(id) {
                            return None;
                        }
                    }
                }
            }
            Message::Tool(t) => {
                for block in &t.content {
                    let MessageBlock::ToolResult {
                        tool_use_id,
                        is_error: false,
                        ..
                    } = block
                    else {
                        return None;
                    };
                    let id = tool_use_id.as_str().to_owned();
                    if !pending.remove(&id) || !completed.insert(id) {
                        return None;
                    }
                }
            }
            // Context assembly writes date, environment and steer attachments.
            // Their persisted identity and content are covered by the digest.
            Message::Attachment(_) => {}
            _ => return None,
        }
    }
    if !pending.is_empty() {
        return None;
    }
    Some((
        transcript_digest(messages)?,
        completed.into_iter().collect(),
    ))
}

/// 对恢复校验涉及的消息字段生成摘要。
pub(in crate::v2::loop_runtime) fn transcript_digest(messages: &[Message]) -> Option<String> {
    let mut rows = Vec::with_capacity(messages.len());
    for message in messages {
        let head = message.head();
        if !head.is_persist || head.uuid.is_empty() {
            return None;
        }
        let (role, extra) = match message {
            Message::User(_) => ("user", None),
            Message::Assistant(_) => ("assistant", None),
            Message::System(_) => ("system", None),
            Message::Tool(_) => ("tool", None),
            Message::Attachment(a) => ("attachment", Some((&a.subtype, &a.content))),
            Message::Extension(a) => ("extension", Some((&a.subtype, &a.content))),
            Message::CompactBoundary(_) => ("compact", None),
            Message::RevertBoundary(_) => ("revert", None),
        };
        rows.push((
            role,
            &head.uuid,
            &head.id.0,
            head.is_mute,
            &head.meta,
            message.blocks(),
            extra,
        ));
    }
    TurnPoint::digest(&rows)
}

#[cfg(test)]
#[path = "../../../../tests/unit/v2/loop_runtime/session_messages.rs"]
mod session_messages;
