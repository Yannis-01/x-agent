//! 运行控制动作：中止、跳过、重试。
//!
//! 每个动作先做状态校验，再改内存状态并给出要追加的归档事件；重试额外返回
//! "需要重新派发"的标记。派发本身不在这里做。

use crate::workflow::runs::journal::JournalEvent;
use crate::workflow::runs::state::{RunState, TransitionError};

/// 一次控制动作。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ControlAction {
    /// 中止运行。
    Abort {
        /// 收敛时刻（Unix 毫秒）。
        at_ms: u64,
    },
    /// 跳过某个代理。
    Skip {
        /// 代理标识。
        agent_id: String,
    },
    /// 重试某个失败代理。
    Retry {
        /// 代理标识。
        agent_id: String,
    },
}

/// 控制动作的结果：要追加的归档事件，以及是否需要重新派发。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ControlOutcome {
    /// 追加到运行归档的事件。
    pub journal: JournalEvent,
    /// 重试时为 `true`，表示调用方需要重新派发该代理。
    pub dispatch_retry: bool,
}

/// 执行一次控制动作。
pub fn apply(
    state: &mut RunState,
    action: ControlAction,
) -> Result<ControlOutcome, TransitionError> {
    match action {
        ControlAction::Abort { at_ms } => {
            state.abort(at_ms)?;
            Ok(ControlOutcome {
                journal: JournalEvent::RunFinished {
                    status: state.status,
                },
                dispatch_retry: false,
            })
        }
        ControlAction::Skip { agent_id } => {
            state.skip_agent(&agent_id)?;
            Ok(ControlOutcome {
                journal: JournalEvent::AgentSkipped { agent_id },
                dispatch_retry: false,
            })
        }
        ControlAction::Retry { agent_id } => {
            state.retry_agent(&agent_id)?;
            let agent = state.agent(&agent_id).ok_or(TransitionError {
                from: "unknown",
                action: "retry",
            })?;
            Ok(ControlOutcome {
                journal: JournalEvent::AgentQueued {
                    agent_id: agent_id.clone(),
                    key: agent.key.clone(),
                    label: agent.label.clone(),
                },
                dispatch_retry: true,
            })
        }
    }
}
