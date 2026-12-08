//! `AgentSnapshot` 的最小构造器：存活判定的用例只需要三个状态字段。
//!
//! `AgentSnapshot` 的三个字段（`identity`、`agent_state`、`interactive`）里只有 `agent_state`
//! 参与阶段推导，身份与交互式语义对判定没有影响，因此这里把身份取缺省值、交互式按 `true`，由
//! 调用方指定 `status`/`loop_status`/`agent_status` 三个状态字段。它与 `tests/support` 里的其它
//! 替身一样是"只造形状、不带行为"的夹具。

use agent_runtime_contracts::execution_and_scheduling::{
    AgentIdentity, AgentSnapshot, AgentState, AgentStatus, LoopStatus, VisibilityStatus,
};

/// 按三个状态字段造一份快照；身份取缺省值，交互式语义按 `true`。
pub fn snapshot(
    status: VisibilityStatus,
    loop_status: LoopStatus,
    agent_status: AgentStatus,
) -> AgentSnapshot {
    AgentSnapshot {
        identity: AgentIdentity::default(),
        agent_state: AgentState {
            status,
            loop_status,
            agent_status,
        },
        interactive: true,
    }
}
