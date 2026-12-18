//! 进度聚合：把运行状态压成一组可批量上报的条目。
//!
//! 阶段按声明顺序全部列出；代理默认只保留最近若干条，避免大运行时进度负载随
//! 代理数线性增长。条目结构由实现定义，不进入 HTTP 契约。

use crate::workflow::runs::state::{AgentState, AgentStatus, PhaseState, RunState};

/// 一条进度条目。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProgressEntry {
    /// 阶段：标题与是否完成。
    Phase {
        /// 阶段标题。
        title: String,
        /// 是否已完成。
        completed: bool,
    },
    /// 代理：标识、展示名、状态、尝试次数与失败原因。
    Agent {
        /// 代理标识。
        agent_id: String,
        /// 展示名。
        label: String,
        /// 当前状态。
        status: AgentStatus,
        /// 已尝试次数。
        attempts: u32,
        /// 失败原因；非失败态为 `None`。
        error: Option<String>,
    },
}

/// 聚合一运行的进度条目。
///
/// `recent_agents` 为 0 表示列出全部代理；否则只保留最近登记的 N 个。阶段始终
/// 全部列出，且已完成的阶段只增不改。
pub fn entries(state: &RunState, agent_limit: usize) -> Vec<ProgressEntry> {
    let mut entries: Vec<ProgressEntry> = state
        .phases
        .iter()
        .map(|phase| ProgressEntry::Phase {
            title: phase.title.clone(),
            completed: phase.completed,
        })
        .collect();
    let agents = recent_agents(state, agent_limit);
    entries.extend(agents.iter().map(|agent| ProgressEntry::Agent {
        agent_id: agent.agent_id.clone(),
        label: agent.label.clone(),
        status: agent.status,
        attempts: agent.attempts,
        error: agent.error.clone(),
    }));
    entries
}

/// 取最近若干条代理。
fn recent_agents(state: &RunState, recent_agents: usize) -> &[AgentState] {
    if recent_agents == 0 {
        return &state.agents;
    }
    let start = state.agents.len().saturating_sub(recent_agents);
    &state.agents[start..]
}

/// 按阶段标题查阶段。
pub fn phase<'a>(phases: &'a [PhaseState], title: &str) -> Option<&'a PhaseState> {
    phases.iter().find(|phase| phase.title == title)
}
