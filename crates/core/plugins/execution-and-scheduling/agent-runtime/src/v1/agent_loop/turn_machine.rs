use core_contracts::{Budget, CancellationToken, KernelError, TurnId, TurnState};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug)]
pub struct TurnMachine {
    pub turn_id: TurnId,
    pub state: TurnState,
    pub state_version: i64,
    pub budget: Budget,
    cancellation: CancellationToken,
    execution_claimed: AtomicBool,
}

impl TurnMachine {
    pub fn consume_step(&mut self) -> Result<(), KernelError> {
        if self.budget.used_steps >= self.budget.max_steps {
            return Err(KernelError::BudgetExceeded);
        }
        self.budget.used_steps += 1;
        Ok(())
    }

    pub fn consume_tool_call(&mut self) -> Result<(), KernelError> {
        if self.budget.used_tool_calls >= self.budget.max_tool_calls {
            return Err(KernelError::BudgetExceeded);
        }
        self.budget.used_tool_calls += 1;
        Ok(())
    }

    /// 创建处于 `Created` 状态、拥有独立取消标记的 Turn。
    pub fn new(turn_id: TurnId, budget: Budget) -> Self {
        Self {
            turn_id,
            state: TurnState::Created,
            state_version: 0,
            budget,
            cancellation: CancellationToken::new(),
            execution_claimed: AtomicBool::new(false),
        }
    }

    /// 从活动 Turn 取得一次执行权。返回的工作副本保留原 Turn 的取消信号。
    pub fn claim_execution(&self) -> Option<Self> {
        if self.state != TurnState::Running || self.execution_claimed.swap(true, Ordering::AcqRel) {
            return None;
        }
        // 提交失败时保留执行权占用，防止重播已开始的调用。
        Some(Self {
            turn_id: self.turn_id.clone(),
            state: self.state,
            state_version: self.state_version,
            budget: self.budget,
            cancellation: self.cancellation.clone(),
            execution_claimed: AtomicBool::new(true),
        })
    }

    /// 应用层在持有状态锁时判断等待中的执行租约是否属于当前进程。
    pub fn has_execution_claim(&self) -> bool {
        self.execution_claimed.load(Ordering::Acquire)
    }

    /// 应用成功持久化可重新取得的审批检查点后，释放内存中的旧租约。
    pub fn release_waiting_execution(&self) {
        if self.state == TurnState::WaitingApproval {
            self.execution_claimed.store(false, Ordering::Release);
        }
    }

    pub fn transition(&mut self, next: TurnState) -> Result<(), KernelError> {
        self.transition_path(&[next])
    }

    /// 校验整条迁移路径后再更新状态和版本，避免只执行了一半。
    pub fn transition_path(&mut self, path: &[TurnState]) -> Result<(), KernelError> {
        let mut state = self.state;
        let mut state_version = self.state_version;
        for &next in path {
            if !allowed(state, next) {
                return Err(KernelError::InvalidTransition {
                    from: state,
                    to: next,
                });
            }
            state_version = state_version
                .checked_add(1)
                .ok_or(KernelError::StateVersionExhausted)?;
            state = next;
        }
        self.state = state;
        self.state_version = state_version;
        Ok(())
    }

    pub fn cancel(&self) {
        self.cancellation.cancel();
    }
    /// 返回和本 Turn 共享的取消标记，供持有执行租约的应用层终止调用。
    pub fn cancellation_token(&self) -> CancellationToken {
        self.cancellation.clone()
    }
    pub fn is_cancelled(&self) -> bool {
        self.cancellation.is_cancelled()
    }

    pub fn check_cancelled(&self) -> Result<(), KernelError> {
        if self.is_cancelled() {
            Err(KernelError::Cancelled)
        } else {
            Ok(())
        }
    }
}

fn allowed(from: TurnState, to: TurnState) -> bool {
    // 该表是可执行的状态机定义。集中维护可以防止调用方自行发明迁移路径。
    use TurnState::*;
    matches!(
        (from, to),
        (Created, Admitted)
            | (Admitted, Running)
            | (
                Running,
                Committing | WaitingApproval | Failed | Cancelled | Suspended | Reconcile
            )
            | (WaitingApproval, Running | Failed | Cancelled | Suspended)
            | (Committing, Completed | Failed | Cancelled | Suspended)
            | (Failed, Recovering)
            | (Cancelled, Recovering)
            | (Suspended, Recovering | WaitingApproval)
            | (Recovering, Running | Reconcile | Suspended | Failed)
            | (Reconcile, Running | Suspended | Failed)
    )
}
