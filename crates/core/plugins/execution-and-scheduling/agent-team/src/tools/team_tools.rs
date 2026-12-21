//! 团队工具：`TeamCreate` 与 `TeamDelete`。
//!
//! 两个工具都是普通工具定义：入参是一个拒绝未知字段的小结构，执行体取可信调用方、交给
//! [`AgentTeam`] 端口，再把结果投影成"成功载荷或结构化拒绝"。
//!
//! - `TeamCreate { name, description? }`：成功载荷 `{"team_name", "revision"}`。团队名冲突不是错误
//!   （实现生成唯一名），因此调用方必须使用载荷里的实际团队名；同一会话已有团队时才拒绝。
//! - `TeamDelete { team_name }`：成功载荷 `{"deleted": true}`。解散要等活跃成员收场，因此失败可能
//!   是"仍有活跃成员"（`members_still_active`），调用方应逐个关闭或终止成员，而不是重试解散。
//!
//! 失败一律 [`ToolBodyOutput::Denied`]：`code` 是契约错误码，`reason` 是按码查表的固定句子
//! （见 `crate::tools::denial_reason`），上游原文永远不进入载荷。
//!
//! [`AgentTeam`]: agent_team_contracts::team::AgentTeam

use std::sync::Arc;

use agent_team_contracts::team::{AgentTeam, AllowedPath, CreateTeamRequest};
use serde::Deserialize;
use serde_json::{Value, json};
use tool_execution_contracts::{
    ToolBodyOutput, ToolDefinition, ToolEffect, ToolExecution, ToolExecutionMode, ToolRawOutput,
    ToolResult, ToolRuntimeError,
};

use crate::team::parse_teammate_mode;
use crate::tools::{
    TEAM_CREATE_TOOL, TEAM_DELETE_TOOL, denied, parse_arguments, tool_caller, tool_name,
};

/// `TeamCreate` 的工具描述：写给模型看的一句能力说明，不含实现细节与本机信息。
const CREATE_DESCRIPTION: &str = "Create a team led by the current session. A session leads at most one team; the payload carries the actual team name, which may differ from the requested one when the name is taken.";

/// `TeamDelete` 的工具描述。
const DELETE_DESCRIPTION: &str = "Disband a team led by the current session. Every member must have no work in flight; the team directory and its archive are deleted and cannot be restored.";

/// `TeamCreate` 接受的字段：只写字段名，不引用取值。
const CREATE_FIELDS: &str =
    "the name, the optional description, the optional teammate_mode and the optional allowed_paths";

/// `TeamDelete` 接受的字段。
const DELETE_FIELDS: &str = "the team name";

/// `TeamCreate` 的输入。
///
/// `deny_unknown_fields` 让拼错的字段当场失败，而不是被静默忽略：一个被忽略的 `description` 会让
/// 调用方以为团队描述已经落盘。
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TeamCreateInput {
    /// 请求的团队名；实现会规整并在冲突时生成唯一名。
    pub name: String,
    /// 团队描述；`None` 表示没有描述。
    pub description: Option<String>,
    /// 成员运行模式；`None` 表示按默认值 `auto`。
    ///
    /// 保留原始字符串而不是直接反序列化成枚举：命令行习惯的 `in-process` 与契约写法
    /// `in_process` 都要接受，取值校验统一交给 [`crate::team::parse_teammate_mode`]。
    pub teammate_mode: Option<String>,
    /// 成员可访问的路径；字符串等价于全部能力，对象显式给出能力。
    #[serde(default)]
    pub allowed_paths: Vec<AllowedPath>,
}

/// `TeamDelete` 的输入。
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TeamDeleteInput {
    /// 目标团队名。
    pub team_name: String,
}

/// 解析并校验 `TeamCreate` 的入参。
///
/// 失败约定：字段缺失、类型不符或多出未知字段都返回 [`ToolRuntimeError::InvalidInput`]；它同时被
/// 注册成 schema 校验器，模型侧与运行时侧看到的是同一条判定。
pub fn parse_create(arguments: &Value) -> Result<TeamCreateInput, ToolRuntimeError> {
    let input: TeamCreateInput = parse_arguments(TEAM_CREATE_TOOL, arguments, CREATE_FIELDS)?;
    // 模式取值在入参校验阶段就拒绝：建队之后再报错会留下一个已经落盘的团队。
    if let Some(raw) = input.teammate_mode.as_deref() {
        parse_teammate_mode(raw).map_err(|error| ToolRuntimeError::InvalidInput {
            name: tool_name(TEAM_CREATE_TOOL),
            detail: format!("{error}"),
        })?;
    }
    Ok(input)
}

/// 解析并校验 `TeamDelete` 的入参；失败约定同 [`parse_create`]。
pub fn parse_delete(arguments: &Value) -> Result<TeamDeleteInput, ToolRuntimeError> {
    parse_arguments(TEAM_DELETE_TOOL, arguments, DELETE_FIELDS)
}

/// 构造 `TeamCreate` 工具的定义。
///
/// - 执行模式是 [`ToolExecutionMode::Exclusive`]：建队要写"一个会话至多一支团队"这条**会话级唯一
///   性不变量**（先扫描档案确认没有既有团队，再落盘）。两个并行的建队调用会同时读到"没有团队"，
///   各自写出一个目录，因此这一步必须独占执行；
/// - effect 是 [`ToolEffect::Mutating`]：一次建队会写团队目录与档案；
/// - 团队端口只被捕获一次，执行体按调用克隆 `Arc`，因此注册一次即可服务任意多次调用。
///
/// 失败约定：只有定义本身不合法（名称或 schema）才返回 [`ToolRuntimeError`]；输入错误留给
/// 已注册的校验器。
pub fn create_definition(team: Arc<dyn AgentTeam>) -> Result<ToolDefinition, ToolRuntimeError> {
    Ok(ToolDefinition::new(
        tool_name(TEAM_CREATE_TOOL),
        CREATE_DESCRIPTION,
        create_schema(),
        Vec::new(),
        Some(Arc::new(|_| Ok(ToolExecutionMode::Exclusive))),
        Arc::new(move |execution| {
            let team = Arc::clone(&team);
            Box::pin(async move { execute_create(team.as_ref(), execution).await })
        }),
        Arc::new(describe_created),
    )?
    .with_effect(ToolEffect::Mutating)
    .with_validate_input(Arc::new(|arguments| parse_create(arguments).map(|_| ()))))
}

/// 构造 `TeamDelete` 工具的定义；形状与失败约定同 [`create_definition`]。
pub fn delete_definition(team: Arc<dyn AgentTeam>) -> Result<ToolDefinition, ToolRuntimeError> {
    Ok(ToolDefinition::new(
        tool_name(TEAM_DELETE_TOOL),
        DELETE_DESCRIPTION,
        delete_schema(),
        Vec::new(),
        Some(Arc::new(|_| Ok(ToolExecutionMode::Parallel))),
        Arc::new(move |execution| {
            let team = Arc::clone(&team);
            Box::pin(async move { execute_delete(team.as_ref(), execution).await })
        }),
        Arc::new(describe_deleted),
    )?
    .with_effect(ToolEffect::Mutating)
    .with_validate_input(Arc::new(|arguments| parse_delete(arguments).map(|_| ()))))
}

/// `TeamCreate` 的输入 schema：一个必填字段 + 两个可选字段，并且拒绝未声明的字段。
fn create_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["name"],
        "properties": {
            "name": {"type": "string", "minLength": 1},
            "description": {"type": "string"},
            "teammate_mode": {
                "type": "string",
                "enum": ["auto", "in-process", "tmux", "iterm2"],
                "description": "How teammates run: auto detects tmux or iTerm2 split panes, in-process keeps them in this process, tmux and iterm2 request a split pane explicitly."
            },
            "allowed_paths": {
                "type": "array",
                "description": "Paths that teammates may access. A string allows Read, Edit and Write; an object selects capabilities explicitly.",
                "items": {
                    "oneOf": [
                        {"type": "string", "minLength": 1},
                        {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["path"],
                            "properties": {
                                "path": {"type": "string", "minLength": 1},
                                "capabilities": {
                                    "type": "array",
                                    "items": {"type": "string", "enum": ["read", "edit", "write"]}
                                }
                            }
                        }
                    ]
                }
            }
        }
    })
}

/// `TeamDelete` 的输入 schema：一个必填字段，并且拒绝未声明的字段。
fn delete_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["team_name"],
        "properties": {
            "team_name": {"type": "string", "minLength": 1}
        }
    })
}

/// `TeamCreate` 的执行体：解析入参 → 取可信调用方 → 建队。
///
/// leader 会话与 leader 代理标识都来自可信调用方，而不是模型 JSON。
async fn execute_create(
    team: &dyn AgentTeam,
    execution: ToolExecution,
) -> Result<ToolBodyOutput, ToolRuntimeError> {
    let input = parse_create(execution.prepared().effective_arguments())?;
    let caller = tool_caller(TEAM_CREATE_TOOL, execution.prepared().context())?;
    let teammate_mode = input
        .teammate_mode
        .as_deref()
        .map(parse_teammate_mode)
        .transpose()
        .map_err(|error| ToolRuntimeError::InvalidInput {
            name: tool_name(TEAM_CREATE_TOOL),
            detail: format!("{error}"),
        })?;
    let request = CreateTeamRequest {
        name: input.name,
        description: input.description,
        session_id: caller.session_id,
        leader_agent_id: caller.agent_id,
        teammate_mode,
        allowed_paths: input.allowed_paths,
    };
    match team.create_team(request).await {
        Ok(info) => Ok(ToolBodyOutput::Produced(ToolRawOutput::new(json!({
            "team_name": info.name,
            "revision": info.revision,
        })))),
        Err(error) => Ok(denied(error.code())),
    }
}

/// `TeamDelete` 的执行体：解析入参 → 取可信调用方 → 解散该会话自己的团队。
async fn execute_delete(
    team: &dyn AgentTeam,
    execution: ToolExecution,
) -> Result<ToolBodyOutput, ToolRuntimeError> {
    let input = parse_delete(execution.prepared().effective_arguments())?;
    let caller = tool_caller(TEAM_DELETE_TOOL, execution.prepared().context())?;
    match team
        .disband_team(&input.team_name, &caller.session_id)
        .await
    {
        Ok(()) => Ok(ToolBodyOutput::Produced(ToolRawOutput::new(
            json!({ "deleted": true }),
        ))),
        Err(error) => Ok(denied(error.code())),
    }
}

/// 把建队载荷物化成模型可读的一段文本，同时保留结构化值。
fn describe_created(raw: &ToolRawOutput) -> Result<ToolResult, ToolRuntimeError> {
    let value = raw.value();
    let content = match value.get("team_name").and_then(Value::as_str) {
        Some(name) => format!("the team {name} was created"),
        None => "the team was created".to_owned(),
    };
    Ok(ToolResult {
        content,
        structured: Some(value.clone()),
        truncated: false,
        is_error: false,
    })
}

/// 把解散载荷物化成模型可读的一段文本，同时保留结构化值。
fn describe_deleted(raw: &ToolRawOutput) -> Result<ToolResult, ToolRuntimeError> {
    let value = raw.value();
    Ok(ToolResult {
        content: "the team was disbanded and its directory was deleted".to_owned(),
        structured: Some(value.clone()),
        truncated: false,
        is_error: false,
    })
}
