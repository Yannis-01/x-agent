//! 插件运行生命周期与合法状态迁移。

use thiserror::Error;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LifecycleState {
    Prepared,
    Starting,
    Active,
    Degraded,
    Unhealthy,
    Draining,
    Stopped,
    Failed,
    Revoked,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LifecycleController {
    state: LifecycleState,
}

#[derive(Debug, Error, Eq, PartialEq)]
#[error("invalid plugin lifecycle transition from {from:?} to {to:?}")]
pub struct LifecycleTransitionError {
    pub from: LifecycleState,
    pub to: LifecycleState,
}

impl LifecycleController {
    /// 创建尚未启动的插件生命周期控制器。
    pub fn new() -> Self {
        Self {
            state: LifecycleState::Prepared,
        }
    }
    pub fn state(&self) -> LifecycleState {
        self.state
    }
    pub fn transition(&mut self, next: LifecycleState) -> Result<(), LifecycleTransitionError> {
        // 生命周期迁移集中在此处，避免升级、排空和撤销流程各自维护规则。
        if Self::allowed(self.state, next) {
            self.state = next;
            Ok(())
        } else {
            Err(LifecycleTransitionError {
                from: self.state,
                to: next,
            })
        }
    }
    fn allowed(from: LifecycleState, to: LifecycleState) -> bool {
        matches!(
            (from, to),
            (LifecycleState::Prepared, LifecycleState::Starting)
                | (LifecycleState::Starting, LifecycleState::Active)
                | (LifecycleState::Starting, LifecycleState::Failed)
                | (LifecycleState::Active, LifecycleState::Degraded)
                | (LifecycleState::Active, LifecycleState::Unhealthy)
                | (LifecycleState::Active, LifecycleState::Draining)
                | (LifecycleState::Degraded, LifecycleState::Active)
                | (LifecycleState::Degraded, LifecycleState::Unhealthy)
                | (LifecycleState::Unhealthy, LifecycleState::Starting)
                | (LifecycleState::Failed, LifecycleState::Starting)
                | (LifecycleState::Stopped, LifecycleState::Starting)
                | (LifecycleState::Draining, LifecycleState::Active)
                | (LifecycleState::Draining, LifecycleState::Stopped)
                | (LifecycleState::Prepared, LifecycleState::Revoked)
                | (LifecycleState::Starting, LifecycleState::Revoked)
                | (LifecycleState::Failed, LifecycleState::Revoked)
                | (LifecycleState::Stopped, LifecycleState::Revoked)
                | (LifecycleState::Active, LifecycleState::Revoked)
                | (LifecycleState::Degraded, LifecycleState::Revoked)
                | (LifecycleState::Unhealthy, LifecycleState::Revoked)
        )
    }
}
impl Default for LifecycleController {
    fn default() -> Self {
        Self::new()
    }
}
