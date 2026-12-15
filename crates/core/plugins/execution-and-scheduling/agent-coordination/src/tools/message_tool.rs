//! 投递工具：`SendMessage`。
//!
//! 入参是 `{ team_name?, recipient, message, sender? }`（拒绝未知字段）。收件人可以是一个团队
//! 成员，也可以是一个**既有子代理**——两者共用同一个工具，按是否给出 `team_name` 分流：
//!
//! - **团队路径**（给了 `team_name`）：走团队邮箱。收件人必须是团队名册里的成员名；人类用户
//!   （`user`）与任何不在册的名字都被拒绝（`member_not_found`），且**不写邮箱**——写进一个没人
//!   读的目录只会让调用方以为投递成功。成功载荷是 `{"success": true, "recipient_name"}`。
//! - **子代理路径**（省略 `team_name`）：走子代理端口，收件人按**子代理标识**定位（定义名与
//!   注册名都不是唯一地址，不参与路由）。子代理正在运行就排队到当前 Run 的下一轮，已经收场则
//!   开新一轮；成功载荷额外带 `form` 与 `queued`。
//!
//! 三条边界要说清楚：
//!
//! - **收件人必须存在**：团队路径看名册，子代理路径看派发台账；解析不到一律结构化拒绝，且
//!   不写任何东西。
//! - **只投递纯文本**：本工具不接受结构化协议消息（关闭请求、任务分派走各自的路径），`message`
//!   原样作为正文。
//! - **成功只表示受理**：团队路径的 `success` 不表示收件人已经读过；子代理路径的 `success`
//!   不表示这一轮已经跑完，只表示输入已经被运行时受理。
//!
//! 失败一律 [`ToolBodyOutput::Denied`]：`code` 是契约错误码，`reason` 是按码查表的固定句子
//! （见 `crate::tools::denial_reason`），上游原文永远不进入载荷。
//!
//! [`AgentTeam`]: agent_coordination_contracts::team::AgentTeam

use std::sync::Arc;

use agent_coordination_contracts::subagent::{
    CallerContext, Subagent, SubagentMessageResult, SubagentTask,
};
use agent_coordination_contracts::team::{AgentTeam, SendMessageRequest};
use serde::Deserialize;
use serde_json::{Value, json};
use tool_execution_contracts::{
    ToolBodyOutput, ToolDefinition, ToolEffect, ToolExecution, ToolExecutionMode, ToolRawOutput,
    ToolResult, ToolRuntimeError,
};

use crate::tools::{SEND_MESSAGE_TOOL, denied, parse_arguments, tool_caller, tool_name};

/// 工具描述：写给模型看的一句能力说明，不含实现细节与本机信息。
const DESCRIPTION: &str = "Send a plain-text message to a teammate or to a subagent you dispatched earlier. Address a teammate with the team name and its roster name; address a subagent by its id and leave the team name out. A running subagent queues the message for its next round; a finished one is woken up with it.";

/// 接受的字段：只写字段名，不引用取值。
const EXPECTED_FIELDS: &str =
    "the optional team name, the recipient, the message and the optional sender";

/// `sender` 只对团队路径有意义时的固定说明。
///
/// 子代理路径没有“记在谁名下”的概念：静默忽略会让调用方以为消息带了署名。
const SENDER_REQUIRES_TEAM: &str =
    "sender applies to team delivery only; omit it when addressing a subagent";

/// `SendMessage` 的输入。
///
/// `deny_unknown_fields` 让拼错的字段当场失败，而不是被静默忽略：一个被忽略的 `recipient` 会让
/// 调用方以为消息已经投给了某个人。
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SendMessageInput {
    /// 目标团队名；给出时走团队邮箱，省略时收件人按子代理解析。
    pub team_name: Option<String>,
    /// 收件人：团队名册里的成员名，或既有子代理的标识。
    pub recipient: String,
    /// 消息正文（纯文本）。
    pub message: String,
    /// 发送者名；`None` 表示按人类用户（`user`）记名。只对团队路径生效。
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
/// - effect 是 [`ToolEffect::Mutating`]：一次投递会往邮箱分片追加一条记录，或向子代理提交一轮
///   输入；
/// - 两个端口都只被捕获一次，执行体按调用克隆 `Arc`，因此注册一次即可服务任意多次调用。
///
/// 失败约定：只有定义本身不合法（名称或 schema）才返回 [`ToolRuntimeError`]；输入错误留给已注册的
/// 校验器。
pub fn send_message_definition(
    team: Arc<dyn AgentTeam>,
    subagent: Arc<dyn Subagent>,
) -> Result<ToolDefinition, ToolRuntimeError> {
    Ok(ToolDefinition::new(
        tool_name(SEND_MESSAGE_TOOL),
        DESCRIPTION,
        input_schema(),
        Vec::new(),
        Some(Arc::new(|_| Ok(ToolExecutionMode::Exclusive))),
        Arc::new(move |execution| {
            let team = Arc::clone(&team);
            let subagent = Arc::clone(&subagent);
            Box::pin(async move { execute(team.as_ref(), subagent.as_ref(), execution).await })
        }),
        Arc::new(describe_output),
    )?
    .with_effect(ToolEffect::Mutating)
    .with_validate_input(Arc::new(|arguments| parse(arguments).map(|_| ()))))
}

/// 输入 schema：两个必填字段 + 两个可选路由字段，并且拒绝未声明的字段。
fn input_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["recipient", "message"],
        "properties": {
            "team_name": {"type": "string", "minLength": 1},
            "recipient": {"type": "string", "minLength": 1},
            "message": {"type": "string", "minLength": 1},
            "sender": {"type": "string", "minLength": 1}
        }
    })
}

/// 执行体：解析入参 → 取可信调用方 → 按 `team_name` 分流。
///
/// 调用方身份随请求一起交给端口：团队路径由端口校验"只有本团队的 leader 或成员可以投递"，
/// 子代理路径用它定位父会话的派发台账。模型给出的 `sender` 只决定团队消息记在谁名下，不能代替
/// 身份：没有这条校验，任何会话都能往别人的团队邮箱里塞正文。
async fn execute(
    team: &dyn AgentTeam,
    subagent: &dyn Subagent,
    execution: ToolExecution,
) -> Result<ToolBodyOutput, ToolRuntimeError> {
    let input = parse(execution.prepared().effective_arguments())?;
    let caller = tool_caller(SEND_MESSAGE_TOOL, execution.prepared().context())?;
    match input.team_name {
        Some(team_name) => {
            let request = SendMessageRequest {
                team_name,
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
        // 团队路径以外的分支不接受 `sender`：它没有可记名的邮箱，静默忽略会让调用方误以为
        // 消息带了署名。
        None if input.sender.is_some() => Err(ToolRuntimeError::InvalidInput {
            name: tool_name(SEND_MESSAGE_TOOL),
            detail: SENDER_REQUIRES_TEAM.to_owned(),
        }),
        None => deliver_to_subagent(subagent, &caller, &input).await,
    }
}

/// 子代理路径：在调用方会话的派发台账里按**子代理标识**定位收件人，再把输入交给端口。
///
/// 只认标识：定义名/注册名都不是唯一地址（同一类型的子代理可以重名），投给"某个 reviewer"
/// 表达不了"刚才那个 reviewer"。调用方从 `Agent` 工具的返回值里拿到的就是标识。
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
        Err(error) => return Ok(denied(error.code())),
    };
    let Some(task) = tasks
        .iter()
        .find(|task| task.agent_id.as_str() == input.recipient)
    else {
        return Ok(denied("agent_not_found"));
    };
    match subagent
        .send_message(&caller.session_id, &task.agent_id, &input.message)
        .await
    {
        Ok(result) => Ok(ToolBodyOutput::Produced(ToolRawOutput::new(
            subagent_payload(task, &result),
        ))),
        Err(error) => Ok(denied(error.code())),
    }
}

/// 子代理路径的成功载荷：标识、任务描述、固定形态与是否排队。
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
    let content = match value.get("form").and_then(Value::as_str) {
        // 子代理路径：排队与唤醒是两种不同的后续，模型据此决定要不要等。
        Some("subagent") => match value.get("queued").and_then(Value::as_bool) {
            Some(true) => "the message was queued for the subagent's next round".to_owned(),
            _ => "the subagent was woken up with the message".to_owned(),
        },
        _ => match value.get("recipient_name").and_then(Value::as_str) {
            Some(recipient) => format!("the message was written to the mailbox of {recipient}"),
            None => "the message was delivered".to_owned(),
        },
    };
    Ok(ToolResult {
        content,
        structured: Some(value.clone()),
        truncated: false,
        is_error: false,
    })
}
