//! goal 的两个模型工具：`get_goal` 与 `update_goal`（设计 8.1 节）。
//!
//! 模型通过这两个工具查看目标、声明完成、请求暂停。创建、恢复、修改、清除目标只有用户能做，
//! 所以这里没有 `create_goal`，`update_goal` 也只接受 `complete` 和 `paused` 两个状态。
//!
//! 两个工具都通过 goal 的业务接口读写目标，所以它们与 `/goal` 命令、HTTP 接口的行为一致（设计
//! 9.1 节）。工具的会话标识取自宿主铸造的可信调用方，不从模型给的参数里取。
//!
//! # 返回与拒绝
//!
//! 成功时返回 `{"goal": <目标>, "usage": {...}}`，`usage` 是预算、已用和剩余额度，模型据此知道还剩
//! 多少预算。会话里没有目标时 `goal` 是 `null`。
//!
//! 业务上被拒绝时返回 [`ToolBodyOutput::Denied`]：`code` 是稳定的错误码，`reason` 是按错误码查表
//! 得到的固定句子（[`failure_text`]）。上游错误的原文可能含本机路径，不进入工具的返回内容。
//!
//! # 工具不能判断自己是不是在子代理会话里
//!
//! 工具执行接口只暴露调用方的会话标识和代理标识，没有父代理的信息，所以设计 8.1.3 节要求的
//! “子代理会话里调用时返回错误”在这里无法实现。实际的保护有两层：工具名单的隐藏（在组装模型
//! 请求之前去掉这两个工具），以及续推判断的第一项（子代理会话不续推、不改目标）。工具在子代理
//! 会话里被调用时，它读写的是子代理会话自己的目标；子代理会话通常没有目标，`update_goal` 返回
//! `no_goal`，不做任何修改。

use std::sync::Arc;

use context_management_contracts::SessionId;
use serde_json::{Value, json};
use tool_execution_contracts::{
    ToolBodyOutput, ToolDefinition, ToolEffect, ToolExecution, ToolName, ToolRawOutput,
    ToolRuntimeError,
};

use crate::goal::service::{GoalError, GoalService};
use crate::goal::state::{Goal, GoalAction, Rejection};
use crate::goal::store::StoreError;
use crate::goal::wire::to_wire;

/// 查看当前目标的工具名。
pub const GET_GOAL_TOOL: &str = "get_goal";

/// 声明完成或请求暂停的工具名。
pub const UPDATE_GOAL_TOOL: &str = "update_goal";

/// `get_goal` 的描述：写给模型看的能力说明。
const GET_DESCRIPTION: &str = "Return the current goal of this session with its token budget, usage and latest evaluation. Returns a null goal when the session has no goal.";

/// `update_goal` 的描述：写给模型看的能力说明。
const UPDATE_DESCRIPTION: &str = "Update the status of the current goal. Use status \"complete\" only when an evidence-based check confirms the goal is fully met; the claim is evaluated when the run ends. Use status \"paused\" with a short, non-empty reason only when the remaining work cannot be completed without the user.";

/// 一次工具调用在业务上被拒绝：一个稳定的错误码和它对应的固定文案。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToolFailure {
    /// 稳定的错误码，模型和调用方按它判断原因。
    pub code: &'static str,
    /// 按错误码查表得到的固定句子。
    pub reason: &'static str,
}

/// 错误码：会话里没有目标。
pub const NO_GOAL: &str = "no_goal";
/// 错误码：目标不是进行中，不能改它的状态。
pub const NOT_ACTIVE: &str = "not_active";
/// 错误码：请求暂停但没有给出理由。
pub const PAUSE_REASON_REQUIRED: &str = "pause_reason_required";
/// 错误码：写入时发现目标已经被改过。
pub const GOAL_CHANGED: &str = "goal_changed";
/// 错误码：`status` 不是 `complete` 或 `paused`。
pub const INVALID_STATUS: &str = "invalid_status";
/// 错误码：读写目标失败。
pub const STORE_FAILED: &str = "store_failed";

/// 错误码对应的固定文案。
///
/// 每个错误码有自己的一句文案，互不相同：调用方按码断言，模型按文案知道该怎么做。文案里没有
/// 上游错误的原文。
pub fn failure_text(code: &str) -> &'static str {
    match code {
        NO_GOAL => "There is no goal in this session.",
        NOT_ACTIVE => "The goal is not active, so its status cannot be changed.",
        PAUSE_REASON_REQUIRED => "A non-empty reason is required to pause the goal.",
        GOAL_CHANGED => {
            "The goal changed while it was being updated. Nothing was written; read it again."
        }
        INVALID_STATUS => "Unknown status. Use \"complete\" or \"paused\".",
        STORE_FAILED => "The goal could not be saved.",
        _ => "The goal request could not be completed.",
    }
}

fn failure(code: &'static str) -> ToolFailure {
    ToolFailure {
        code,
        reason: failure_text(code),
    }
}

/// 查看会话的当前目标与预算情况。
///
/// 没有目标时成功返回，`goal` 是 `null`。读取失败时返回 `store_failed`。
pub async fn execute_get_goal(
    service: &GoalService,
    session: &SessionId,
) -> Result<Value, ToolFailure> {
    let goal = match service.get(session).await {
        Ok(goal) => goal,
        Err(_) => return Err(failure(STORE_FAILED)),
    };
    Ok(goal_value(goal.as_ref()))
}

/// 声明目标完成，或者请求暂停。
///
/// `status` 是 `complete` 或 `paused`，其余返回 `invalid_status`。请求暂停必须带非空的理由
/// （`reason`），否则返回 `pause_reason_required`。
///
/// 写入流程见设计 5.4.2 节：读出目标并核对它的版本号，在内存里做状态迁移，写入，再重读确认。
/// 这几步里目标被别人改过时返回 `goal_changed`，不写入。
pub async fn execute_update_goal(
    service: &GoalService,
    session: &SessionId,
    status: &str,
    reason: Option<&str>,
) -> Result<Value, ToolFailure> {
    let action = match status {
        "complete" => GoalAction::DeclareComplete,
        "paused" => {
            let reason = reason.unwrap_or_default().trim();
            if reason.is_empty() {
                return Err(failure(PAUSE_REASON_REQUIRED));
            }
            GoalAction::RequestPause {
                reason: reason.to_owned(),
            }
        }
        _ => return Err(failure(INVALID_STATUS)),
    };
    // 读出目标并记下它的版本号：写入时核对目标还是这个版本。
    let goal = match service.get(session).await {
        Ok(goal) => goal,
        Err(_) => return Err(failure(STORE_FAILED)),
    };
    let Some(goal) = goal else {
        return Err(failure(NO_GOAL));
    };
    // 声明完成和请求暂停只对进行中的目标成立：这一点由状态迁移判断，工具不另外检查。
    let updated = match service
        .mark_model_update(session, goal.revision, action)
        .await
    {
        Ok(goal) => goal,
        // 目标被别人改过：读取之后、写入之前版本号变了，或者写入之后被覆盖。
        Err(GoalError::Rejected(Rejection::Stale))
        | Err(GoalError::Store(StoreError::Overwritten)) => return Err(failure(GOAL_CHANGED)),
        // 操作对目标当前的状态不成立，例如目标已经不是进行中。
        Err(GoalError::Rejected(_)) => return Err(failure(NOT_ACTIVE)),
        Err(_) => return Err(failure(STORE_FAILED)),
    };
    let mut value = goal_value(Some(&updated));
    if status == "complete" {
        // 设计 8.4 节：告诉模型接下来会发生什么。
        value["hint"] = json!(COMPLETE_HINT);
    }
    Ok(value)
}

/// `update_goal(complete)` 成功时附给模型的一句提示。
const COMPLETE_HINT: &str = "The goal is now marked as complete and waits for an evaluation when this run ends. Before you finish this turn, tell the user what you did and what is still unverified.";

/// 工具返回的内容：目标（没有时为 `null`）和预算情况。
///
/// `goal` 是目标的对外格式。`usage` 的数值是整数：token 数和秒数不是小数。没有目标时 `usage`
/// 的各项都是 `null`。
fn goal_value(goal: Option<&Goal>) -> Value {
    let usage = match goal {
        Some(goal) => json!({
            "timeUsedSeconds": goal.time_used_seconds,
            "tokensUsed": goal.tokens_used,
            "tokenBudget": goal.token_budget,
            "remainingTokens": remaining_tokens(goal),
        }),
        None => json!({
            "timeUsedSeconds": Value::Null,
            "tokensUsed": Value::Null,
            "tokenBudget": Value::Null,
            "remainingTokens": Value::Null,
        }),
    };
    json!({
        "goal": goal.map(to_wire),
        "usage": usage,
    })
}

/// 剩余额度：预算减去已用，已用多于预算时为 0。没有预算时为 `null`。
fn remaining_tokens(goal: &Goal) -> Value {
    match goal.token_budget {
        Some(budget) => json!(budget.saturating_sub(goal.tokens_used)),
        None => Value::Null,
    }
}

/// 构造 `get_goal` 的工具定义。
///
/// 执行模式由运行时决定，这里是只读的。
pub fn get_goal_definition(service: Arc<GoalService>) -> Result<ToolDefinition, ToolRuntimeError> {
    let service = Arc::clone(&service);
    Ok(ToolDefinition::new(
        tool_name(GET_GOAL_TOOL)?,
        GET_DESCRIPTION,
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {}
        }),
        Vec::new(),
        None,
        Arc::new(move |execution| {
            let service = Arc::clone(&service);
            Box::pin(async move {
                let session = caller_session(&execution)?;
                Ok(execute_get_goal(service.as_ref(), &session)
                    .await
                    .map_or_else(denied, produced))
            })
        }),
        Arc::new(describe_output),
    )?
    .with_effect(ToolEffect::ReadOnly))
}

/// 构造 `update_goal` 的工具定义。
///
/// 入参在执行之前先按 schema 校验：`status` 必填，取值只有 `complete` 和 `paused`；未声明的字段
/// 被拒绝。
pub fn update_goal_definition(
    service: Arc<GoalService>,
) -> Result<ToolDefinition, ToolRuntimeError> {
    let service = Arc::clone(&service);
    Ok(ToolDefinition::new(
        tool_name(UPDATE_GOAL_TOOL)?,
        UPDATE_DESCRIPTION,
        update_input_schema(),
        Vec::new(),
        None,
        Arc::new(move |execution| {
            let service = Arc::clone(&service);
            Box::pin(async move {
                let session = caller_session(&execution)?;
                let arguments = execution.prepared().effective_arguments();
                let (status, reason) = parse_update(arguments)?;
                Ok(
                    execute_update_goal(service.as_ref(), &session, status, reason)
                        .await
                        .map_or_else(denied, produced),
                )
            })
        }),
        Arc::new(describe_output),
    )?
    .with_validate_input(Arc::new(|arguments| parse_update(arguments).map(|_| ()))))
}

/// `update_goal` 的输入 schema（设计 8.1 节）。
fn update_input_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["status"],
        "properties": {
            "status": {"type": "string", "enum": ["complete", "paused"]},
            "reason": {"type": "string"}
        }
    })
}

/// 解析 `update_goal` 的入参。
///
/// 只引用字段名，不引用取值：工具参数可能含提示词，不能出现在错误文案里。暂停理由是否为空
/// 留给执行函数判断（那是业务上的拒绝，不是入参格式错误）。
fn parse_update(arguments: &Value) -> Result<(&str, Option<&str>), ToolRuntimeError> {
    let invalid =
        || invalid_input("expected status (\"complete\" or \"paused\") and the optional reason");
    let Some(object) = arguments.as_object() else {
        return Err(invalid());
    };
    let unknown = object.keys().any(|key| key != "status" && key != "reason");
    if unknown {
        return Err(invalid_input(
            "expected status and reason only: unknown field",
        ));
    }
    let Some(status) = object.get("status").and_then(Value::as_str) else {
        return Err(invalid());
    };
    if status != "complete" && status != "paused" {
        return Err(invalid());
    }
    let reason = match object.get("reason") {
        None | Some(Value::Null) => None,
        Some(Value::String(reason)) => Some(reason.as_str()),
        Some(_) => return Err(invalid()),
    };
    Ok((status, reason))
}

/// 入参不符合 schema 时的错误：只写期望的字段，不写出错的取值。
fn invalid_input(detail: &'static str) -> ToolRuntimeError {
    ToolRuntimeError::InvalidInput {
        name: ToolName::new(UPDATE_GOAL_TOOL).expect("the constant tool name is valid"),
        detail: detail.to_owned(),
    }
}

/// 调用方所在的会话：取自宿主铸造的可信调用方，不从模型的参数里取。
fn caller_session(execution: &ToolExecution) -> Result<SessionId, ToolRuntimeError> {
    let session = execution
        .prepared()
        .context()
        .access()
        .caller()
        .session_id();
    if session.is_empty() {
        // 调用方身份不完整属于调用错误，不是业务上的拒绝。
        return Err(ToolRuntimeError::InvalidInput {
            name: execution.prepared().call().name.clone(),
            detail: "the trusted caller identity has no session".to_owned(),
        });
    }
    Ok(session.clone())
}

/// 把一次业务上的拒绝转成工具输出。
fn denied(failure: ToolFailure) -> ToolBodyOutput {
    ToolBodyOutput::Denied {
        reason: failure.reason.to_owned(),
        code: Some(failure.code.to_owned()),
    }
}

/// 把一次成功的返回内容转成工具输出。
fn produced(value: Value) -> ToolBodyOutput {
    ToolBodyOutput::Produced(ToolRawOutput::new(value))
}

/// 把工具的返回内容写成给模型看的一段文本，同时保留结构化的值。
///
/// 模型主要读这段文本，所以它要带上模型接下来工作需要的内容：目标文本、状态、已用与剩余的
/// 预算，以及最近一次评估的结论和理由（如果有）。`update_goal(complete)` 的提示也放在这里：模型
/// 调用工具之后读到的就是它。
fn describe_output(
    raw: &ToolRawOutput,
) -> Result<tool_execution_contracts::ToolResult, ToolRuntimeError> {
    let value = raw.value();
    let goal = &value["goal"];
    let content = if goal.is_null() {
        failure_text(NO_GOAL).to_owned()
    } else {
        let mut lines = Vec::new();
        lines.push(format!("The goal is {}.", text(&goal["status"], "unknown")));
        lines.push(format!("Objective: {}", text(&goal["objective"], "")));
        lines.push(format!(
            "Tokens used: {}; budget: {}; remaining: {}.",
            text(&value["usage"]["tokensUsed"], "0"),
            optional(&value["usage"]["tokenBudget"]),
            optional(&value["usage"]["remainingTokens"]),
        ));
        lines.push(format!(
            "Time used: {} seconds.",
            text(&value["usage"]["timeUsedSeconds"], "0")
        ));
        if let Some(result) = goal["latestEvaluation"]["result"].as_str() {
            lines.push(format!(
                "Latest evaluation: {result}. Reason: {}",
                text(&goal["latestEvaluation"]["reason"], "")
            ));
        }
        if let Some(hint) = value["hint"].as_str() {
            lines.push(hint.to_owned());
        }
        lines.join("\n")
    };
    Ok(tool_execution_contracts::ToolResult {
        content,
        structured: Some(value.clone()),
        truncated: false,
        is_error: false,
    })
}

/// 一个字段的文本形式：字符串原样输出，其余（数值）按 JSON 的写法；缺字段时用 `fallback`。
fn text(value: &Value, fallback: &str) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => fallback.to_owned(),
        other => other.to_string(),
    }
}

/// 一个可选数值的写法：没有时写 `unlimited`。
fn optional(value: &Value) -> String {
    if value.is_null() {
        "unlimited".to_owned()
    } else {
        value.to_string()
    }
}

/// 用常量名构造工具名。
fn tool_name(name: &'static str) -> Result<ToolName, ToolRuntimeError> {
    ToolName::new(name)
}
