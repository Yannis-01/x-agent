//! 子代理进度上报：把子会话里"完成一轮工具调用"翻译成任务登记簿的 `task.progress`。
//!
//! # 为什么需要一个独立的小层
//!
//! 设计（§3.1.6.6-3）把 `task.progress` 的触发写成"执行层每轮调 [`TaskRuntimePort::progress`]"，
//! 但协同层并不驱动子代理的 Loop：执行层在 `run_agent` 受理之后立即返回，轮次在 agent-runtime 里
//! 推进。因此"每轮"只能**观察**运行时的公开事件再把观察翻译成一次端口调用：
//!
//! - `agent-runtime/loop.tool_call_completed`：一次工具调用有了结果，载荷带子会话标识与工具名；
//! - `agent-runtime/loop.stage` 的 `TurnEnd`：一轮结束，把这一轮的"最近工具"报给登记簿。
//!
//! 两个监听器都是**全局**的（与附件 Mapper 同一理由：事件由运行时在自己的上下文里发布），处理器
//! 只按会话标识查本层的表：主代理、团队成员与别人的子代理都不会产生任何调用。
//!
//! # 只在"这一轮真的调用了工具"时上报
//!
//! 只有文本、没有工具调用的轮次不产生 `task.progress`：设计的触发条件是"完成一次工具调用轮次；
//! 产生新的用量或最近工具信息"，没有工具的轮次没有可报的最近工具。轮次计数仍按每一轮推进
//! （端口文档：`round` 从 0 开始，每完成一轮加一），只是这一轮不上报。
//!
//! # 为什么在提交运行之前登记
//!
//! 一条记录从"任务已登记"活到"运行收场"。登记点放在 `run_agent` **之前**（此时任务回执已经给出
//! 句柄）：运行时在另一个任务里推进子代理，放在 `run_agent` 之后写表会漏掉运行一开始的那几个
//! 工具调用。三种子代理形态都登记：同步前台与后台/继承型一样参与 `task.progress`（登记簿的约定）。
//!
//! 删除点按形态分两类，都是"运行不会再产生轮次"的那一刻：后台与继承型由在途 activation 表在收场时
//! 删除（它等 `wait_submission`，正常结束、失败、被终止与代次退出都会经过它）；同步前台没有监控
//! 台账，由执行层自己在等待返回后删除。起步失败（回执没有输出、运行提交失败、监控台账已关闭）
//! 在返回错误之前自己删除，不留下没人清理的表项。
//!
//! 迟到的轮次事件因此不会把进度写进已经终态的任务：删表之前，登记簿自己也会忽略终态任务的进度，
//! 两层互不依赖。
//!
//! # 出错的语义
//!
//! 上报失败只记一条 WARN，不影响子代理运行：进度是旁路事实，登记簿不在了（进程重启、任务被并发
//! 终止）不代表这次运行失败。监听器恒返回 `Ok(())`，不会把一次事件分发带崩。
//!
//! # 本层没有落点的进度字段
//!
//! 端口的 [`TaskProgress`] 只有 `round` 与 `last_tool`：设计稿里的用量、描述与摘要不在端口形状里
//! （适配器的 `ProgressReport` 相应填 `None`），本层不自行拼造。

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex};

use agent_coordination_contracts::ports::{TaskHandle, TaskProgress, TaskRuntimePort};
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    EventEnvelope, LoopStageEvent, ToolCallCompleted, ToolCallCompletedEvent,
};
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopStage, LoopStageNotification,
};
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext};
use core_contracts::SessionId;

/// 子代理进度上报层：一张"子会话 → 任务句柄"的表，加上把轮次事件翻译成端口调用的入口。
///
/// 内部只有这一张表，且所有读写都在同一把锁里：执行层写入、监听器读取与监控台账删除因此不会看到
/// 半更新的条目。克隆没有意义——装配方用 `Arc` 共享同一份，监听器与执行层必须是同一张表。
pub struct SubagentProgress {
    /// 任务运行时端口：每轮把这一轮的观察写进登记簿。
    task_runtime: Arc<dyn TaskRuntimePort>,
    /// 在途运行：子会话标识 → 这一轮要上报的事实。收场时删除。
    runs: Mutex<HashMap<SessionId, InFlight>>,
}

/// 一次在途运行的进度状态。
///
/// 只保存"下一轮要报什么"，不保存轮次的正文或工具参数：进度不是内容通道，登记簿也不读它们。
struct InFlight {
    /// 任务句柄：`progress` 的入参，登记成功时一并给出。
    handle: TaskHandle,
    /// 已经完成的轮次数；每收到一次 `TurnEnd` 加一，与端口文档的口径一致。
    round: u32,
    /// 本轮已完成的工具调用里最后一次的工具名；本轮没有工具调用时为 `None`。
    last_tool: Option<String>,
    /// 本轮是否已经有工具调用完成：只有它为真时这一轮才上报。
    tools_in_turn: bool,
}

impl SubagentProgress {
    /// 用任务运行时端口构造一份空表。
    ///
    /// 端口在构造时注入而不是每次上报传入：它是整份表共用的出口，不是单次运行的状态。
    pub fn new(task_runtime: Arc<dyn TaskRuntimePort>) -> Self {
        Self {
            task_runtime,
            runs: Mutex::new(HashMap::new()),
        }
    }

    /// 登记一次已受理的运行：此后这个子会话的轮次会写进登记簿。
    ///
    /// 三种执行形态都在 `run_agent` **之前**调用（任务回执已经给出句柄），理由见模块文档。
    /// 同一个子会话再次登记（续命或重试）时覆盖旧条目：旧条目的轮次与最近工具属于上一次运行，
    /// 不能带进新运行。
    pub fn track(&self, session_id: SessionId, handle: TaskHandle) {
        let mut runs = crate::team::lock(&self.runs);
        runs.insert(
            session_id,
            InFlight {
                handle,
                round: 0,
                last_tool: None,
                tools_in_turn: false,
            },
        );
    }

    /// 删除一次运行的表项；不存在的条目视为已删除（收场路径可能重复调用）。
    ///
    /// 调用点有两类：后台与继承型由在途 activation 表在收场时删除；同步前台由执行层在等待终态返回后
    /// 删除。无论哪种，`wait_submission` 返回之后都要删，否则长驻进程会按派发次数一直累积表项。
    pub fn forget(&self, session_id: &SessionId) {
        crate::team::lock(&self.runs).remove(session_id);
    }

    /// 记下一次已完成的工具调用；不属于本层的会话直接忽略。
    ///
    /// 只更新"本轮最近工具"，不上报：上报时机由轮次结束决定（见模块文档）。
    fn observe_tool_completed(&self, session_id: &SessionId, tool: &str) {
        let mut runs = crate::team::lock(&self.runs);
        let Some(entry) = runs.get_mut(session_id) else {
            return;
        };
        entry.last_tool = Some(tool.to_owned());
        entry.tools_in_turn = true;
    }

    /// 结束一轮：推进轮次计数，并在这一轮调用过工具时把观察写进登记簿。
    ///
    /// 端口调用在锁外完成：登记簿会在自己的发布路径上同步发事件，持锁调用会把本层的锁带进别人的
    /// 回调。失败只记 WARN——进度是旁路事实，不能影响运行。
    fn complete_turn(&self, session_id: &SessionId) {
        let (handle, progress) = {
            let mut runs = crate::team::lock(&self.runs);
            let Some(entry) = runs.get_mut(session_id) else {
                return;
            };
            entry.round = entry.round.saturating_add(1);
            let reported = entry.tools_in_turn;
            let progress = TaskProgress {
                round: entry.round,
                last_tool: entry.last_tool.take(),
            };
            // 下一轮从干净的观察开始：本轮的最近工具已经交出去，不能重复上报。
            entry.tools_in_turn = false;
            if !reported {
                return;
            }
            (entry.handle.clone(), progress)
        };
        if self.task_runtime.progress(&handle, progress).is_err() {
            tracing::warn!(
                target: crate::SUBAGENT_LOG_TARGET,"the subagent progress could not be reported to the task registry");
        }
    }
}

/// 把两个观察监听器挂到本次代次上。
///
/// 监听器是全局的：事件由 agent-runtime 在子会话自己的上下文里发布，作用域监听器收不到它。
/// 处理器只按本层的表过滤会话，因此全局监听不会把别人的轮次报成本层的进度。
///
/// # 错误
///
/// 监听器登记失败返回 [`io::Error`]；装配方按"旁路能力"降级（只记一条 WARN），不让整代装配失败。
pub fn register(
    context: &PluginRunContext,
    progress: Arc<SubagentProgress>,
) -> Result<(), io::Error> {
    let tools = Arc::clone(&progress);
    context
        .on(Listener::<ToolCallCompletedEvent>::observer_sync(
            move |_, envelope: EventEnvelope<ToolCallCompleted>| {
                tools.observe_tool_completed(
                    &envelope.properties.session_id,
                    &envelope.properties.tool,
                );
                Ok(())
            },
        )
        .options(ListenerOptions::global()))
        .map_err(|_| {
            io::Error::other("the subagent progress tool listener could not be registered")
        })?;
    context
        .on(Listener::<LoopStageEvent>::observer_sync(
            move |_, envelope: EventEnvelope<LoopStageNotification>| {
                // 只有"一轮结束"推进进度；其余阶段不改变状态，运行结束的表项由监控台账删除。
                if envelope.properties.stage == LoopStage::TurnEnd {
                    progress.complete_turn(&envelope.properties.session_id);
                }
                Ok(())
            },
        )
        .options(ListenerOptions::global()))
        .map_err(|_| {
            io::Error::other("the subagent progress stage listener could not be registered")
        })?;
    Ok(())
}

#[cfg(test)]
#[path = "../../../../tests/unit/subagent/execution/task/progress/tests.rs"]
mod tests;
