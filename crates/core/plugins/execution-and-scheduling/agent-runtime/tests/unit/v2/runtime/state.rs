//! 状态机迁移表、事件与对外状态计算的穷举测试。

use crate::v2::runtime::state::*;

fn machine(agent_status: AgentStatus, loop_status: LoopStatus) -> AgentState {
    let mut state = new_state();
    state.agent_status = agent_status;
    state.loop_status = loop_status;
    state
}

fn identity() -> AgentIdentity {
    AgentIdentity {
        runtime_id: "runtime-1".into(),
        session_id: "session-1".into(),
        agent_instance_id: "instance-1".into(),
        ..AgentIdentity::default()
    }
}

const AGENT_ACTIONS: [AgentAction; 6] = [
    AgentAction::Create,
    AgentAction::Run,
    AgentAction::Ask,
    AgentAction::Reply,
    AgentAction::Abort,
    AgentAction::Dispose,
];

#[test]
fn new_state_is_creating_with_idle_loop_and_busy() {
    let state = new_state();
    assert_eq!(state.agent_status, AgentStatus::Creating);
    assert_eq!(state.loop_status, LoopStatus::Idle);
    assert_eq!(state.status, VisibilityStatus::Busy);
}

/// Agent 级迁移表：逐格断言允许/拒绝与目标状态。
#[test]
fn agent_action_table() {
    use AgentStatus::*;
    let expected = |status: AgentStatus, action: AgentAction| match (status, action) {
        (Creating, AgentAction::Create) => Some(Creating),
        (Creating | Idle | Pending | Disposing, AgentAction::Run) => Some(Running),
        (Running, AgentAction::Ask) => Some(Pending),
        (Pending, AgentAction::Reply) => Some(Running),
        (Creating | Running | Pending, AgentAction::Abort) => Some(Aborting),
        (Creating | Running | Pending | Aborting | Idle, AgentAction::Dispose) => Some(Disposing),
        _ => None,
    };
    for status in [
        Creating, Running, Pending, Aborting, Idle, Disposing, Disposed,
    ] {
        for action in AGENT_ACTIONS {
            let state = machine(status, LoopStatus::Idle);
            let result = authorize(&state, Action::Agent(action), false);
            match expected(status, action) {
                Some(target) => {
                    let step = result.expect("action must be allowed");
                    assert_eq!(step.from, status);
                    assert_eq!(step.to, target);
                    assert_eq!(step.loop_to, LoopStatus::Idle, "agent action keeps loop");
                }
                None => {
                    let error = result.expect_err("action must be rejected");
                    assert_eq!(error.status, status);
                    assert_eq!(error.action, Action::Agent(action));
                }
            }
        }
    }
}

/// Loop 级迁移表：运行前只能从 Agent Running + Loop Idle 启动。
#[test]
fn loop_run_table() {
    for status in [
        AgentStatus::Creating,
        AgentStatus::Running,
        AgentStatus::Pending,
        AgentStatus::Aborting,
        AgentStatus::Idle,
        AgentStatus::Disposing,
        AgentStatus::Disposed,
    ] {
        let state = machine(status, LoopStatus::Idle);
        let result = authorize(&state, Action::Loop(LoopAction::Run), false);
        if status == AgentStatus::Running {
            let step = result.expect("running agent may start the loop");
            assert_eq!(step.to, AgentStatus::Running);
            assert_eq!(step.loop_to, LoopStatus::Running);
            assert_eq!(step.event, AgentEvent::LoopStarted);
        } else {
            assert!(result.is_err(), "only a running agent starts a loop");
        }
    }
    let running = machine(AgentStatus::Running, LoopStatus::Running);
    assert!(authorize(&running, Action::Loop(LoopAction::Run), false).is_err());
}

#[test]
fn loop_abort_table() {
    for loop_status in [
        LoopStatus::Idle,
        LoopStatus::Running,
        LoopStatus::Interrupting,
    ] {
        for status in [
            AgentStatus::Creating,
            AgentStatus::Running,
            AgentStatus::Pending,
            AgentStatus::Aborting,
            AgentStatus::Idle,
            AgentStatus::Disposing,
            AgentStatus::Disposed,
        ] {
            let state = machine(status, loop_status);
            let result = authorize(&state, Action::Loop(LoopAction::Abort), false);
            let allowed = loop_status == LoopStatus::Running
                && matches!(
                    status,
                    AgentStatus::Running | AgentStatus::Aborting | AgentStatus::Disposing
                );
            if allowed {
                let step = result.expect("abort allowed");
                assert_eq!(step.to, status, "agent status is unchanged by loop abort");
                assert_eq!(step.loop_to, LoopStatus::Interrupting);
                assert_eq!(step.event, AgentEvent::LoopAborted);
            } else {
                assert!(result.is_err());
            }
        }
    }
}

#[test]
fn loop_finish_table() {
    for loop_status in [
        LoopStatus::Idle,
        LoopStatus::Running,
        LoopStatus::Interrupting,
    ] {
        for status in [
            AgentStatus::Creating,
            AgentStatus::Running,
            AgentStatus::Pending,
            AgentStatus::Aborting,
            AgentStatus::Idle,
            AgentStatus::Disposing,
            AgentStatus::Disposed,
        ] {
            let allowed = matches!(loop_status, LoopStatus::Running | LoopStatus::Interrupting)
                && matches!(
                    status,
                    AgentStatus::Running | AgentStatus::Aborting | AgentStatus::Disposing
                );
            for has_pending in [false, true] {
                let state = machine(status, loop_status);
                let result = authorize(&state, Action::Loop(LoopAction::Finish), has_pending);
                if !allowed {
                    assert!(result.is_err());
                    continue;
                }
                let step = result.expect("finish allowed");
                assert_eq!(step.loop_to, LoopStatus::Idle);
                let target = match status {
                    AgentStatus::Disposing => AgentStatus::Disposing,
                    _ if has_pending => AgentStatus::Running,
                    _ => AgentStatus::Idle,
                };
                assert_eq!(step.to, target);
                assert_eq!(step.event, AgentEvent::LoopFinished);
            }
        }
    }
}

#[test]
fn apply_moves_both_axes_and_emits_names() {
    let mut state = new_state();
    let step = authorize(&state, Action::Agent(AgentAction::Create), false).unwrap();
    assert_eq!(step.event, AgentEvent::Created);
    apply(&mut state, step, InstanceFacts::default());
    assert_eq!(state.agent_status, AgentStatus::Creating);

    let step = authorize(&state, Action::Agent(AgentAction::Run), false).unwrap();
    apply(&mut state, step, InstanceFacts::default());
    let step = authorize(&state, Action::Loop(LoopAction::Run), false).unwrap();
    apply(&mut state, step, InstanceFacts::default());
    assert_eq!(state.agent_status, AgentStatus::Running);
    assert_eq!(state.loop_status, LoopStatus::Running);
    assert_eq!(state.status, VisibilityStatus::Busy);

    let step = authorize(&state, Action::Loop(LoopAction::Finish), false).unwrap();
    apply(&mut state, step, InstanceFacts::default());
    assert_eq!(state.agent_status, AgentStatus::Idle);
    assert_eq!(state.loop_status, LoopStatus::Idle);
    assert_eq!(state.status, VisibilityStatus::Idle);

    assert_eq!(AgentEvent::Created.name(), "agent-runtime/agent.created");
    assert_eq!(AgentEvent::Started.name(), "agent-runtime/agent.started");
    assert_eq!(AgentEvent::Asked.name(), "agent-runtime/agent.asked");
    assert_eq!(AgentEvent::Replied.name(), "agent-runtime/agent.replied");
    assert_eq!(AgentEvent::Aborted.name(), "agent-runtime/agent.aborting");
    assert_eq!(
        AgentEvent::Disposing.name(),
        "agent-runtime/agent.disposing"
    );
    assert_eq!(AgentEvent::Disposed.name(), "agent-runtime/agent.disposed");
    assert_eq!(AgentEvent::LoopStarted.name(), "agent-runtime/loop.started");
    assert_eq!(
        AgentEvent::LoopAborted.name(),
        "agent-runtime/loop.aborting"
    );
    assert_eq!(
        AgentEvent::LoopFinished.name(),
        "agent-runtime/agent.completed"
    );
}

/// ask/reply 只在运行与等待之间迁移，并保持 Loop 状态不变。
#[test]
fn ask_and_reply_toggle_requires_action() {
    let mut state = machine(AgentStatus::Running, LoopStatus::Running);
    let step = authorize(&state, Action::Agent(AgentAction::Ask), false).unwrap();
    assert_eq!(step.event, AgentEvent::Asked);
    apply(&mut state, step, InstanceFacts { active_run: true });
    assert_eq!(state.agent_status, AgentStatus::Pending);
    assert_eq!(state.loop_status, LoopStatus::Running);
    assert_eq!(state.status, VisibilityStatus::RequiresAction);

    let step = authorize(&state, Action::Agent(AgentAction::Reply), false).unwrap();
    assert_eq!(step.event, AgentEvent::Replied);
    apply(&mut state, step, InstanceFacts { active_run: true });
    assert_eq!(state.agent_status, AgentStatus::Running);
    assert_eq!(state.loop_status, LoopStatus::Running);
    assert_eq!(state.status, VisibilityStatus::Busy);
}

#[test]
fn complete_dispose_only_from_disposing() {
    let mut state = machine(AgentStatus::Running, LoopStatus::Running);
    assert_eq!(complete_dispose(&mut state, InstanceFacts::default()), None);
    assert_eq!(state.agent_status, AgentStatus::Running);

    let mut state = machine(AgentStatus::Disposing, LoopStatus::Idle);
    assert_eq!(
        complete_dispose(&mut state, InstanceFacts::default()),
        Some(AgentEvent::Disposed)
    );
    assert_eq!(state.agent_status, AgentStatus::Disposed);
    assert_eq!(
        complete_dispose(&mut state, InstanceFacts::default()),
        None,
        "terminal state is stable"
    );
    assert_eq!(state.status, VisibilityStatus::Idle);
}

#[test]
fn complete_run_without_loop_lands_idle_or_running() {
    let mut state = machine(AgentStatus::Creating, LoopStatus::Idle);
    complete_run(&mut state, false, InstanceFacts::default());
    assert_eq!(state.agent_status, AgentStatus::Idle);
    assert_eq!(state.status, VisibilityStatus::Idle);

    let mut state = machine(AgentStatus::Running, LoopStatus::Idle);
    complete_run(&mut state, true, InstanceFacts::default());
    assert_eq!(state.agent_status, AgentStatus::Running);
    assert_eq!(state.status, VisibilityStatus::Busy);

    let mut state = machine(AgentStatus::Aborting, LoopStatus::Idle);
    complete_run(&mut state, false, InstanceFacts::default());
    assert_eq!(state.agent_status, AgentStatus::Idle);

    let mut state = machine(AgentStatus::Disposing, LoopStatus::Idle);
    complete_run(&mut state, true, InstanceFacts::default());
    assert_eq!(
        state.agent_status,
        AgentStatus::Disposing,
        "shutdown keeps the disposing state"
    );

    let mut state = machine(AgentStatus::Disposed, LoopStatus::Idle);
    complete_run(&mut state, true, InstanceFacts::default());
    assert_eq!(state.agent_status, AgentStatus::Disposed);
}

/// 对外状态矩阵：`busy` 覆盖创建/运行/中止/关闭中，`Pending` 是 requires_action，
/// 以及 Idle 但仍有活动 Run 的情况。
#[test]
fn compute_status_matrix() {
    use AgentStatus::*;
    let busy = [Creating, Running, Aborting, Disposing];
    for status in busy {
        for active_run in [false, true] {
            assert_eq!(
                compute_status(status, LoopStatus::Running, InstanceFacts { active_run }),
                VisibilityStatus::Busy,
                "{status:?} must be busy"
            );
        }
    }
    for loop_status in [
        LoopStatus::Idle,
        LoopStatus::Running,
        LoopStatus::Interrupting,
    ] {
        for active_run in [false, true] {
            assert_eq!(
                compute_status(Pending, loop_status, InstanceFacts { active_run }),
                VisibilityStatus::RequiresAction,
                "pending asks for a reply"
            );
        }
    }
    for loop_status in [LoopStatus::Idle, LoopStatus::Running] {
        for active_run in [false, true] {
            let expected = if active_run || loop_status != LoopStatus::Idle {
                VisibilityStatus::Busy
            } else {
                VisibilityStatus::Idle
            };
            assert_eq!(
                compute_status(Idle, loop_status, InstanceFacts { active_run }),
                expected
            );
        }
    }
    for loop_status in [LoopStatus::Idle, LoopStatus::Running] {
        for active_run in [false, true] {
            assert_eq!(
                compute_status(Disposed, loop_status, InstanceFacts { active_run }),
                VisibilityStatus::Idle,
                "disposed is terminal idle"
            );
        }
    }
}

#[test]
fn snapshot_wraps_identity_and_agent_state() {
    let snapshot = AgentSnapshot {
        identity: identity(),
        agent_state: machine(AgentStatus::Running, LoopStatus::Running),
        interactive: true,
    };
    assert_eq!(snapshot.identity.session_id.as_str(), "session-1");
    assert_eq!(snapshot.agent_state.agent_status, AgentStatus::Running);
    assert_eq!(snapshot.agent_state.loop_status, LoopStatus::Running);
    assert!(snapshot.interactive);
}

/// 常量迁移表必须与 authorize 的 match 完全一致。
#[test]
fn explicit_transition_constants_match_authorize() {
    use AgentStatus::*;
    let expected = |status, action| {
        AGENT_TRANSITIONS
            .iter()
            .find(|(from, candidate, _)| *from == status && *candidate == action)
            .map(|(_, _, to)| *to)
    };
    for status in [
        Creating, Running, Pending, Aborting, Idle, Disposing, Disposed,
    ] {
        for action in AGENT_ACTIONS {
            let result = authorize(
                &machine(status, LoopStatus::Idle),
                Action::Agent(action),
                false,
            );
            match expected(status, action) {
                Some(target) => {
                    let step = result.expect("const table row must be allowed");
                    assert_eq!(step.to, target);
                }
                None => assert!(result.is_err(), "{status:?} x {action:?} must be rejected"),
            }
        }
    }

    for (status, action, loop_target) in LOOP_TRANSITIONS {
        let loop_status = if *action == LoopAction::Run {
            LoopStatus::Idle
        } else {
            LoopStatus::Running
        };
        let step = authorize(&machine(*status, loop_status), Action::Loop(*action), false)
            .expect("const loop row must be allowed");
        assert_eq!(step.loop_to, *loop_target);
    }
}

/// 对外 status 是缓存在 AgentState 里的派生值，refresh 时写回。
#[test]
fn cached_visibility_status_is_refreshed_on_demand() {
    let mut state = new_state();
    assert_eq!(state.status, VisibilityStatus::Busy, "creating is busy");

    let step = authorize(&state, Action::Agent(AgentAction::Create), false).unwrap();
    apply(&mut state, step, InstanceFacts::default());
    assert_eq!(
        refresh(&mut state, InstanceFacts::default()),
        VisibilityStatus::Busy
    );

    complete_run(&mut state, false, InstanceFacts::default());
    assert_eq!(
        refresh(&mut state, InstanceFacts::default()),
        VisibilityStatus::Idle
    );
    assert_eq!(state.status, VisibilityStatus::Idle);

    assert_eq!(
        refresh(&mut state, InstanceFacts { active_run: true }),
        VisibilityStatus::Busy
    );
    assert_eq!(
        state.status,
        VisibilityStatus::Busy,
        "refresh writes the value back"
    );
}
