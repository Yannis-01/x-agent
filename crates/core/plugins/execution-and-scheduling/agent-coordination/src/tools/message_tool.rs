//! 投递工具：`SendMessage`。
//!
//! 入参是 `{ team_name, recipient, message, sender? }`（拒绝未知字段）。执行体取可信调用方、交给
//! [`AgentTeam`] 端口，成功载荷是 `{"success": true, "recipient_name"}`。
//!
//! 三条边界要说清楚：
//!
//! - **收件人必须在册**：`recipient` 必须是团队名册里的成员名；人类用户（`user`）与任何不在册的
//!   名字都被拒绝（`member_not_found`），且**不写邮箱**——写进一个没人读的目录只会让调用方以为
//!   投递成功。
//! - **只投递纯文本**：本工具不接受结构化协议消息（关闭请求、任务分派走各自的路径），`message`
//!   原样作为正文。
//! - **成功只表示落盘**：`success` 不表示收件人已经读过或已经动手。
//!
//! 失败一律 [`ToolBodyOutput::Denied`]：`code` 是契约错误码，`reason` 是按码查表的固定句子
//! （见 `crate::tools::denial_reason`），上游原文永远不进入载荷。
//!
//! [`AgentTeam`]: agent_coordination_contracts::team::AgentTeam

use std::sync::Arc;

use agent_coordination_contracts::subagent::CallerContext;
use agent_coordination_contracts::team::{AgentTeam, SendMessageRequest};
use serde::Deserialize;
use serde_json::{Value, json};
use tool_execution_contracts::{
    ToolBodyOutput, ToolDefinition, ToolEffect, ToolExecution, ToolExecutionMode, ToolRawOutput,
    ToolResult, ToolRuntimeError,
};

use crate::tools::{SEND_MESSAGE_TOOL, denied, parse_arguments, tool_caller, tool_name};

/// 工具描述：写给模型看的一句能力说明，不含实现细节与本机信息。
const DESCRIPTION: &str = "Send a plain-text message to a member of your team. The recipient must be on the team roster; the message is written to its mailbox and the member reads it on its next turn.";

/// 接受的字段：只写字段名，不引用取值。
const EXPECTED_FIELDS: &str = "the team name, the recipient, the message and the optional sender";

/// `SendMessage` 的输入。
///
/// `deny_unknown_fields` 让拼错的字段当场失败，而不是被静默忽略：一个被忽略的 `recipient` 会让
/// 调用方以为消息已经投给了某个人。
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SendMessageInput {
    /// 目标团队名。
    pub team_name: String,
    /// 收件人名；必须是团队名册里的成员名。
    pub recipient: String,
    /// 消息正文（纯文本）。
    pub message: String,
    /// 发送者名；`None` 表示按人类用户（`user`）记名。
    pub sender: Option<String>,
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
/// - 执行模式是 [`ToolExecutionMode::Exclusive`]：邮箱分片的 `seq` 是"该分片已有最大序号 + 1"，
///   分配它需要**单写者**。两个并发的投递会读到同一个最大序号、各自写入同一个 `seq`，而游标按
///   `last_read_seq` 判读，重复的 `seq` 会让一条消息在"已读"之后仍然出现（或永远读不到）。分片
///   之外没有跨进程锁，因此这条不变量由工具运行时**串行执行**来保证——与 `TeamCreate` 同一口径；
/// - effect 是 [`ToolEffect::Mutating`]：一次投递会往邮箱分片追加一条记录；
/// - 团队端口只被捕获一次，执行体按调用克隆 `Arc`，因此注册一次即可服务任意多次调用。
///
/// 失败约定：只有定义本身不合法（名称或 schema）才返回 [`ToolRuntimeError`]；输入错误留给已注册的
/// 校验器。
pub fn send_message_definition(
    team: Arc<dyn AgentTeam>,
) -> Result<ToolDefinition, ToolRuntimeError> {
    Ok(ToolDefinition::new(
        tool_name(SEND_MESSAGE_TOOL),
        DESCRIPTION,
        input_schema(),
        Vec::new(),
        Some(Arc::new(|_| Ok(ToolExecutionMode::Exclusive))),
        Arc::new(move |execution| {
            let team = Arc::clone(&team);
            Box::pin(async move { execute(team.as_ref(), execution).await })
        }),
        Arc::new(describe_output),
    )?
    .with_effect(ToolEffect::Mutating)
    .with_validate_input(Arc::new(|arguments| parse(arguments).map(|_| ()))))
}

/// 输入 schema：三个必填字段 + 一个可选发送者，并且拒绝未声明的字段。
fn input_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["team_name", "recipient", "message"],
        "properties": {
            "team_name": {"type": "string", "minLength": 1},
            "recipient": {"type": "string", "minLength": 1},
            "message": {"type": "string", "minLength": 1},
            "sender": {"type": "string", "minLength": 1}
        }
    })
}

/// 执行体：解析入参 → 取可信调用方 → 交给团队端口投递。
///
/// 调用方身份随请求一起交给端口（[`SendMessageRequest::caller`]），由端口校验"只有本团队的 leader
/// 或成员可以投递"。模型给出的 `sender` 只决定消息记在谁名下，不能代替身份：没有这条校验，任何
/// 会话都能往别人的团队邮箱里塞正文。
async fn execute(
    team: &dyn AgentTeam,
    execution: ToolExecution,
) -> Result<ToolBodyOutput, ToolRuntimeError> {
    let input = parse(execution.prepared().effective_arguments())?;
    let caller = tool_caller(SEND_MESSAGE_TOOL, execution.prepared().context())?;
    let request = SendMessageRequest {
        team_name: input.team_name,
        recipient_name: input.recipient,
        message: input.message,
        sender_name: input.sender,
        caller: CallerContext {
            session_id: caller.session_id,
            agent_id: caller.agent_id,
            agent_type: None,
        },
    };
    match team.send_message(request).await {
        Ok(result) => Ok(ToolBodyOutput::Produced(ToolRawOutput::new(json!({
            "success": result.success,
            "recipient_name": result.recipient_name,
        })))),
        Err(error) => Ok(denied(error.code())),
    }
}

/// 把投递载荷物化成模型可读的一段文本，同时保留结构化值。
fn describe_output(raw: &ToolRawOutput) -> Result<ToolResult, ToolRuntimeError> {
    let value = raw.value();
    let content = match value.get("recipient_name").and_then(Value::as_str) {
        Some(recipient) => format!("the message was written to the mailbox of {recipient}"),
        None => "the message was delivered".to_owned(),
    };
    Ok(ToolResult {
        content,
        structured: Some(value.clone()),
        truncated: false,
        is_error: false,
    })
}
