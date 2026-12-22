//! 工具注册：`Agent` 与 `SendMessage` 两个定义。
//!
//! 派发能力以工具的形式暴露给模型：`Agent` 派发子代理；`SendMessage` 给既有子代理投递消息
//! （运行中排队、已收场唤醒）。两者恒注册，不读任何特性开关。每个工具的定义都按同一套形状
//! 交付：拒绝未知字段的 serde 入参、同一份 schema 校验器、以及只返回"成功载荷或结构化拒绝"
//! 的执行体。
//!
//! # 错误码到固定文案
//!
//! 工具对外**从不**转发上游的错误原文：`Denied` 的 `reason` 是按 [`SubagentError::code`]
//! 查 `denial_reason` 得到的固定句子，`code` 是那个稳定错误码。上游 `detail` 可能带本机路径，
//! 它只留在进程内错误对象里。两个工具共用这一张表，因此同一个错误码在任何工具里都得到同一句
//! 固定文案（团队侧工具用同一张表，拆分后两侧文案不会漂移）。
//!
//! # 原因码
//!
//! `runtime` 与 `task` 两个类别背后可能是完全不同的故障（建会话失败、Loop 建不出来、模型请求
//! 失败、任务登记被拒……）。只给类别时调用方看到的都是同一句“运行失败”，无从判断下一步。
//! 因此 [`denial_reason_for`] 在固定句子之后追加 [`SubagentError::cause`] 给出的**稳定原因码**
//! （例如 `agent.runtime.session_create_failed`）：原因码只由标识组成，和 `detail` 不是一回事；
//! 自由文本、提示词与本机路径仍然不出进程。
//!
//! # 调用方身份
//!
//! 身份只来自宿主铸造的 `TrustedCaller`（[`crate::context::CallerView`]），不从模型 JSON 取；
//! `tool_caller` 是两个工具共用的取值点。
//!
//! [`SubagentError::code`]: subagent_contracts::SubagentError::code

pub mod agent_tool;
pub mod message_tool;

use serde::de::DeserializeOwned;
use serde_json::Value;
use subagent_contracts::SubagentError;
use tool_execution_contracts::{
    ToolBodyOutput, ToolCallContext, ToolName, ToolRuntimeError, ToolSourceId,
};

use crate::context::CallerView;

/// 派发工具的注册名。
///
/// 定义层的工具裁剪（C-3）按同一个名字判断要不要把派发工具补进子代理的白名单、以及定义是否已经
/// 明确禁用派发，两处名字必须一致：改这里就要同步改 `subagent::definition` 的常量。
pub(crate) const AGENT_TOOL: &str = "Agent";

/// 投递工具的注册名。
pub(crate) const SEND_MESSAGE_TOOL: &str = "SendMessage";

/// 本插件的工具来源标识：注册到工具运行时时用于归属与诊断。
///
/// 来源标识的构造收在一处：装配只为这一代取一次，四个工具共用同一个来源。
pub(crate) fn tool_source_id() -> Result<ToolSourceId, ToolRuntimeError> {
    ToolSourceId::new(crate::PLUGIN_ID)
}

/// 用固定注册名构造 [`ToolName`]。
///
/// 注册名都是本模块的常量，构造失败只可能是常量写错（空名或重复），因此这里是断言而不是错误分支；
/// 需要向上报告的地方用 [`ToolName::new`] 直接返回值。
pub(crate) fn tool_name(name: &'static str) -> ToolName {
    ToolName::new(name).expect("the constant tool name is valid")
}

/// 从工具调用上下文取可信调用方。
///
/// 身份只来自 `context.access().caller()`：模型可以伪造字段，伪造不了授权域内的调用方对象。调用方
/// 不完整属于**调用错误**（[`ToolRuntimeError::InvalidInput`]），不是业务拒绝：它不该变成一条交回
/// 模型重试的 `Denied`。
pub(crate) fn tool_caller(
    tool: &'static str,
    context: &ToolCallContext,
) -> Result<CallerView, ToolRuntimeError> {
    CallerView::from_tool_context(context).map_err(|error| ToolRuntimeError::InvalidInput {
        name: tool_name(tool),
        detail: format!(
            "the trusted caller identity is incomplete ({})",
            error.code()
        ),
    })
}

/// 解析并校验工具入参。
///
/// 字段名与期望结构可以出现在错误文案里（它们是标识，不是值）；**取值**永远不出现：缺字段与未知
/// 字段用 serde 的原话，这两类提示只引用字段名；类型/取值不符则改写成一句固定说明——serde 会对这类
/// 错误原样引用出错的值，而工具参数可能含提示词。
///
/// `expected` 是"这个工具接受哪些字段"的固定描述，只写字段名。
pub(crate) fn parse_arguments<T: DeserializeOwned>(
    tool: &'static str,
    arguments: &Value,
    expected: &'static str,
) -> Result<T, ToolRuntimeError> {
    serde_json::from_value(arguments.clone()).map_err(|error| {
        let message = error.to_string();
        // 只有“字段集合”类错误可以原样转发：它们的文案里只有字段名。
        let detail = if message.starts_with("missing field") || message.starts_with("unknown field")
        {
            format!("expected {expected} only: {message}")
        } else {
            format!("the arguments do not match the schema: expected {expected} with their declared types")
        };
        ToolRuntimeError::InvalidInput {
            name: tool_name(tool),
            detail,
        }
    })
}

/// 构造一次结构化拒绝：`reason` 是按错误码查表的固定句子，`code` 是那个稳定错误码。
pub(crate) fn denied(code: &str) -> ToolBodyOutput {
    ToolBodyOutput::Denied {
        reason: denial_reason(code).to_owned(),
        code: Some(code.to_owned()),
    }
}

/// 构造一次结构化拒绝：文案取 [`denial_reason_for`]，因此带得上可外传的原因码。
pub(crate) fn denied_error(error: &SubagentError) -> ToolBodyOutput {
    ToolBodyOutput::Denied {
        reason: denial_reason_for(error),
        code: Some(error.code().to_owned()),
    }
}

/// 拒绝文案：固定句子，失败原因可外传时追加稳定原因码。
///
/// 原因码放在句末括号里，与固定句子用空格分开；`code` 仍是类别码，调用方按类别分支不会因为
/// 原因码变化而失效。同一个错误码因此可能给出不同句子——类别说明“哪一类失败”，原因码说明
/// “具体为什么”，这正是调用方区分“该重试”与“该改参数”所缺的信息。
pub(crate) fn denial_reason_for(error: &SubagentError) -> String {
    match error.cause() {
        Some(cause) => format!("{} ({cause})", denial_reason(error.code())),
        None => denial_reason(error.code()).to_owned(),
    }
}

/// 错误码 → 固定拒绝文案。
///
/// 文案只描述**调用方该怎么做**，不含上游原文：同一错误码在任何上游原因下都给同一句话，调用方与
/// 回归测试因此可以按码断言。每句话彼此不同（同一句话对应两个码会让调用方分不清结论）；未在表里的
/// 码（上游新增变体）落到最后一句兜底。
pub(crate) fn denial_reason(code: &str) -> &'static str {
    match code {
        "missing_field" => "the request is missing a required field",
        "agent_type_not_found" => "the requested subagent type was not found",
        "agent_mode_not_subagent" => "the requested agent type cannot be used as a subagent",
        "catalogue_unavailable" => "the subagent catalogue is unavailable",
        "nested_depth_exceeded" => "the nested subagent depth limit was exceeded",
        "concurrency_exceeded" => "too many subagents are already running for this session",
        "instance_limit" => {
            "the agent runtime is at its instance limit, so another agent cannot start now; \
             do not keep retrying, finish the task yourself or report the limit to the caller"
        }
        "nested_async_subagent_not_allowed" => "a nested subagent cannot run in the background",
        "silent_requires_async" => {
            "silent dispatch requires an asynchronous run mode (background or fork)"
        }
        "background_unavailable" => "background execution is unavailable in this host",
        "inherit_fork_not_interactive" => "inherited subagents require an interactive session",
        "session_not_found" => "the parent session was not found",
        "agent_not_found" => "the subagent was not found",
        "session_record_missing" => "the dispatch record of the subagent is gone",
        "not_owner" => "the caller does not own this agent or team",
        "team_not_found" => "the team was not found",
        "team_exists" => "the session already leads a team; disband it before creating another",
        "members_still_active" => {
            "the team still has active members; close or terminate them first"
        }
        "member_not_found" => "the member is not on the team roster",
        "member_exists" => "a member with that name is already on the team",
        "feature_disabled" => "the team feature is disabled in this host",
        "archive" => "the team archive operation failed",
        "archive_corrupt" => "the team archive is corrupt",
        "mailbox_write_failed" => "the message could not be written to the mailbox",
        "mailbox_read" => "the mailbox could not be read",
        "invalid_mode" => "the requested permission mode is not supported",
        "unsupported_runtime" => "this host cannot provide the requested runtime location",
        "meta" => "the session metadata operation failed",
        "runtime" => "the agent run failed",
        "task" => "the task operation failed",
        "unsupported_model_alias" => "the model alias of the agent type is not supported yet",
        "approval_unavailable" => "the approval service is unavailable",
        "cancelled" => "the operation was cancelled",
        "internal" => "the coordination layer failed",
        _ => "the request could not be completed",
    }
}
