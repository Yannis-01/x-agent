//! 团队成员进度：从 agent-runtime 的公开事件维护“最近一次进展”。
//!
//! 存活超时判定需要两个进程内事实：当前阶段与最后一次可见进展。两者都来自运行时事件；
//! 本层只保留团队成员（派生时登记），主会话、其他插件的会话与不属于本团队的 session 一律忽略。
//!
//! 事件监听是全局的：运行时在自己的上下文里发布事件，作用域监听收不到。处理器按表过滤，
//! 未登记的会话不会创建表项，因此不会泄漏内存。

use std::collections::BTreeMap;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use agent_runtime_contracts::execution_and_scheduling::Phase;
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    EventEnvelope, LlmBlockReceived, LlmBlockReceivedEvent, LlmChunkReceived,
    LlmChunkReceivedEvent, LoopStageEvent, ToolCallCompleted, ToolCallCompletedEvent,
    ToolCallStarted, ToolCallStartedEvent,
};
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopStage, LoopStageNotification,
};
use agent_team_contracts::team::MemberPhase;
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext};
use core_contracts::SessionId;

/// 一个成员会话的进度快照。
#[derive(Clone, Copy, Debug)]
pub(crate) struct ProgressSnapshot {
    /// 最近一次观测到的阶段。
    pub phase: MemberPhase,
    /// 最近一次可见进展的单调时刻。
    pub last_progress: Instant,
}

/// 团队成员进度表；按成员会话标识索引。
pub struct TeamProgress {
    /// 成员会话 → 当前进度；派生时登记，终止时删除。
    members: Mutex<BTreeMap<SessionId, ProgressSnapshot>>,
}

impl Default for TeamProgress {
    /// 空表。
    fn default() -> Self {
        Self::new()
    }
}

impl TeamProgress {
    /// 创建空表。
    pub fn new() -> Self {
        Self {
            members: Mutex::new(BTreeMap::new()),
        }
    }

    /// 派生成员时登记，初始阶段为 `spawning`，起点是现在。
    pub(crate) fn track(&self, session: SessionId) {
        super::lock(&self.members).insert(
            session,
            ProgressSnapshot {
                phase: MemberPhase::Spawning,
                last_progress: Instant::now(),
            },
        );
    }

    /// 成员收场后删除；重复删除幂等。
    pub(crate) fn forget(&self, session: &SessionId) {
        super::lock(&self.members).remove(session);
    }

    /// 读一个成员的进度；没有登记时返回 `None`，由调用方决定是否跳过判定。
    pub(crate) fn snapshot(&self, session: &SessionId) -> Option<ProgressSnapshot> {
        super::lock(&self.members).get(session).copied()
    }

    /// 把进展时刻回拨指定时长；仅用于存活判定的确定性测试与诊断。
    #[doc(hidden)]
    pub fn backdate(&self, session: &SessionId, age: std::time::Duration) {
        if let Some(entry) = self.members.lock().unwrap().get_mut(session)
            && let Some(instant) = Instant::now().checked_sub(age)
        {
            entry.last_progress = instant;
        }
    }

    /// 记录一次阶段变化并刷新进展时刻；未登记的会话忽略。
    fn phase(&self, session: &SessionId, phase: MemberPhase) {
        if let Some(entry) = super::lock(&self.members).get_mut(session) {
            entry.phase = phase;
            entry.last_progress = Instant::now();
        }
    }

    /// 只刷新进展时刻；未登记的会话忽略。
    fn touch(&self, session: &SessionId) {
        if let Some(entry) = super::lock(&self.members).get_mut(session) {
            entry.last_progress = Instant::now();
        }
    }
}

/// 把进度监听器挂到本次代次；事件是全局的，处理器按表过滤。
pub fn register(context: &PluginRunContext, progress: Arc<TeamProgress>) -> Result<(), io::Error> {
    let stage_progress = Arc::clone(&progress);
    context
        .on(Listener::<LoopStageEvent>::observer_sync(
            move |_, envelope: EventEnvelope<LoopStageNotification>| {
                let session = &envelope.properties.session_id;
                match envelope.properties.stage {
                    LoopStage::Before(Phase::ModelRequest) => {
                        stage_progress.phase(session, MemberPhase::Querying);
                    }
                    LoopStage::Before(Phase::ToolExecution) => {
                        stage_progress.phase(session, MemberPhase::ToolRunning);
                    }
                    LoopStage::TurnEnd | LoopStage::LoopEnd { .. } => {
                        stage_progress.phase(session, MemberPhase::Idle);
                    }
                    _ => stage_progress.touch(session),
                }
                Ok(())
            },
        )
        .options(ListenerOptions::global()))
        .map_err(|_| {
            io::Error::other("the team progress stage listener could not be registered")
        })?;

    let tool_progress = Arc::clone(&progress);
    context
        .on(Listener::<ToolCallStartedEvent>::observer_sync(
            move |_, envelope: EventEnvelope<ToolCallStarted>| {
                tool_progress.phase(&envelope.properties.session_id, MemberPhase::ToolRunning);
                Ok(())
            },
        )
        .options(ListenerOptions::global()))
        .map_err(|_| {
            io::Error::other("the team progress tool-start listener could not be registered")
        })?;

    let tool_done = Arc::clone(&progress);
    context
        .on(Listener::<ToolCallCompletedEvent>::observer_sync(
            move |_, envelope: EventEnvelope<ToolCallCompleted>| {
                tool_done.phase(&envelope.properties.session_id, MemberPhase::ToolRunning);
                Ok(())
            },
        )
        .options(ListenerOptions::global()))
        .map_err(|_| {
            io::Error::other("the team progress tool-done listener could not be registered")
        })?;

    let chunk_progress = Arc::clone(&progress);
    context
        .on(Listener::<LlmChunkReceivedEvent>::observer_sync(
            move |_, envelope: EventEnvelope<LlmChunkReceived>| {
                chunk_progress.phase(&envelope.properties.session_id, MemberPhase::Querying);
                Ok(())
            },
        )
        .options(ListenerOptions::global()))
        .map_err(|_| {
            io::Error::other("the team progress chunk listener could not be registered")
        })?;

    let block_progress = Arc::clone(&progress);
    context
        .on(Listener::<LlmBlockReceivedEvent>::observer_sync(
            move |_, envelope: EventEnvelope<LlmBlockReceived>| {
                block_progress.phase(&envelope.properties.session_id, MemberPhase::Querying);
                Ok(())
            },
        )
        .options(ListenerOptions::global()))
        .map_err(|_| {
            io::Error::other("the team progress block listener could not be registered")
        })?;

    Ok(())
}

#[cfg(test)]
#[path = "../../tests/unit/team/progress/tests.rs"]
mod tests;
