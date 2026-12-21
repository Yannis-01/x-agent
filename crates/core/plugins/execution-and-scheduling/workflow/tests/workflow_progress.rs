//! 进度聚合、控制动作与续跑前缀的集成测试。

use codeagent_plugin_execution_plans::workflow::runs::control::{ControlAction, apply};
use codeagent_plugin_execution_plans::workflow::runs::journal::JournalEvent;
use codeagent_plugin_execution_plans::workflow::runs::progress::{ProgressEntry, entries};
use codeagent_plugin_execution_plans::workflow::runs::resume::{
    AgentFingerprint, ReusableResult, reusable_prefix,
};
use codeagent_plugin_execution_plans::workflow::runs::state::{
    AgentStatus, PhaseState, RunState, RunStatus,
};

fn state_with_phases() -> RunState {
    let mut state = RunState::new("run-1", "demo", 1);
    state.phases = vec![PhaseState::new("规划"), PhaseState::new("执行")];
    state
}

#[test]
fn progress_lists_phases_then_agents() {
    let mut state = state_with_phases();
    state.enter_phase("规划").expect("enter");
    state.complete_phase("规划").expect("complete");
    let agent_id = state.enqueue_agent(Some("step-a".to_owned()), "步骤 A");
    state.start_agent(&agent_id).expect("start");
    state.complete_agent(&agent_id).expect("complete agent");

    let entries = entries(&state, 0);
    assert_eq!(
        entries,
        [
            ProgressEntry::Phase {
                title: "规划".to_owned(),
                completed: true,
            },
            ProgressEntry::Phase {
                title: "执行".to_owned(),
                completed: false,
            },
            ProgressEntry::Agent {
                agent_id,
                label: "步骤 A".to_owned(),
                status: AgentStatus::Completed,
                attempts: 0,
                error: None,
            },
        ]
    );
}

#[test]
fn progress_trims_to_recent_agents() {
    let mut state = RunState::new("run-1", "demo", 1);
    for index in 0..3 {
        state.enqueue_agent(None, format!("步骤 {index}"));
    }
    let entries = entries(&state, 2);
    assert_eq!(entries.len(), 2);
    assert_eq!(
        entries[0],
        ProgressEntry::Agent {
            agent_id: state.agents[1].agent_id.clone(),
            label: "步骤 1".to_owned(),
            status: AgentStatus::Queued,
            attempts: 0,
            error: None,
        }
    );
}

#[test]
fn phase_transitions_reject_invalid_order() {
    let mut state = state_with_phases();
    assert!(
        state.complete_phase("规划").is_err(),
        "cannot complete before enter"
    );
    state.enter_phase("规划").expect("enter");
    assert!(state.enter_phase("规划").is_err(), "cannot enter twice");
    assert!(state.complete_phase("缺失").is_err(), "unknown phase");
}

#[test]
fn skip_keeps_run_running_and_journals() {
    let mut state = RunState::new("run-1", "demo", 1);
    let agent_id = state.enqueue_agent(None, "步骤");
    let outcome = apply(
        &mut state,
        ControlAction::Skip {
            agent_id: agent_id.clone(),
        },
    )
    .expect("skip");
    assert_eq!(outcome.journal, JournalEvent::AgentSkipped { agent_id });
    assert!(!outcome.dispatch_retry);
    assert_eq!(state.status, RunStatus::Running);
}

#[test]
fn retry_requires_failed_and_returns_dispatch() {
    let mut state = RunState::new("run-1", "demo", 1);
    let agent_id = state.enqueue_agent(Some("step-a".to_owned()), "步骤");
    assert!(
        apply(
            &mut state,
            ControlAction::Retry {
                agent_id: agent_id.clone(),
            }
        )
        .is_err(),
        "queued agent cannot be retried"
    );
    state.start_agent(&agent_id).expect("start");
    state.fail_agent(&agent_id, "boom").expect("fail");
    let outcome = apply(
        &mut state,
        ControlAction::Retry {
            agent_id: agent_id.clone(),
        },
    )
    .expect("retry");
    assert!(outcome.dispatch_retry);
    assert_eq!(
        outcome.journal,
        JournalEvent::AgentQueued {
            agent_id,
            key: Some("step-a".to_owned()),
            label: "步骤".to_owned(),
        }
    );
    assert_eq!(state.agent(&state.agents[0].agent_id).unwrap().attempts, 1);
}

#[test]
fn abort_is_terminal_and_journaled() {
    let mut state = RunState::new("run-1", "demo", 1);
    let outcome = apply(&mut state, ControlAction::Abort { at_ms: 7 }).expect("abort");
    assert_eq!(state.status, RunStatus::Stopped);
    assert_eq!(
        outcome.journal,
        JournalEvent::RunFinished {
            status: RunStatus::Stopped,
        }
    );
    assert!(apply(&mut state, ControlAction::Abort { at_ms: 8 }).is_err());
}

#[test]
fn resume_prefix_stops_at_the_first_mismatch() {
    let previous = vec![
        ReusableResult {
            fingerprint: AgentFingerprint::new("a", "{}", "{}"),
            value: serde_json::json!(1),
        },
        ReusableResult {
            fingerprint: AgentFingerprint::new("b", "{}", "{}"),
            value: serde_json::json!(2),
        },
    ];
    let next = vec![
        AgentFingerprint::new("a", "{}", "{}"),
        AgentFingerprint::new("c", "{}", "{}"),
    ];
    assert_eq!(reusable_prefix(&previous, &next), 1);
}

#[test]
fn resume_reuses_nothing_when_run_args_differ() {
    let previous = vec![ReusableResult {
        fingerprint: AgentFingerprint::new("a", "{}", "{\"x\":1}"),
        value: serde_json::json!(1),
    }];
    let next = vec![AgentFingerprint::new("a", "{}", "{\"x\":2}")];
    assert_eq!(reusable_prefix(&previous, &next), 0);
    assert_eq!(reusable_prefix(&[], &next), 0);
}
