//! 存活判定的行为：阶段推导、分级阈值、缓冲期与"崩溃立即判死"。
//!
//! 全部用例都是纯函数断言：`derive_phase`/`evaluate` 只吃快照、观测到的阶段、两个单调时钟时刻
//! 与阈值，因此不需要上游服务，也不需要等真实时间——"现在"由用例给定。时间用"同一个基准 + 偏移"
//! 表示：`Instant` 之间只有差值有意义，基准在每个用例里取一次。
//!
//! 入口见 `src/team/liveness.rs` 里的 `#[cfg(test)] #[path]`。

#[path = "../../../support/agent.rs"]
mod agent;

use agent_runtime_contracts::execution_and_scheduling::{
    AgentStatus, LoopStatus, VisibilityStatus,
};

use super::*;

/// 用例唯一的成员名：报告要把它带回来。
const MEMBER: &str = "explorer";

/// 一份"运行中"的快照：可见状态与 Loop 状态都取运行中，只让调用方指定实例状态。
fn busy(agent_status: AgentStatus) -> AgentSnapshot {
    agent::snapshot(VisibilityStatus::Busy, LoopStatus::Running, agent_status)
}

/// 一份"空闲"的快照：三个状态字段都取空闲。
fn idle() -> AgentSnapshot {
    agent::snapshot(VisibilityStatus::Idle, LoopStatus::Idle, AgentStatus::Idle)
}

/// 评估一份快照：最近进展在 `age` 之前，阈值取默认值（60/300/600/60/30 + 30s 缓冲）。
fn report(snapshot: &AgentSnapshot, stage: Option<MemberPhase>, age: Duration) -> LivenessReport {
    let base = Instant::now();
    evaluate(
        &LivenessInput {
            snapshot,
            stage,
            last_progress: Some(base),
            now: base + age,
            member_name: MEMBER,
        },
        &HeartbeatThresholds::default(),
    )
}

/// 评估一份"从来没有观测到进展"的快照。
fn report_without_progress(snapshot: &AgentSnapshot, stage: Option<MemberPhase>) -> LivenessReport {
    let base = Instant::now();
    evaluate(
        &LivenessInput {
            snapshot,
            stage,
            last_progress: None,
            now: base,
            member_name: MEMBER,
        },
        &HeartbeatThresholds::default(),
    )
}

#[test]
fn a_creating_instance_is_spawning() {
    let snapshot = agent::snapshot(
        VisibilityStatus::Idle,
        LoopStatus::Idle,
        AgentStatus::Creating,
    );

    assert_eq!(derive_phase(&snapshot, None), MemberPhase::Spawning);
}

#[test]
fn a_creating_instance_past_sixty_seconds_is_stale_inside_the_grace_window() {
    let snapshot = agent::snapshot(
        VisibilityStatus::Busy,
        LoopStatus::Running,
        AgentStatus::Creating,
    );

    let report = report(&snapshot, None, Duration::from_secs(61));

    assert_eq!(report.phase, MemberPhase::Spawning);
    // 61s 超过 60s 阈值但仍在 30s 缓冲内：只是"陈旧"，还不是"死亡"。
    assert!(report.alive);
    assert_eq!(report.stale_for_ms, Some(1_000));
}

#[test]
fn a_creating_instance_past_the_grace_window_is_dead() {
    let snapshot = agent::snapshot(
        VisibilityStatus::Busy,
        LoopStatus::Running,
        AgentStatus::Creating,
    );

    let report = report(&snapshot, None, Duration::from_secs(91));

    assert_eq!(report.phase, MemberPhase::Spawning);
    assert!(!report.alive);
    assert_eq!(report.stale_for_ms, Some(31_000));
}

#[test]
fn an_idle_member_is_never_judged_dead() {
    let snapshot = idle();

    // 一天没有进展也只是"安静"：空闲是正常态，不是失联。
    let report = report(&snapshot, None, Duration::from_secs(24 * 60 * 60));

    assert_eq!(report.phase, MemberPhase::Idle);
    assert!(report.alive);
}

#[test]
fn an_idle_member_without_any_progress_is_still_alive() {
    let report = report_without_progress(&idle(), None);

    assert_eq!(report.phase, MemberPhase::Idle);
    assert!(report.alive);
    assert_eq!(report.stale_for_ms, None);
}

#[test]
fn a_busy_member_without_an_observed_stage_is_querying() {
    let snapshot = busy(AgentStatus::Running);

    // 没观测到阶段时不猜空闲：把"卡住"猜成"正常"是最坏的一种错。
    assert_eq!(derive_phase(&snapshot, None), MemberPhase::Querying);
    assert_eq!(
        report(&snapshot, None, Duration::ZERO).phase,
        MemberPhase::Querying
    );
}

#[test]
fn a_tool_running_stage_uses_the_six_hundred_second_threshold() {
    let snapshot = busy(AgentStatus::Running);

    let fresh = report(
        &snapshot,
        Some(MemberPhase::ToolRunning),
        Duration::from_secs(599),
    );
    assert_eq!(fresh.phase, MemberPhase::ToolRunning);
    assert_eq!(fresh.stale_for_ms, None);
    assert!(fresh.alive);

    let stale = report(
        &snapshot,
        Some(MemberPhase::ToolRunning),
        Duration::from_secs(601),
    );
    assert_eq!(stale.stale_for_ms, Some(1_000));
    assert!(stale.alive, "the 30s grace window has not elapsed yet");

    let dead = report(
        &snapshot,
        Some(MemberPhase::ToolRunning),
        Duration::from_secs(631),
    );
    assert!(!dead.alive);
}

#[test]
fn a_crashed_stage_is_dead_immediately() {
    let snapshot = busy(AgentStatus::Running);

    // 崩溃不经过阈值与缓冲：即使"刚刚还有进展"也算死亡。
    let report = report(&snapshot, Some(MemberPhase::Crashed), Duration::ZERO);

    assert_eq!(report.phase, MemberPhase::Crashed);
    assert!(!report.alive);
    assert_eq!(
        report.stale_for_ms, None,
        "a crash has no measurable lag to report"
    );
}

#[test]
fn stale_within_grace_stays_alive_and_just_past_grace_flips_dead() {
    let snapshot = busy(AgentStatus::Running);

    // 阈值 300s + 缓冲 30s：330s 整正好卡在边界上（不算超过），331s 越过缓冲。
    let inside = report(
        &snapshot,
        Some(MemberPhase::Querying),
        Duration::from_secs(330),
    );
    assert!(inside.alive);
    assert_eq!(inside.stale_for_ms, Some(30_000));

    let outside = report(
        &snapshot,
        Some(MemberPhase::Querying),
        Duration::from_secs(331),
    );
    assert!(!outside.alive);
    assert_eq!(outside.stale_for_ms, Some(31_000));
}

#[test]
fn stale_for_ms_is_present_only_after_the_raw_threshold() {
    let snapshot = busy(AgentStatus::Running);

    assert_eq!(
        report(
            &snapshot,
            Some(MemberPhase::Querying),
            Duration::from_secs(300)
        )
        .stale_for_ms,
        None,
        "300s is exactly the threshold, not past it"
    );
    assert_eq!(
        report(
            &snapshot,
            Some(MemberPhase::Querying),
            Duration::from_secs(301)
        )
        .stale_for_ms,
        Some(1_000)
    );
}

#[test]
fn a_member_without_any_progress_reads_as_unboundedly_stale() {
    let snapshot = busy(AgentStatus::Running);

    let report = report_without_progress(&snapshot, Some(MemberPhase::Querying));

    assert!(
        !report.alive,
        "an unknown age is unbounded, therefore stale"
    );
    assert_eq!(
        report.stale_for_ms, None,
        "an unknown age has no measurable lag"
    );
}

#[test]
fn pending_and_aborting_keep_only_the_observed_phase_of_work() {
    assert_eq!(
        derive_phase(&busy(AgentStatus::Pending), Some(MemberPhase::Querying)),
        MemberPhase::Querying
    );
    assert_eq!(
        derive_phase(&busy(AgentStatus::Aborting), Some(MemberPhase::ToolRunning)),
        MemberPhase::ToolRunning
    );
    // 观测到的阶段不是"在干活"的两种时一律读到查询中：不照抄一个可能已经过期的阶段。
    assert_eq!(
        derive_phase(&busy(AgentStatus::Aborting), Some(MemberPhase::Crashed)),
        MemberPhase::Querying
    );
}

#[test]
fn a_disposing_instance_is_terminating() {
    let snapshot = busy(AgentStatus::Disposing);

    assert_eq!(derive_phase(&snapshot, None), MemberPhase::Terminating);

    // 退出阈值 30s：31s 刚过阈值、仍在缓冲内。
    let report = report(&snapshot, None, Duration::from_secs(31));
    assert!(report.alive);
    assert_eq!(report.stale_for_ms, Some(1_000));
}

#[test]
fn an_agent_status_without_a_phase_row_is_read_as_querying() {
    // 已释放的实例映射不到阈值表里的任何一行：按查询中处理并留一条 WARN，不猜空闲。
    let snapshot = busy(AgentStatus::Disposed);

    assert_eq!(derive_phase(&snapshot, None), MemberPhase::Querying);
}

#[test]
fn the_report_carries_the_member_name() {
    assert_eq!(
        report(&busy(AgentStatus::Running), None, Duration::ZERO).member_name,
        MEMBER
    );
}
