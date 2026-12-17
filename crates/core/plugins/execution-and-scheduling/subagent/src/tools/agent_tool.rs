//! `Agent` 工具：派发一个子代理。
//!
//! 入参是 `{ description, prompt }` 必填加可选路由字段（`subagent_type`、`run_in_background`、
//! `inherit_context`、`name`；拒绝未知字段）。执行体把请求交给 [`Subagent::dispatch`] 端口，载荷
//! `{"agent_id", "form", "content", "task_id"}`。派发路由、门控、执行形态与结果结算都在
//! [`Subagent`] 内部；工具不判断、不降级。
//!
//! 注册形态（2026-12-16 拆分）：本工具归 `subagent` 插件并**恒注册**。原合并工具的团队分支
//! （`team_name` + `member_name` 派生成员）由 `agent_team` 插件的 `Teammate` 工具承载；本工具
//! 的 schema 已去掉这两个字段，`deny_unknown_fields` 让旧式团队字段调用在 schema 校验即被
//! 拒绝——不静默忽略、也不改道派发。
//!
//! # 失败约定
//!
//! 入参不合法或调用方身份不完整时返回 [`ToolRuntimeError`]（这属于调用错误，不是业务拒绝）；
//! 派发失败一律返回 [`ToolBodyOutput::Denied`]：`code` 是 [`crate::subagent`] 对外错误的稳定错误码，
//! `reason` 是按码查表的固定句子（见 [`crate::tools`] 的映射表）。
//!
//! [`Subagent`]: subagent_contracts::subagent::Subagent

use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};
use subagent_contracts::ToolCallRef;
use subagent_contracts::subagent::{
    CallerContext, DispatchInput, DispatchResult, RunMode, Subagent,
};
use tool_execution_contracts::{
    ToolBodyOutput, ToolDefinition, ToolEffect, ToolExecution, ToolExecutionMode, ToolRawOutput,
    ToolResult, ToolRuntimeError,
};

use crate::tools::{AGENT_TOOL, denial_reason, parse_arguments, tool_caller, tool_name};

const DESCRIPTION: &str = concat!(
    "Launch one subagent in its own session. Omit subagent_type for general-purpose work. ",
    "Only use a named type if it is known to be registered. When asked for multiple independent ",
    "agents, briefly tell the user the plan, then issue one Agent call per agent together in the ",
    "same response. Keep each prompt focused and concise. Use synchronous calls when you need ",
    "their answers in this turn. Set run_in_background for work that may outlive the turn."
);

/// 入参解析失败时的字段集合说明：只引用字段名，不引用取值。
const EXPECTED_FIELDS: &str = "description, prompt and the optional routing fields";

/// `Agent` 工具的输入。
///
/// 只有 `description` 与 `prompt` 必填；其余字段都是路由提示，缺省时由派发层按默认规则决定。
/// `deny_unknown_fields` 让拼错的字段当场失败，而不是被静默忽略——一个被忽略的
/// `run_in_background` 会让调用方以为子代理在后台跑，实际上父回合被阻塞。
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentToolInput {
    /// 任务描述：用于列表展示与结果通知的简短说明。
    pub description: String,
    /// 任务说明：目标、输入、边界与验收标准。
    pub prompt: String,
    /// 请求的代理类型；`None` 表示使用通用代理。
    pub subagent_type: Option<String>,
    /// 是否请求后台运行；`None` 表示由派发层按默认规则决定。
    pub run_in_background: Option<bool>,
    /// 是否显式请求继承父上下文（继承型 fork）。
    ///
    /// 继承型强制后台：宿主给不出后台能力时整次派发被拒绝，而不是降级同步。
    pub inherit_context: Option<bool>,
    /// 注册名：派发时登记的展示名，只用于列表与诊断。
    ///
    /// **不是投递地址**：同一类型的子代理可以重名，投递按 `agent_id` 定位（见
    /// [`crate::tools::message_tool`]）。
    pub name: Option<String>,
}

/// 解析并校验工具入参。
///
/// 字段名与期望结构可以出现在错误文案里（它们是标识，不是值）；**取值**永远不出现：缺字段与
/// 未知字段用 serde 的原话，这两类提示只引用字段名；类型/取值不符则改写成一句固定说明——serde
/// 会对这类错误原样引用出错的值，而工具参数可能含提示词。
///
/// 失败约定：字段缺失、类型不符或多出未知字段都返回 [`ToolRuntimeError::InvalidInput`]；它同时
/// 被注册成 schema 校验器，模型侧与运行时侧看到的是同一条判定。
pub fn parse(arguments: &Value) -> Result<AgentToolInput, ToolRuntimeError> {
    parse_arguments(AGENT_TOOL, arguments, EXPECTED_FIELDS)
}

/// 构造 `Agent` 工具的定义。
///
/// - 执行模式是 [`ToolExecutionMode::Parallel`]：子代理之间的运行彼此独立，工具也没有共享的宿主
///   状态，串行等待只会让父回合白等；
/// - effect 是 [`ToolEffect::Mutating`]：一次派发会建会话、提交运行；
/// - `subagent` 只在这里被捕获一次，执行体按调用克隆 `Arc`，因此注册一次即可服务任意
///   多次调用。
///
/// 失败约定：只有定义本身不合法（名称或 schema）才返回 [`ToolRuntimeError`]；输入错误留给
/// [`parse`] 与注册的校验器。
pub fn definition(subagent: Arc<dyn Subagent>) -> Result<ToolDefinition, ToolRuntimeError> {
    Ok(ToolDefinition::new(
        tool_name(AGENT_TOOL),
        DESCRIPTION,
        input_schema(),
        Vec::new(),
        Some(Arc::new(|_| Ok(ToolExecutionMode::Parallel))),
        Arc::new(move |execution| {
            let subagent = Arc::clone(&subagent);
            Box::pin(async move { execute(subagent.as_ref(), execution).await })
        }),
        Arc::new(describe_output),
    )?
    .with_effect(ToolEffect::Mutating)
    .with_validate_input(Arc::new(|arguments| parse(arguments).map(|_| ()))))
}

/// 工具的输入 schema：两个必填字段 + 四个可选路由字段，并且拒绝未声明的字段。
fn input_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["description", "prompt"],
        "properties": {
            "description": {"type": "string", "minLength": 1},
            "prompt": {"type": "string", "minLength": 1},
            "subagent_type": {"type": "string", "minLength": 1},
            "run_in_background": {"type": "boolean"},
            "inherit_context": {"type": "boolean"},
            "name": {"type": "string", "minLength": 1}
        }
    })
}

/// 执行体：解析入参 → 取可信调用方 → 派发。
///
/// 失败约定：入参不合法或调用方身份不完整时返回 [`ToolRuntimeError`]（这属于调用错误，不是业务
/// 拒绝）；派发失败一律转成 [`ToolBodyOutput::Denied`]，由宿主按普通工具结果交回模型。
async fn execute(
    subagent: &dyn Subagent,
    execution: ToolExecution,
) -> Result<ToolBodyOutput, ToolRuntimeError> {
    let input = parse(execution.prepared().effective_arguments())?;
    let caller = tool_caller(AGENT_TOOL, execution.prepared().context())?;
    let tool_call = tool_call(&execution);
    dispatch(subagent, input, caller, tool_call).await
}

/// 派发分支：把请求交给 [`Subagent`] 端口。
async fn dispatch(
    subagent: &dyn Subagent,
    input: AgentToolInput,
    caller: crate::context::CallerView,
    tool_call: ToolCallRef,
) -> Result<ToolBodyOutput, ToolRuntimeError> {
    // 形态请求：`inherit_context` 优先（与旧语义一致），其次 `run_in_background`。
    // 两条都没有时交给派发层的默认规则（定义声明后台才后台）。
    let run_mode = if input.inherit_context == Some(true) {
        Some(RunMode::Fork)
    } else {
        input.run_in_background.map(|background| {
            if background {
                RunMode::Background
            } else {
                RunMode::Sync
            }
        })
    };
    let dispatch = DispatchInput {
        description: input.description,
        task_prompt: input.prompt,
        agent_type: input.subagent_type,
        run_mode,
        register_name: input.name,
        isolation: None,
        // 工具面冻结：模型不能显式指定模型、权限模式、工作目录、轮次上限、静默 fork，
        // 这些覆盖只对内部调用方开放（见 `DispatchInput` 的字段文档）。
        model: None,
        permission_mode: None,
        cwd: None,
        max_turns: None,
        system_prompt: None,
        tool_policy: None,
        // 可信字段：调用编号与轮次来自执行上下文，不是模型入参。
        tool_call: Some(tool_call),
    };
    let caller = CallerContext {
        session_id: caller.session_id,
        agent_id: caller.agent_id,
        agent_type: None,
    };
    match subagent.dispatch(dispatch, caller).await {
        Ok(result) => Ok(ToolBodyOutput::Produced(ToolRawOutput::new(
            dispatch_payload(&result),
        ))),
        Err(error) => Ok(ToolBodyOutput::Denied {
            reason: denial_reason(error.code()).to_owned(),
            code: Some(error.code().to_owned()),
        }),
    }
}

/// 本工具在任务事件里的类型：与登记簿 `JobKind::LocalAgent` 同一套词，工具自报。
const TASK_TYPE: &str = "local_agent";

/// 本次工具调用在任务事件里的身份：调用编号、工具自报的任务类型与本轮轮次。
///
/// 三个值都来自可信的执行上下文（`ToolCall` 与 `CallContext`），不是模型入参；`task_type` 是本
/// 工具自报的固定分类。模型侧看到的是同一组字段，经 `task.started` / `task.notification` 带出。
fn tool_call(execution: &ToolExecution) -> ToolCallRef {
    let prepared = execution.prepared();
    ToolCallRef {
        tool_use_id: prepared.call().call_id.to_string(),
        task_type: Some(TASK_TYPE.to_owned()),
        turn_id: prepared.context().request().turn_id.clone(),
        attributes: serde_json::Map::new(),
    }
}

/// 把一次派发结果投影成工具载荷：形态、子代理标识、正文与任务编号。
///
/// 四种形态共用同一组字段，不适用的取值是 `null`：同步没有任务编号，后台/两种 fork 没有正文
/// （结果由任务运行时或子会话转录承载）；静默 fork 连任务编号也没有，只能按标识等待。
fn dispatch_payload(result: &DispatchResult) -> Value {
    match result {
        DispatchResult::Sync(sync) => json!({
            "agent_id": sync.agent_id.as_str(),
            "form": "sync",
            "content": sync.content,
            "task_id": Value::Null,
        }),
        DispatchResult::Background(background) => json!({
            "agent_id": background.agent_id.as_str(),
            "form": "background",
            "content": Value::Null,
            "task_id": background.task_id.as_str(),
        }),
        DispatchResult::Inherited(inherited) => json!({
            "agent_id": inherited.agent_id.as_str(),
            "form": "inherited",
            "content": Value::Null,
            "task_id": inherited.task_id.as_str(),
        }),
        DispatchResult::SilentFork(silent) => json!({
            "agent_id": silent.agent_id.as_str(),
            "form": "silent_fork",
            "content": Value::Null,
            "task_id": Value::Null,
        }),
    }
}

/// 把载荷物化成模型可读的一段文本，同时保留结构化值。
///
/// 同步形态给正文；后台/继承型给一句说明加任务编号（父级后续按编号查询）；没有正文也没有任务
/// 的同步运行（“无输出”）给一句固定说明。描述器不改写载荷本身。
fn describe_output(raw: &ToolRawOutput) -> Result<ToolResult, ToolRuntimeError> {
    let value = raw.value();
    let content = match value.get("content").and_then(Value::as_str) {
        Some(content) => content.to_owned(),
        None => match value.get("task_id").and_then(Value::as_str) {
            Some(task_id) => format!("the subagent runs in the background as task {task_id}"),
            None => "the subagent finished without producing any output".to_owned(),
        },
    };
    Ok(ToolResult {
        content,
        structured: Some(value.clone()),
        truncated: false,
        is_error: false,
    })
}

#[cfg(test)]
#[path = "../../tests/unit/tools/agent_tool/tests.rs"]
mod tests;
