//! Tests for dream settings ownership, periodic scheduling targets and scan throttling.

use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use codeagent_plugin_memory_management::memory_dream::{
    DreamConfig, MemoryDream, SESSION_SCAN_THROTTLE_MS,
};
use codeagent_plugin_memory_management::plugin::memory_dream::{
    REGISTRANT, field_registration,
    scheduler::{
        DREAM_SCHEDULER_INTERVAL_MS, DreamTarget, DreamTargetCandidate, run_scheduler_loop,
        scheduler_interval, select_dream_targets, targets_from_sessions,
    },
};
use configuration_and_feature_flags_contracts::settings::FieldType;
use context_management_contracts::SessionId;
use context_management_contracts::session::{
    ParentType, SessionInfo, SessionResponse, SessionTime,
};

#[test]
fn field_registration_owns_only_auto_dream_enabled() {
    let registration = field_registration();
    assert_eq!(registration.owner, REGISTRANT);
    assert_eq!(registration.owner, "memory_dream");
    let fields: Vec<(&str, FieldType)> = registration
        .fields
        .iter()
        .map(|field| (field.path.as_str(), field.kind))
        .collect();
    assert_eq!(fields, [("autoDreamEnabled", FieldType::Boolean)]);
    assert!(
        !registration
            .fields
            .iter()
            .any(|field| field.path == "autoMemoryEnabled")
    );
}

#[test]
fn scheduler_interval_matches_session_scan_throttle() {
    assert_eq!(
        scheduler_interval(),
        Duration::from_millis(DREAM_SCHEDULER_INTERVAL_MS)
    );
    assert_eq!(
        i64::try_from(DREAM_SCHEDULER_INTERVAL_MS).unwrap(),
        SESSION_SCAN_THROTTLE_MS
    );
    assert_eq!(DREAM_SCHEDULER_INTERVAL_MS, 600_000_u64);
}

fn candidate(
    session_id: &str,
    memory_dir: &str,
    updated_at: u64,
    is_subagent: bool,
) -> DreamTargetCandidate {
    DreamTargetCandidate {
        session_id: session_id.to_owned(),
        directory: format!("/work/{session_id}"),
        memory_dir: memory_dir.to_owned(),
        updated_at,
        is_subagent,
    }
}

#[test]
fn select_targets_keeps_newest_main_session_per_memory_dir() {
    let targets = select_dream_targets([
        candidate("old-a", "mem-a", 10_u64, false),
        candidate("new-a", "mem-a", 20_u64, false),
        candidate("sub-a", "mem-a", 99_u64, true),
        candidate("b", "mem-b", 5_u64, false),
        candidate("", "mem-c", 30_u64, false),
    ]);
    assert_eq!(
        targets,
        vec![
            DreamTarget {
                session_id: "new-a".to_owned(),
                directory: "/work/new-a".to_owned(),
                memory_dir: "mem-a".to_owned(),
            },
            DreamTarget {
                session_id: "b".to_owned(),
                directory: "/work/b".to_owned(),
                memory_dir: "mem-b".to_owned(),
            },
        ]
    );
}

fn session_response(
    session_id: &str,
    directory: PathBuf,
    updated_at: u64,
    parent_type: Option<ParentType>,
) -> SessionResponse {
    SessionResponse {
        info: SessionInfo {
            id: SessionId::from(session_id),
            directory,
            project_id: "default".to_owned(),
            version: None,
            time: SessionTime {
                created: Some(1_000_u64),
                updated: Some(updated_at),
                archived: None,
            },
            parent_id: parent_type.is_some().then(|| SessionId::from("parent")),
            parent_type,
        },
        title: None,
        tag: None,
        metadata: Default::default(),
        file_size: None,
        message_count: None,
    }
}

#[test]
fn targets_from_sessions_skip_subagents_and_group_by_project() {
    let project_dir = PathBuf::from("/work/project");
    let other_dir = PathBuf::from("/work/other");
    let responses = vec![
        session_response("older", project_dir.clone(), 10_u64, Some(ParentType::Root)),
        session_response(
            "newer",
            project_dir.clone(),
            30_u64,
            Some(ParentType::ForkRoot),
        ),
        session_response("subagent", project_dir, 100_u64, Some(ParentType::Parent)),
        session_response("other", other_dir, 20_u64, None),
    ];
    let targets = targets_from_sessions(&responses);
    assert!(targets.iter().any(|target| target.session_id == "newer"));
    assert!(targets.iter().all(|target| target.session_id != "older"));
    assert!(targets.iter().all(|target| target.session_id != "subagent"));
    assert_eq!(targets.len(), 2_usize);
}

#[test]
fn failed_session_scan_does_not_advance_throttle() {
    let workspace = MemoryDream::new(DreamConfig::default());
    let now = 10_000_000_i64;
    assert!(workspace.session_scan_due(now));
    workspace.finish_session_scan(now, false);
    assert!(workspace.session_scan_due(now));
    workspace.finish_session_scan(now, true);
    assert!(!workspace.session_scan_due(now + SESSION_SCAN_THROTTLE_MS - 1_i64));
    assert!(workspace.session_scan_due(now + SESSION_SCAN_THROTTLE_MS));
}

#[tokio::test]
async fn scheduler_loop_ticks_at_short_interval_and_stops_on_signal() {
    let ticks = Arc::new(AtomicUsize::new(0_usize));
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let tick_counter = Arc::clone(&ticks);
    let stop = async move {
        let mut receiver = stop_rx;
        let _ = receiver.wait_for(|value| *value).await;
    };
    let tick = move || {
        let count = tick_counter.fetch_add(1_usize, Ordering::SeqCst) + 1_usize;
        if count >= 2_usize {
            stop_tx.send_replace(true);
        }
        async {}
    };
    tokio::time::timeout(
        Duration::from_secs(3_u64),
        run_scheduler_loop(Duration::from_millis(5_u64), stop, tick),
    )
    .await
    .expect("loop should stop after two ticks");
    assert!(ticks.load(Ordering::SeqCst) >= 2_usize);
}

#[tokio::test]
async fn scheduler_loop_cancels_in_flight_tick() {
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let started = Arc::new(tokio::sync::Notify::new());
    let tick_started = Arc::clone(&started);
    let stop = async move {
        let mut receiver = stop_rx;
        let _ = receiver.wait_for(|value| *value).await;
    };
    let tick = move || {
        let tick_started = Arc::clone(&tick_started);
        async move {
            tick_started.notify_one();
            tokio::time::sleep(Duration::from_secs(30_u64)).await;
        }
    };
    let handle = tokio::spawn(run_scheduler_loop(Duration::from_millis(5_u64), stop, tick));
    started.notified().await;
    stop_tx.send_replace(true);
    tokio::time::timeout(Duration::from_secs(1_u64), handle)
        .await
        .expect("in-flight tick should be cancelled")
        .unwrap();
}
