//! 内核状态机、预算和取消语义的单元测试。

use super::*;
use core_contracts::{CancellationToken, ErrorCategory, TurnId, TurnState};

#[path = "tests/execution.rs"]
mod execution;

#[test]
fn transitions_increment_version_and_reject_invalid_edges() {
    let mut turn = TurnMachine::new(TurnId::from("t-1"), Budget::new(2, 1));
    assert!(turn.transition(TurnState::Admitted).is_ok());
    assert!(turn.transition(TurnState::Running).is_ok());
    assert_eq!(turn.state_version, 2);
    assert_eq!(
        turn.transition(TurnState::Completed),
        Err(KernelError::InvalidTransition {
            from: TurnState::Running,
            to: TurnState::Completed
        })
    );
}

#[test]
fn budget_stops_at_limit() {
    let mut turn = TurnMachine::new(TurnId::from("t-budget"), Budget::new(1, 1));
    assert!(turn.consume_step().is_ok());
    assert_eq!(turn.consume_step(), Err(KernelError::BudgetExceeded));
    assert!(turn.consume_tool_call().is_ok());
    assert_eq!(turn.consume_tool_call(), Err(KernelError::BudgetExceeded));
}

#[test]
fn cancellation_is_visible_to_kernel() {
    let turn = TurnMachine::new(TurnId::from("t-1"), Budget::new(1, 1));
    turn.cancel();
    assert_eq!(turn.check_cancelled(), Err(KernelError::Cancelled));
}
