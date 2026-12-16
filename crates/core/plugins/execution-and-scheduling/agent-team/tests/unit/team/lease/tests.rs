//! 租约判定：过期、进程消失、崩溃、空闲、停滞与边界值。
//!
//! 判定是纯函数，`now` 由用例给，因此阈值边界（严格大于）可以逐毫秒断言。入口见
//! `src/team/lease.rs` 里的 `#[cfg(test)] #[path]`。

use chrono::{TimeZone, Utc};

use super::*;

/// 固定巡检时刻。
fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 15, 9, 0, 0)
        .single()
        .expect("valid timestamp")
}

/// 一份健康租约：查询中、刚刚有进展、10 秒后过期。
fn healthy() -> MemberLease {
    MemberLease {
        attempt: 1,
        renewed_at: now(),
        expires_at: now() + chrono::Duration::seconds(45),
        phase: MemberPhase::Querying,
        progress_seq: 4,
        last_progress_at: Some(now()),
        pid: 4242,
        boot_id: Some("boot-1".to_owned()),
        pane_id: Some("%3".to_owned()),
        backend: RuntimeBackend::Tmux,
    }
}

#[test]
fn a_fresh_lease_is_alive() {
    let report = evaluate_lease(
        &healthy(),
        now(),
        OwnerFacts::alive(),
        &HeartbeatThresholds::default(),
    );

    assert!(report.alive);
    assert_eq!(report.phase, MemberPhase::Querying);
    assert_eq!(report.stale_for_ms, None);
    assert_eq!(report.death, None);
}

#[test]
fn a_crashed_phase_is_dead_immediately() {
    let lease = MemberLease {
        phase: MemberPhase::Crashed,
        ..healthy()
    };

    let report = evaluate_lease(
        &lease,
        now(),
        OwnerFacts::alive(),
        &HeartbeatThresholds::default(),
    );

    assert!(!report.alive);
    assert_eq!(report.death, Some(LeaseDeath::Crashed));
    assert_eq!(report.stale_for_ms, None);
}

#[test]
fn a_missing_owner_process_is_dead() {
    let report = evaluate_lease(
        &healthy(),
        now(),
        OwnerFacts {
            pid_alive: false,
            boot_id_matches: true,
        },
        &HeartbeatThresholds::default(),
    );

    assert!(!report.alive);
    assert_eq!(report.death, Some(LeaseDeath::OwnerGone));
}

#[test]
fn a_changed_boot_id_is_dead_even_if_a_pid_exists() {
    let report = evaluate_lease(
        &healthy(),
        now(),
        OwnerFacts {
            pid_alive: true,
            boot_id_matches: false,
        },
        &HeartbeatThresholds::default(),
    );

    assert!(!report.alive);
    assert_eq!(report.death, Some(LeaseDeath::OwnerGone));
}

#[test]
fn an_expired_lease_is_dead() {
    let lease = MemberLease {
        expires_at: now(),
        ..healthy()
    };

    let report = evaluate_lease(
        &lease,
        now(),
        OwnerFacts::alive(),
        &HeartbeatThresholds::default(),
    );

    assert!(!report.alive);
    assert_eq!(report.death, Some(LeaseDeath::Expired));
}

#[test]
fn an_idle_lease_never_dies_from_age() {
    let lease = MemberLease {
        phase: MemberPhase::Idle,
        last_progress_at: Some(now() - chrono::Duration::hours(2)),
        ..healthy()
    };

    let report = evaluate_lease(
        &lease,
        now(),
        OwnerFacts::alive(),
        &HeartbeatThresholds::default(),
    );

    assert!(report.alive);
    assert_eq!(report.death, None);
    // 陈旧度仍然可计量：界面可以显示"安静了多久"。
    assert!(report.stale_for_ms.is_some());
}

#[test]
fn a_lease_without_any_progress_record_is_dead() {
    let lease = MemberLease {
        last_progress_at: None,
        ..healthy()
    };

    let report = evaluate_lease(
        &lease,
        now(),
        OwnerFacts::alive(),
        &HeartbeatThresholds::default(),
    );

    assert!(!report.alive);
    assert_eq!(report.death, Some(LeaseDeath::ProgressUnknown));
}

#[test]
fn progress_at_exactly_threshold_plus_grace_is_still_alive() {
    let thresholds = HeartbeatThresholds::default();
    let last = now() - chrono::Duration::seconds(330);
    let lease = MemberLease {
        phase: MemberPhase::Querying,
        last_progress_at: Some(last),
        ..healthy()
    };

    let report = evaluate_lease(&lease, now(), OwnerFacts::alive(), &thresholds);

    // 300s 阈值 + 30s 缓冲：等于 330s 仍在缓冲内（判据是严格大于）。
    assert!(report.alive);
    assert_eq!(report.death, None);
}

#[test]
fn progress_one_millisecond_past_the_buffer_is_stalled() {
    let thresholds = HeartbeatThresholds::default();
    let last = now() - chrono::Duration::milliseconds(330_001);
    let lease = MemberLease {
        phase: MemberPhase::Querying,
        last_progress_at: Some(last),
        ..healthy()
    };

    let report = evaluate_lease(&lease, now(), OwnerFacts::alive(), &thresholds);

    assert!(!report.alive);
    assert_eq!(report.death, Some(LeaseDeath::ProgressStalled));
    // 判死之后不再给"缓冲内陈旧度"：那不是可操作信息。
    assert_eq!(report.stale_for_ms, None);
}

#[test]
fn over_threshold_but_inside_the_buffer_reports_staleness_only() {
    let thresholds = HeartbeatThresholds::default();
    let last = now() - chrono::Duration::seconds(310);
    let lease = MemberLease {
        phase: MemberPhase::Querying,
        last_progress_at: Some(last),
        ..healthy()
    };

    let report = evaluate_lease(&lease, now(), OwnerFacts::alive(), &thresholds);

    assert!(report.alive);
    assert_eq!(report.death, None);
    assert_eq!(report.stale_for_ms, Some(10_000));
}

#[test]
fn tool_running_uses_its_own_threshold() {
    let thresholds = HeartbeatThresholds::default();
    // 工具执行阶段的阈值是 600s：同一个 400s 的年龄在查询阶段会判死，在这里仍健康。
    let lease = MemberLease {
        phase: MemberPhase::ToolRunning,
        last_progress_at: Some(now() - chrono::Duration::seconds(400)),
        ..healthy()
    };

    let report = evaluate_lease(&lease, now(), OwnerFacts::alive(), &thresholds);

    assert!(report.alive);
    assert_eq!(report.death, None);
}

#[test]
fn a_clock_skew_in_the_future_is_treated_as_zero_age() {
    let lease = MemberLease {
        last_progress_at: Some(now() + chrono::Duration::seconds(30)),
        ..healthy()
    };

    let report = evaluate_lease(
        &lease,
        now(),
        OwnerFacts::alive(),
        &HeartbeatThresholds::default(),
    );

    assert!(report.alive);
    assert_eq!(report.stale_for_ms, None);
}

#[test]
fn death_reasons_have_stable_names() {
    assert_eq!(LeaseDeath::Crashed.as_str(), "crashed");
    assert_eq!(LeaseDeath::OwnerGone.as_str(), "owner_gone");
    assert_eq!(LeaseDeath::Expired.as_str(), "expired");
    assert_eq!(LeaseDeath::ProgressUnknown.as_str(), "progress_unknown");
    assert_eq!(LeaseDeath::ProgressStalled.as_str(), "progress_stalled");
}

#[test]
fn a_lease_round_trips_through_json() {
    let lease = healthy();
    let encoded = serde_json::to_string(&lease).expect("lease is serializable");
    let decoded: MemberLease = serde_json::from_str(&encoded).expect("lease is readable");
    assert_eq!(decoded, lease);
}

#[test]
fn optional_lease_fields_tolerate_old_documents() {
    // 旧租约没有 `boot_id` / `pane_id`：缺省按 `None` 读，不能因为少一个字段就判成损坏。
    let document = r#"{
        "attempt": 1,
        "renewed_at": "2026-12-15T09:00:00Z",
        "expires_at": "2026-12-15T09:00:45Z",
        "phase": "querying",
        "progress_seq": 4,
        "last_progress_at": "2026-12-15T09:00:00Z",
        "pid": 4242,
        "backend": "tmux"
    }"#;
    let lease: MemberLease = serde_json::from_str(document).expect("old documents are readable");
    assert_eq!(lease.boot_id, None);
    assert_eq!(lease.pane_id, None);
    assert_eq!(lease.backend, RuntimeBackend::Tmux);
}
