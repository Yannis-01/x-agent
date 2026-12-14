//! `Agent` 工具：把一次工具调用翻译成一次子代理派发，或一次团队成员派生。
//!
//! # 两条分支
//!
//! 入参里出现 `team_name` 或 `member_name` 中**任意一个**就走团队分支，并且要求两者同时给出（只给
//! 一个按 `invalid_request` 拒绝）：团队派生不是普通派发的降级，静默改派会让调用方以为团队已经
//! 工作。两者都没出现时走普通派发。
//!
//! # 团队开关
//!
//! 团队特性关闭时，团队分支在**做任何会话/团队工作之前**返回固定拒绝
//! （`Denied { reason: "the team feature is disabled in this host", code: Some("feature_disabled") }`）。
//! 开关由装配在构造定义时解析一次并作为 `team_enabled` 传入（[`definition`]），工具本身不查服务：
//! 同一次装配里三个团队工具与 `Agent` 的团队分支因此看到同一个取值，也不会在调用路径上多一次
//! 开关服务读取。
//!
//! 工具只做三件事：解析入参（未知字段与缺失必填字段直接失败）、从工具调用上下文取**可信**调用方
//! （身份来自宿主铸造的 `TrustedCaller`，不从模型 JSON 取）、把请求交给对应的端口：
//!
//! - 普通派发 → [`Subagent::dispatch`]，载荷 `{"agent_id", "form", "content", "task_id"}`；
//! - 团队派生 → [`AgentTeam::create_member`]，载荷
//!   `{"member_id", "member_agent_id", "color", "form": "member"}`。
//!
//! 派发路由、门控、执行形态与结果结算都在 [`Subagent`] 内部；成员会话、身份指针与第一轮工作都在
//! [`AgentTeam`] 内部。工具不判断、不降级。
//!
//! # 团队分支只读团队相关字段
//!
//! 走团队分支时，团队成员**恒为后台**的进程内代理（由成员台账推进第一轮），因此下面这些普通派发
//! 的路由字段被**忽略**，不是被静默改写：
//!
//! - `subagent_type`：成员固定以团队成员身份执行，不接受自定义代理类型；
//! - `run_in_background`：成员轮次本来就在后台推进，同步等待没有意义；
//! - `inherit_context`：成员有自己的会话与转录，不继承 leader 上下文；
//! - `name`：成员名由 `member_name` 决定，注册名对成员没有意义；
//! - `description`：成员名册不展示任务描述，任务说明由 `prompt` 承载。
//!
//! 这些字段在团队分支里不产生任何效果（也不报错）：调用方要控制成员的行为，应当用 `member_name`
//! 与 `prompt`，而不是派发侧的形态开关。
//!
//! # 载荷与脱敏
//!
//! 普通派发成功时返回结构化载荷 `{"agent_id", "form", "content", "task_id"}`：父级据此知道是哪个
//! 子代理、哪种形态、有没有正文（同步）与任务编号（后台/继承型）；不适用的字段是 `null` 而不是缺
//! 字段，消费方因此不必区分“没有这个字段”与“没有值”。团队派生的载荷只带定位成员所需的
//! `member_id`、`member_agent_id`、`color` 与固定形态 `member`。
//!
//! # 任务身份
//!
//! 普通派发把这次工具调用的身份交给派发层：调用编号与轮次取自执行上下文，`task_type` 是本工具
//! 自报的固定分类 `local_agent`。后台形态登记任务时它成为登记簿的 `tool_call`，
//! `task.started` / `task.notification` 因此能和具体工具调用与轮次对上。模型入参里没有对应
//! 字段，调用方伪造不了。
//!
//! 失败时返回 [`ToolBodyOutput::Denied`]：`code` 是 [`crate::subagent`] 对外错误的稳定错误码，
//! `reason` 是**按错误码查表得到的固定句子**（见 `crate::tools::denial_reason`）。上游 `detail`
//! （可能含本机路径）永远不进入工具载荷，它只留在进程内错误对象与日志属性之外。
//!
//! [`Subagent`]: agent_coordination_contracts::subagent::Subagent
//! [`AgentTeam::create_member`]: agent_coordination_contracts::team::AgentTeam::create_member

use std::sync::Arc;

use agent_coordination_contracts::ToolCallRef;
use agent_coordination_contracts::subagent::{
    CallerContext, DispatchInput, DispatchResult, RunMode, Subagent,
};
use agent_coordination_contracts::team::{AgentTeam, CreateMemberRequest, MemberInfo};
use serde::Deserialize;
use serde_json::{Value, json};
use tool_execution_contracts::{
    ToolBodyOutput, ToolDefinition, ToolEffect, ToolExecution, ToolExecutionMode, ToolRawOutput,
    ToolResult, ToolRuntimeError,
};

use crate::tools::{AGENT_TOOL, denial_reason, denied, parse_arguments, tool_caller, tool_name};

/// 工具描述：写给模型看的一句能力说明，不含实现细节与本机信息。
const DESCRIPTION: &str = "Launch a subagent to work on a task in its own session. The subagent reports back when it finishes; set run_in_background for work that may outlive the current turn. Give both team_name and member_name to spawn a teammate in your team instead.";

/// 入参解析失败时的字段集合说明：只引用字段名，不引用取值。
const EXPECTED_FIELDS: &str = "description, prompt and the optional routing fields";

/// 团队派生请求不完整时的固定拒绝原因；与 [`INVALID_REQUEST`] 错误码成对出现。
const INCOMPLETE_TEAM_REQUEST_REASON: &str =
    "a team request needs both a team name and a member name";

/// 团队派生请求不完整时的稳定错误码。
const INVALID_REQUEST: &str = "invalid_request";

/// 团队特性关闭时的稳定错误码；文案来自 [`denial_reason`](crate::tools::denial_reason) 的固定表。
const FEATURE_DISABLED: &str = "feature_disabled";

/// `Agent` 工具的输入。
///
/// 只有 `description` 与 `prompt` 必填；其余字段都是路由提示，缺省时由派发层按默认规则决定。
/// `deny_unknown_fields` 让拼错的字段当场失败，而不是被静默忽略——一个被忽略的
/// `run_in_background` 会让调用方以为子代理在后台跑，实际上父回合被阻塞。
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentToolInput {
    /// 任务描述：用于列表展示与结果通知的简短说明。团队分支不使用它（见模块文档）。
    pub description: String,
    /// 任务说明：目标、输入、边界与验收标准；团队分支里它是成员的初始任务。
    pub prompt: String,
    /// 请求的代理类型；`None` 表示使用通用代理。团队分支忽略它（成员固定以团队成员身份执行）。
    pub subagent_type: Option<String>,
    /// 是否请求后台运行；`None` 表示由派发层按默认规则决定。团队分支忽略它（成员恒为后台）。
    pub run_in_background: Option<bool>,
    /// 是否显式请求继承父上下文（继承型 fork）。
    ///
    /// 继承型强制后台：宿主给不出后台能力时整次派发被拒绝，而不是降级同步。团队分支忽略它（成员有
    /// 自己的会话，不继承 leader 上下文）。
    pub inherit_context: Option<bool>,
    /// 注册名：派发时登记的展示名，只用于列表与诊断。
    ///
    /// **不是投递地址**：同一类型的子代理可以重名，投递按 `agent_id` 定位（见
    /// [`crate::tools::message_tool`]）。团队分支忽略它（成员名由 `member_name` 决定）。
    pub name: Option<String>,
    /// 团队名；与 `member_name` 同时给出时本次调用派生一个团队成员。
    pub team_name: Option<String>,
    /// 团队成员名；只在团队派生时使用，必须与 `team_name` 同时出现。
    pub member_name: Option<String>,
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
/// - effect 是 [`ToolEffect::Mutating`]：一次派发会建会话、提交运行；一次团队派生还会写名册；
/// - `subagent` 与 `team` 只在这里被捕获一次，执行体按调用克隆 `Arc`，因此注册一次即可服务任意
///   多次调用；
/// - `team_enabled` 是装配解析好的团队开关快照：为 `false` 时团队分支固定拒绝（见模块文档），
///   普通派发不受影响。
///
/// 失败约定：只有定义本身不合法（名称或 schema）才返回 [`ToolRuntimeError`]；输入错误留给
/// [`parse`] 与注册的校验器。
pub fn definition(
    subagent: Arc<dyn Subagent>,
    team: Arc<dyn AgentTeam>,
    team_enabled: bool,
) -> Result<ToolDefinition, ToolRuntimeError> {
    Ok(ToolDefinition::new(
        tool_name(AGENT_TOOL),
        DESCRIPTION,
        input_schema(),
        Vec::new(),
        Some(Arc::new(|_| Ok(ToolExecutionMode::Parallel))),
        Arc::new(move |execution| {
            let subagent = Arc::clone(&subagent);
            let team = Arc::clone(&team);
            Box::pin(async move {
                execute(subagent.as_ref(), team.as_ref(), team_enabled, execution).await
            })
        }),
        Arc::new(describe_output),
    )?
    .with_effect(ToolEffect::Mutating)
    .with_validate_input(Arc::new(|arguments| parse(arguments).map(|_| ()))))
}

/// 工具的输入 schema：两个必填字段 + 六个可选路由字段，并且拒绝未声明的字段。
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
            "name": {"type": "string", "minLength": 1},
            "team_name": {"type": "string", "minLength": 1},
            "member_name": {"type": "string", "minLength": 1}
        }
    })
}

/// 执行体：解析入参 → 按开关拦下团队分支 → 取可信调用方 → 按是否给了团队参数分流。
///
/// 两条分支共用同一份调用方身份：它来自宿主铸造的 `TrustedCaller`，团队派生把它原样写进
/// [`CreateMemberRequest::caller`]，由团队端口做 leader 归属校验。
///
/// 只给 `team_name` 或只给 `member_name` 都是调用错误（`invalid_request`），发生在任何会话创建与
/// 提交之前。团队特性关闭时团队分支更早被拒（`feature_disabled`）：判定只看入参是否走了团队分支，
/// 因此普通派发在关闭状态下照常工作。
///
/// 失败约定：入参不合法或调用方身份不完整时返回 [`ToolRuntimeError`]（这属于调用错误，不是业务
/// 拒绝）；派发与派生失败一律转成 [`ToolBodyOutput::Denied`]，由宿主按普通工具结果交回模型。
async fn execute(
    subagent: &dyn Subagent,
    team: &dyn AgentTeam,
    team_enabled: bool,
    execution: ToolExecution,
) -> Result<ToolBodyOutput, ToolRuntimeError> {
    let input = parse(execution.prepared().effective_arguments())?;
    let is_team_request = input.team_name.is_some() || input.member_name.is_some();
    // 特性关闭时在取身份、建会话、读档案之前就拒绝：这条分支不接受"先做一半再发现被关掉"。
    if is_team_request && !team_enabled {
        return Ok(denied(FEATURE_DISABLED));
    }
    let caller = tool_caller(AGENT_TOOL, execution.prepared().context())?;

    if !is_team_request {
        let tool_call = tool_call(&execution);
        return dispatch(subagent, input, caller, tool_call).await;
    }
    // 团队派生的两个字段必须同时给出：只给一个是调用方错误，不是普通派发请求。
    let (Some(team_name), Some(member_name)) = (input.team_name, input.member_name) else {
        return Ok(ToolBodyOutput::Denied {
            reason: INCOMPLETE_TEAM_REQUEST_REASON.to_owned(),
            code: Some(INVALID_REQUEST.to_owned()),
        });
    };
    let request = CreateMemberRequest {
        team_name,
        member_name,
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

/// 普通派发分支：把请求交给 [`Subagent`] 端口。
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

/// 把一次成员派生结果投影成工具载荷：成员标识、成员代理标识、识别色、固定形态 `member` 与
/// **本轮**任务编号。
///
/// 成员轮次按轮登记（`LifecycleLayer` 在 `run_agent` 受理之后登记），因此这里的 `task_id` 是最近
/// 一轮的编号；任务运行时不可用或登记被拒时为 `null`（与后台/继承型的投影同一口径）。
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
///
/// 三种形态各给一句话：团队派生说明成员已加入并开始第一轮；同步形态给正文；后台/继承型给一句说明
/// 加任务编号（父级后续按编号查询）；没有正文也没有任务的同步运行（“无输出”）给一句固定说明。
/// 描述器不改写载荷本身。
fn describe_output(raw: &ToolRawOutput) -> Result<ToolResult, ToolRuntimeError> {
    let value = raw.value();
    let content = if value.get("form").and_then(Value::as_str) == Some("member") {
        "the teammate joined the team and starts its first round".to_owned()
    } else {
        match value.get("content").and_then(Value::as_str) {
            Some(content) => content.to_owned(),
            None => match value.get("task_id").and_then(Value::as_str) {
                Some(task_id) => format!("the subagent runs in the background as task {task_id}"),
                None => "the subagent finished without producing any output".to_owned(),
            },
        }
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
