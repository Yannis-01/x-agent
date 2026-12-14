//! 任务登记上下文：三种执行形态（同步、后台、继承型 fork）登记的是同一种任务，归属口径完全一致。
//!
//! 收在独立模块而不是某个执行实现里，是因为同步形态也要登记（前台形态），三处必须共用同一份
//! 构造逻辑：否则“任务台账里的子代理”会随执行形态出现字段差异，消费方（界面、任务列表、恢复
//! 候选）就得按形态分支读。
//!
//! # 字段口径
//!
//! - `task_id` 取**子代理标识**：它同时就是子会话标识，任务编号、`task.*` 事件的 `task_id`
//!   与子会话因此是同一个值，界面不必再维护“任务 → 子代理”的对照表。登记簿只校验形态与在册
//!   重复，不改写编号。
//! - `owner_session_id` 取**父会话**（调用方所在会话）：它是登记簿的 `owner`，`task.*` 事件的
//!   `sessionID`、按会话清理与并发计数都记在它名下，父级界面因此能看到自己派生的任务；
//! - `parent_session_id` 取同一个父会话：主会话直接派发时它就是调用方会话，嵌套派发时仍是
//!   直接父会话；
//! - `root_session_id` 取同一个父会话，**只作诊断**：当前派发链路拿不到真正的顶层会话；
//! - `tool_call` 取计划里的工具调用：`Agent` 工具发起的派发带着调用编号与轮次，内部派发为空；
//! - `attributes` 写 `agent_type = plan.definition_name` 与 `parent_agent_id = plan.parent_agent_id`：
//!   事件属性是这两个事实唯一的对外通道，模型侧的任务通知文本与对外事件都靠它说明派生关系；
//! - `counts_as_subagent = true`：三种路径登记的都是子代理，计入会话并发子代理数；
//! - `foreground` 由调用方给：同步形态 `true`（前台与后台在登记事件、列表与进度上一致，
//!   收场通知带 `foreground` 标记，结果由父回合同步拿到），后台与继承型 fork `false`。
//!
//! 旧端口要求 `owner_session_id` 是**子会话**且必须真实存在；本轮刻意改成父会话（设计 §7.3），
//! 不要在调用点把子会话标识塞回来。

use agent_coordination_contracts::ports::{TaskId, TaskKind, TaskRegistration};

use crate::subagent::types::DispatchPlan;

/// 任务事件里标识子代理类型的属性键。
///
/// 值取解析后的定义名：请求没声明 `agent_type` 时是内置的 `general-purpose`，因此键总是有值。
/// 事件属性由登记簿原样展平，模型侧通知文本（`agent-runtime` 的 `task_notification`）与对外
/// 事件载荷都按这个字面量读取，改键名要同时改那两处。
const AGENT_TYPE_ATTRIBUTE: &str = "agent_type";

/// 任务事件里标识父代理的属性键。
///
/// 只有 `task.started` 在 SDK 里声明了这个字段，因此公开投影会把它从其余 `task.*` 事件上剥掉
/// （见 `bootstrap` 的 `STARTED_ONLY_ATTRIBUTES`）；值取派发方自己的代理标识，派发层固定写入。
const PARENT_AGENT_ID_ATTRIBUTE: &str = "parent_agent_id";

/// 三种执行形态共用的登记上下文；`foreground` 由调用方按形态给（见模块文档）。
pub(crate) fn registration(plan: &DispatchPlan, foreground: bool) -> TaskRegistration {
    TaskRegistration {
        kind: TaskKind::LocalAgent,
        description: plan.input.description.clone(),
        // 子代理标识即子会话标识：任务编号与 `task.*` 事件的 `task_id` 用同一个值。
        task_id: Some(TaskId::new(plan.agent_id.as_str())),
        root_session_id: plan.parent_session_id.clone(),
        owner_session_id: plan.parent_session_id.clone(),
        parent_session_id: Some(plan.parent_session_id.clone()),
        // 工具发起的派发带着调用编号与轮次；内部派发（hook、恢复）的计划里没有，保持 `None`。
        tool_call: plan.input.tool_call.clone(),
        attributes: {
            let mut attributes = serde_json::Map::new();
            attributes.insert(
                AGENT_TYPE_ATTRIBUTE.to_owned(),
                serde_json::Value::String(plan.definition_name.clone()),
            );
            // 派发层固定写入调用方自己的代理标识；缺省时不写键，而不是写空值。
            if let Some(parent) = &plan.parent_agent_id {
                attributes.insert(
                    PARENT_AGENT_ID_ATTRIBUTE.to_owned(),
                    serde_json::Value::String(parent.as_str().to_owned()),
                );
            }
            attributes
        },
        counts_as_subagent: true,
        foreground,
    }
}
