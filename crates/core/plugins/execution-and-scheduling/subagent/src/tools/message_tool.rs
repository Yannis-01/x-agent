//! `SendMessage` 工具：给既有子代理投递一条纯文本消息。
//!
//! 入参是 `{ recipient, message }`（拒绝未知字段）。收件人按**子代理标识**定位（定义名、
//! 展示名与任务描述都不是唯一地址，同一类型的子代理可以重名）；调用方从 `Agent` 工具的返回
//! 值里拿到的就是标识。
//! 运行中的子代理把消息排队到下一轮，已收场的子代理被这条消息唤醒开新一轮。
//!
//! 注册形态（2026-12-16 拆分）：本工具归 `subagent` 插件并**恒注册**——派发与消息是本插件的
//! 自身能力，不读任何特性开关（原合并工具只在团队开关打开时注册，是双分支工具的产物）。
//! 团队邮箱的投递由 `agent_team` 插件的 `TeamMessage` 工具承载。
//!
//! 失败约定：入参不合法或调用方身份不完整时返回 [`ToolRuntimeError`]（这属于调用错误，不是
//! 业务拒绝）；台账读取与端口拒绝一律按稳定错误码转成 [`ToolBodyOutput::Denied`]，由宿主按
//! 普通工具结果交回模型。可外传的原因码随文案一起给出（`runtime`/`task` 两类会细分到
//! `agent.runtime.*`、`session.*`、`task.*`），调用方因此知道是台账、唤醒还是提交失败。

use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};
use subagent_contracts::subagent::{Subagent, SubagentMessageResult, SubagentTask};
use tool_execution_contracts::{
    ToolBodyOutput, ToolDefinition, ToolExecution, ToolExecutionMode, ToolRawOutput, ToolResult,
    ToolRuntimeError,
};

use crate::tools::{
    SEND_MESSAGE_TOOL, denied, denied_error, parse_arguments, tool_caller, tool_name,
};

const DESCRIPTION: &str = "Send a plain-text message to a subagent you dispatched earlier, addressed by the agent_id returned by the Agent tool. A running subagent queues the message for its next round; a finished one is woken up with it.";

/// `SendMessage` 接受的字段：只写字段名，不引用取值。
const EXPECTED_FIELDS: &str = "the recipient and the message";

/// 收件人不在调用方派发台账时的固定拒绝句。
///
/// 最常见的原因是模型把 `Agent` 的展示名或任务描述当成了投递地址；`recipient` 必须是
/// `Agent` 工具返回的 `agent_id`。
const UNKNOWN_RECIPIENT_REASON: &str = "the subagent was not found; recipient must be the agent_id returned by the Agent tool, not a name or description";

/// `SendMessage` 的输入。
///
/// `deny_unknown_fields` 让拼错的字段当场失败，而不是被静默忽略：一个被忽略的 `recipient` 会让
/// 调用方以为消息已经投给了某个人。
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SendMessageInput {
    /// 收件人：既有子代理的标识。
    pub recipient: String,
    /// 消息正文（纯文本）。
    pub message: String,
}

/// 解析并校验 `SendMessage` 的入参。
///
/// 失败约定：字段缺失、类型不符或多出未知字段都返回 [`ToolRuntimeError::InvalidInput`]；它同时被
/// 注册成 schema 校验器，模型侧与运行时侧看到的是同一条判定。
pub fn parse(arguments: &Value) -> Result<SendMessageInput, ToolRuntimeError> {
    parse_arguments(SEND_MESSAGE_TOOL, arguments, EXPECTED_FIELDS)
}

/// 构造 `SendMessage` 工具的定义。
///
/// - 执行模式保持 [`ToolExecutionMode::Exclusive`]：原合并工具在邮箱分片的单写者不变量下
///   串行执行；拆分后子代理路径没有共享写者，保守沿用同一口径，后续放宽为 `Parallel` 是纯
///   优化；
/// - effect 是 `Mutating`：一次投递会向子代理提交一轮输入；
/// - 端口只被捕获一次，执行体按调用克隆 `Arc`，因此注册一次即可服务任意多次调用。
///
/// 失败约定：只有定义本身不合法（名称或 schema）才返回 [`ToolRuntimeError`]；输入错误留给已注册的
/// 校验器。
pub fn send_message_definition(
    subagent: Arc<dyn Subagent>,
) -> Result<ToolDefinition, ToolRuntimeError> {
    Ok(ToolDefinition::new(
        tool_name(SEND_MESSAGE_TOOL),
        DESCRIPTION,
        input_schema(),
        Vec::new(),
        Some(Arc::new(|_| Ok(ToolExecutionMode::Exclusive))),
        Arc::new(move |execution| {
            let subagent = Arc::clone(&subagent);
            Box::pin(async move { execute(subagent.as_ref(), execution).await })
        }),
        Arc::new(describe_output),
    )?
    .with_effect(tool_execution_contracts::ToolEffect::Mutating)
    .with_validate_input(Arc::new(|arguments| parse(arguments).map(|_| ()))))
}

/// 输入 schema：两个必填字段，并且拒绝未声明的字段。
fn input_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["recipient", "message"],
        "properties": {
            "recipient": {
                "type": "string",
                "minLength": 1,
                "description": "The subagent's agent_id returned by the Agent tool; not its name or description."
            },
            "message": {
                "type": "string",
                "minLength": 1,
                "description": "The plain-text message to deliver."
            }
        }
    })
}

/// 执行体：解析入参 → 取可信调用方 → 投递。
///
/// 调用方身份随请求一起交给端口：端口用它定位父会话的派发台账。
async fn execute(
    subagent: &dyn Subagent,
    execution: ToolExecution,
) -> Result<ToolBodyOutput, ToolRuntimeError> {
    let input = parse(execution.prepared().effective_arguments())?;
    let caller = tool_caller(SEND_MESSAGE_TOOL, execution.prepared().context())?;
    deliver_to_subagent(subagent, &caller, &input).await
}

/// 子代理路径：在调用方会话的派发台账里按**子代理标识**定位收件人，再把输入交给端口。
///
/// 只认标识：定义名、展示名与任务描述都不是唯一地址（同一类型的子代理可以重名），投给
/// "某个 reviewer" 表达不了"刚才那个 reviewer"。调用方从 `Agent` 工具的返回值里拿到的就是
/// 标识。
///
/// 失败约定：台账读取失败按端口错误码拒绝；标识不在该父会话的台账里返回 `agent_not_found`；
/// 端口拒绝（`Pending` 记录、运行时不受理）同样按错误码拒绝。
async fn deliver_to_subagent(
    subagent: &dyn Subagent,
    caller: &crate::context::CallerView,
    input: &SendMessageInput,
) -> Result<ToolBodyOutput, ToolRuntimeError> {
    let tasks = match subagent.list_subagents(&caller.session_id).await {
        Ok(tasks) => tasks,
        Err(error) => return Ok(denied_error(&error)),
    };
    let Some(task) = tasks
        .iter()
        .find(|task| task.agent_id.as_str() == input.recipient)
    else {
        return Ok(ToolBodyOutput::Denied {
            reason: UNKNOWN_RECIPIENT_REASON.to_owned(),
            code: Some("agent_not_found".to_owned()),
        });
    };
    match subagent
        .send_message(&caller.session_id, &task.agent_id, &input.message)
        .await
    {
        Ok(result) => Ok(ToolBodyOutput::Produced(ToolRawOutput::new(
            subagent_payload(task, &result),
        ))),
        Err(error) => Ok(denied_error(&error)),
    }
}

/// 成功载荷：标识、任务描述、固定形态与是否排队。
///
/// 描述只用于展示（它不唯一，不参与路由）；`agent_id` 才是这次投递的地址。
fn subagent_payload(task: &SubagentTask, result: &SubagentMessageResult) -> Value {
    json!({
        "success": true,
        "agent_id": task.agent_id.as_str(),
        "description": task.description,
        "form": "subagent",
        "queued": result.queued,
    })
}

/// 把投递载荷物化成模型可读的一段文本，同时保留结构化值。
fn describe_output(raw: &ToolRawOutput) -> Result<ToolResult, ToolRuntimeError> {
    let value = raw.value();
    // 排队与唤醒是两种不同的后续，模型据此决定要不要等。
    let content = match value.get("queued").and_then(Value::as_bool) {
        Some(true) => "the message was queued for the subagent's next round".to_owned(),
        _ => "the subagent was woken up with the message".to_owned(),
    };
    Ok(ToolResult {
        content,
        structured: Some(value.clone()),
        truncated: false,
        is_error: false,
    })
}
