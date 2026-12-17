//! `Teammate` 工具：在既有团队里派生一个成员。
//!
//! 入参是 `{ team_name, member_name, prompt }`（必填，拒绝未知字段）。执行体把请求交给
//! [`AgentTeam::create_member`] 端口，载荷是成员标识、成员代理标识、识别色、固定形态 `member`
//! 与**本轮**任务编号。成员会话、身份指针与第一轮工作都在端口内部；工具不判断、不降级。
//!
//! 拆分备注（2026-12-16）：本工具是原合并 `Agent` 工具的团队分支——入参与载荷、固定文案
//! （`"the teammate joined the team and starts its first round"`）逐字段沿用；`Agent` 工具归
//! `subagent` 插件后不再接受团队参数。
//!
//! # 失败约定
//!
//! 入参不合法或调用方身份不完整时返回 [`ToolRuntimeError`]（这属于调用错误，不是业务拒绝）；
//! 派生失败一律返回 [`ToolBodyOutput::Denied`]：`code` 是 [`crate::team`] 对外错误的稳定错误码，
//! `reason` 是按码查表的固定句子。
//!
//! [`AgentTeam::create_member`]: agent_team_contracts::team::AgentTeam::create_member

use std::sync::Arc;

use agent_team_contracts::team::{AgentTeam, CreateMemberRequest, MemberInfo};
use serde::Deserialize;
use serde_json::{Value, json};
use subagent_contracts::CallerContext;
use tool_execution_contracts::{
    ToolBodyOutput, ToolDefinition, ToolEffect, ToolExecution, ToolExecutionMode, ToolRawOutput,
    ToolResult, ToolRuntimeError,
};

use crate::tools::{TEAMMATE_TOOL, denied, parse_arguments, tool_caller, tool_name};

const DESCRIPTION: &str = "Spawn a teammate in your team to work on a task in its own session. The teammate joins the roster, reports back through the team mailbox, and stays available for further rounds.";

/// 入参解析失败时的字段集合说明：只引用字段名，不引用取值。
const EXPECTED_FIELDS: &str = "the team name, the member name and the prompt";

/// `Teammate` 工具的输入。
///
/// `deny_unknown_fields` 让拼错的字段当场失败，而不是被静默忽略。
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TeammateInput {
    /// 目标团队名。
    pub team_name: String,
    /// 成员名：团队内唯一，同时是邮箱目录名。
    pub member_name: String,
    /// 这一轮的任务说明：作为成员首轮的 prompt 提交。
    pub prompt: String,
}

/// 解析并校验工具入参。
///
/// 失败约定：字段缺失、类型不符或多出未知字段都返回 [`ToolRuntimeError::InvalidInput`]；它同时
/// 被注册成 schema 校验器，模型侧与运行时侧看到的是同一条判定。
pub fn parse(arguments: &Value) -> Result<TeammateInput, ToolRuntimeError> {
    parse_arguments(TEAMMATE_TOOL, arguments, EXPECTED_FIELDS)
}

/// 构造 `Teammate` 工具的定义。
///
/// - 执行模式是 [`ToolExecutionMode::Parallel`]：沿用原 `Agent` 工具两分支的口径——成员之间的
///   运行彼此独立，工具也没有共享的宿主状态；
/// - effect 是 [`ToolEffect::Mutating`]：一次派生会建会话、写名册；
/// - `team` 只在这里被捕获一次，执行体按调用克隆 `Arc`，因此注册一次即可服务任意多次调用。
///
/// 失败约定：只有定义本身不合法（名称或 schema）才返回 [`ToolRuntimeError`]；输入错误留给
/// [`parse`] 与注册的校验器。
pub fn teammate_definition(team: Arc<dyn AgentTeam>) -> Result<ToolDefinition, ToolRuntimeError> {
    Ok(ToolDefinition::new(
        tool_name(TEAMMATE_TOOL),
        DESCRIPTION,
        input_schema(),
        Vec::new(),
        Some(Arc::new(|_| Ok(ToolExecutionMode::Parallel))),
        Arc::new(move |execution| {
            let team = Arc::clone(&team);
            Box::pin(async move { execute(team.as_ref(), execution).await })
        }),
        Arc::new(describe_output),
    )?
    .with_effect(ToolEffect::Mutating)
    .with_validate_input(Arc::new(|arguments| parse(arguments).map(|_| ()))))
}

/// 工具的输入 schema：三个必填字段，并且拒绝未声明的字段。
fn input_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["team_name", "member_name", "prompt"],
        "properties": {
            "team_name": {"type": "string", "minLength": 1},
            "member_name": {"type": "string", "minLength": 1},
            "prompt": {"type": "string", "minLength": 1}
        }
    })
}

/// 执行体：解析入参 → 取可信调用方 → 派生成员。
///
/// 调用方身份来自宿主铸造的 `TrustedCaller`，原样写进 [`CreateMemberRequest::caller`]，由团队
/// 端口做 leader 归属校验。
///
/// 失败约定：入参不合法或调用方身份不完整时返回 [`ToolRuntimeError`]（这属于调用错误，不是业务
/// 拒绝）；派生失败一律转成 [`ToolBodyOutput::Denied`]，由宿主按普通工具结果交回模型。
async fn execute(
    team: &dyn AgentTeam,
    execution: ToolExecution,
) -> Result<ToolBodyOutput, ToolRuntimeError> {
    let input = parse(execution.prepared().effective_arguments())?;
    let caller = tool_caller(TEAMMATE_TOOL, execution.prepared().context())?;
    let request = CreateMemberRequest {
        team_name: input.team_name,
        member_name: input.member_name,
        task_prompt: input.prompt,
        model: None,
        cwd: None,
        force_plan: false,
        permission_mode: None,
        caller: CallerContext {
            session_id: caller.session_id,
            agent_id: caller.agent_id,
            // 调用方类型不由工具声明：它是派发链路的身份，不是这次请求的路由提示。
            agent_type: None,
        },
    };
    match team.create_member(request).await {
        Ok(member) => Ok(ToolBodyOutput::Produced(ToolRawOutput::new(
            member_payload(&member),
        ))),
        Err(error) => Ok(denied(error.code())),
    }
}

/// 把一次成员派生结果投影成工具载荷：成员标识、成员代理标识、识别色、固定形态 `member` 与
/// **本轮**任务编号。
///
/// 成员轮次按轮登记（`LifecycleLayer` 在 `run_agent` 受理之后登记），因此这里的 `task_id` 是最近
/// 一轮的编号；任务运行时不可用或登记被拒时为 `null`。
fn member_payload(member: &MemberInfo) -> Value {
    json!({
        "member_id": member.member_id,
        "member_agent_id": member.member_agent_id.as_str(),
        "color": member.color,
        "form": "member",
        "task_id": member.task_id.as_ref().map(|id| id.as_str()),
    })
}

/// 把载荷物化成模型可读的一段文本，同时保留结构化值。
fn describe_output(raw: &ToolRawOutput) -> Result<ToolResult, ToolRuntimeError> {
    let value = raw.value();
    let content = if value.get("form").and_then(Value::as_str) == Some("member") {
        "the teammate joined the team and starts its first round".to_owned()
    } else {
        "the request could not be completed".to_owned()
    };
    Ok(ToolResult {
        content,
        structured: Some(value.clone()),
        truncated: false,
        is_error: false,
    })
}
