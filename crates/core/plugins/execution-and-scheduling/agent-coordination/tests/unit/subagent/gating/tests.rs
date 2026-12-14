//! `DispatchGate` 的行为：并发计数、深度校验、槽位释放与深度台账。
//!
//! 这些用例直接驱动私有的计数容器，因此通过 `src/subagent/gating.rs` 里的
//! `#[cfg(test)]` + `#[path]` 入口挂进 lib 测试目标。

use super::*;
use agent_runtime_contracts::execution_and_scheduling::AgentPresenter;

#[test]
fn the_eleventh_concurrent_dispatch_is_refused_with_the_numbers() {
    let gate = DispatchGate::new(GateSettings::from_pairs(&[]));
    let session = SessionId::from("parent");
    let mut slots = Vec::new();
    for _ in 0..10 {
        slots.push(gate.reserve(&session, 0).expect("slot"));
    }

    // 并发与深度都没超时占满十个槽位；第十一次是并发拒绝，数字是「当前 10，上限 10」。
    let error = gate.reserve(&session, 0).unwrap_err();
    assert_eq!(
        error.to_string(),
        "10 running subagents exceed the limit 10"
    );
    assert_eq!(
        gate.running(&session),
        10,
        "a refused dispatch takes no slot"
    );

    drop(slots);
    assert_eq!(gate.running(&session), 0);
}

#[test]
fn releasing_a_slot_lets_the_next_dispatch_through() {
    let gate = DispatchGate::new(GateSettings::from_pairs(&[]));
    let session = SessionId::from("parent");
    let first = gate.reserve(&session, 0).unwrap();
    first.release();
    assert_eq!(gate.running(&session), 0);
    let renewed = gate.reserve(&session, 0).unwrap();
    assert_eq!(gate.running(&session), 1);
    renewed.release();
    assert_eq!(gate.running(&session), 0);
}

#[test]
fn depth_five_is_allowed_and_depth_six_is_refused() {
    let gate = DispatchGate::new(GateSettings::from_pairs(&[]));
    let session = SessionId::from("parent");
    let slot = gate.reserve(&session, 5).unwrap();
    assert_eq!(
        gate.reserve(&session, 6).unwrap_err().to_string(),
        "nested agent depth 6 exceeds the limit 5"
    );
    slot.release();
    assert_eq!(gate.running(&session), 0);
}

#[test]
fn a_dropped_slot_does_not_leak_a_count() {
    let gate = DispatchGate::new(GateSettings::from_pairs(&[]));
    let session = SessionId::from("parent");
    let slot = gate.reserve(&session, 0).unwrap();
    drop(slot);
    assert_eq!(gate.running(&session), 0);
}

#[test]
fn two_parent_sessions_are_counted_independently() {
    let gate = DispatchGate::new(GateSettings::from_pairs(&[]));
    let busy = SessionId::from("busy");
    let idle = SessionId::from("idle");
    let mut slots = Vec::new();
    for _ in 0..10 {
        slots.push(gate.reserve(&busy, 0).expect("slot"));
    }

    // 满额的会话不连坐另一个会话：并发预算是按父会话分别计的。
    let other = gate.reserve(&idle, 0).expect("slot of another session");
    assert_eq!(gate.running(&busy), 10);
    assert_eq!(gate.running(&idle), 1);

    other.release();
    slots.clear();
    assert_eq!(gate.running(&busy), 0);
    assert_eq!(gate.running(&idle), 0);
}

#[test]
fn recording_a_child_depth_makes_it_queryable() {
    let gate = DispatchGate::new(GateSettings::from_pairs(&[]));
    let child = AgentId::from("child");
    assert_eq!(
        gate.depth_of(&child),
        None,
        "an unrecorded agent has no depth"
    );

    gate.record_depth(&child, 1);
    assert_eq!(gate.depth_of(&child), Some(1));
    assert_eq!(gate.depth_of(&AgentId::from("unknown")), None);

    // 同一子代理重复登记时以最后一次为准：续命后的深度由新的派发决定。
    gate.record_depth(&child, 2);
    assert_eq!(gate.depth_of(&child), Some(2));
}

#[test]
fn releasing_twice_does_not_double_decrement() {
    let gate = DispatchGate::new(GateSettings::from_pairs(&[]));
    let session = SessionId::from("parent");
    let first = gate.reserve(&session, 0).unwrap();
    let second = gate.reserve(&session, 0).unwrap();
    assert_eq!(gate.running(&session), 2);

    // `release` 消耗槽位后 `Drop` 还会再跑一次，这一次必须什么都不做。
    first.release();
    assert_eq!(gate.running(&session), 1);

    second.release();
    assert_eq!(gate.running(&session), 0);
}

#[test]
fn the_depth_check_runs_before_the_concurrency_check() {
    let settings = GateSettings {
        max_running_subagents_per_session: 1,
        ..GateSettings::default()
    };
    let gate = DispatchGate::new(settings);
    let session = SessionId::from("parent");
    let slot = gate.reserve(&session, 0).unwrap();

    // 并发与深度同时超限时报深度：判定先后是固定的契约，错误报告的是最先失败的检查。
    let error = gate.reserve(&session, 6).unwrap_err();
    assert_eq!(
        error.to_string(),
        "nested agent depth 6 exceeds the limit 5"
    );
    slot.release();
}

#[test]
fn the_session_view_reads_the_same_counter() {
    let gate = DispatchGate::new(GateSettings::from_pairs(&[]));
    let session = SessionId::from("parent");
    assert_eq!(gate.session_state(&session).running(), 0);
    assert!(
        gate.session_state(&session).records().is_empty(),
        "a fresh session has no dispatch records"
    );

    let slot = gate.reserve(&session, 0).unwrap();
    assert_eq!(gate.session_state(&session).running(), 1);
    slot.release();
    assert_eq!(gate.session_state(&session).running(), 0);
}

/// 构造一条最小的派发记录：只填台账关心的字段，计划本身取默认值。
fn record(agent_id: &str, parent_session: &str) -> DispatchRecord {
    let now = chrono::Utc::now();
    DispatchRecord {
        plan: crate::subagent::types::DispatchPlan {
            agent_id: AgentId::from(agent_id),
            caller: agent_coordination_contracts::subagent::CallerContext {
                session_id: SessionId::from(parent_session),
                agent_id: AgentId::from("lead"),
                agent_type: None,
            },
            parent_session_id: SessionId::from(parent_session),
            parent_agent_id: Some(AgentId::from("lead")),
            depth: 1,
            form: agent_coordination_contracts::subagent::SubagentForm::Sync,
            definition_name: "reviewer".to_owned(),
            system_prompt: "You review changes.".to_owned(),
            presenter: AgentPresenter {
                tool_policy: None,
                model: None,
                permission_mode: None,
                max_turns: None,

                ..AgentPresenter::default()
            },
            isolation: None,
            cwd: None,
            input: agent_coordination_contracts::subagent::DispatchInput::default(),
        },
        status: agent_coordination_contracts::subagent::SubagentStatus::Pending,
        terminating: false,
        submission_id: None,
        task_id: None,
        summary: None,
        error_type: None,
        created_at: now,
        updated_at: now,
        terminal_at: None,
    }
}

#[test]
fn a_record_is_filed_under_its_parent_session() {
    let gate = DispatchGate::new(GateSettings::from_pairs(&[]));
    let parent = SessionId::from("parent");
    let child = AgentId::from("child");
    gate.upsert_record(&parent, record("child", "parent"));

    assert_eq!(
        gate.record(&child).map(|record| record.plan.agent_id),
        Some(child.clone()),
        "a filed record can be read back by agent id"
    );
    assert!(
        gate.record(&AgentId::from("ghost")).is_none(),
        "an unfiled agent has no record"
    );
    assert_eq!(
        gate.session_state(&parent)
            .records()
            .keys()
            .cloned()
            .collect::<Vec<AgentId>>(),
        vec![child],
        "the record is part of the parent session's ledger"
    );
}

#[test]
fn a_record_is_found_whatever_session_it_belongs_to() {
    let gate = DispatchGate::new(GateSettings::from_pairs(&[]));
    gate.upsert_record(&SessionId::from("one"), record("first", "one"));
    gate.upsert_record(&SessionId::from("two"), record("second", "two"));

    // 按标识查记录要跨越所有父会话：调用方只拿到子代理标识。
    assert_eq!(
        gate.record(&AgentId::from("second"))
            .map(|record| record.plan.parent_session_id),
        Some(SessionId::from("two"))
    );
}

#[test]
fn reading_a_record_through_the_closure_does_not_clone_it() {
    let gate = DispatchGate::new(GateSettings::from_pairs(&[]));
    gate.upsert_record(&SessionId::from("parent"), record("child", "parent"));

    assert_eq!(
        gate.with_record(&AgentId::from("child"), |record| record.status),
        Some(agent_coordination_contracts::subagent::SubagentStatus::Pending)
    );
    assert_eq!(
        gate.with_record(&AgentId::from("ghost"), |record| record.status),
        None
    );
}

#[test]
fn updating_a_record_happens_inside_one_write_lock() {
    let gate = DispatchGate::new(GateSettings::from_pairs(&[]));
    let child = AgentId::from("child");
    gate.upsert_record(&SessionId::from("parent"), record("child", "parent"));

    let updated = gate.update_record(&child, |record| {
        record.status = agent_coordination_contracts::subagent::SubagentStatus::Running;
        record.status
    });
    assert_eq!(
        updated,
        Some(agent_coordination_contracts::subagent::SubagentStatus::Running)
    );
    assert_eq!(
        gate.with_record(&child, |record| record.status),
        Some(agent_coordination_contracts::subagent::SubagentStatus::Running)
    );
    assert_eq!(gate.update_record(&AgentId::from("ghost"), |_| ()), None);
}
