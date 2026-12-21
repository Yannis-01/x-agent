//! 进程级公开事件统一信封发射口的守护：信封落账恰一条、`global_delivery`
//! 并入工作区视图（目标 8）、全局流帧形状与直写口时代一致（老客户端红线）。

use super::*;
use crate::ServerState;
use crate::tests::sse_bus_support as support;
use agent_event_journal::EventView;
use core_runtime_services::event_scopes::{ SessionVisibility, normalize_workspace };
use serde_json::Value;

fn workspace(name: &str) -> String {
    std::env::temp_dir()
        .join(format!("sse-process-{name}"))
        .to_string_lossy()
        .into_owned()
}

fn query(workspace: &str) -> String {
    form_urlencoded::Serializer::new(String::new())
        .append_pair("workspace", workspace)
        .finish()
}

#[test]
fn event_ids_are_written_like_a_uuid_and_increase() {
    let first = now_event_id();
    let second = now_event_id();
    for id in [&first, &second] {
        let lengths: Vec<usize> = id.split('-').map(str::len).collect();
        assert_eq!(lengths, [8, 4, 4, 4, 12], "{id}");
        assert!(
            id.chars().all(|c| c.is_ascii_hexdigit() || c == '-'),
            "{id}"
        );
        assert_eq!(&id[14..15], "7", "{id}");
        assert!(matches!(&id[19..20], "8" | "9" | "a" | "b"), "{id}");
    }
    assert!(second > first, "{first} {second}");
}

#[test]
fn a_hundred_ids_generated_in_a_rush_are_distinct() {
    let ids: Vec<String> = (0_u16..100).map(|_| now_event_id()).collect();
    let unique: std::collections::BTreeSet<String> = ids.into_iter().collect();
    assert_eq!(unique.len(), 100);
}

#[test]
fn timestamps_are_rfc3339_in_utc_to_the_millisecond() {
    assert_eq!(format_rfc3339_ms(0), "1970-01-01T00:00:00.000Z");
    assert_eq!(
        format_rfc3339_ms(1_709_164_800_000),
        "2024-02-29T00:00:00.000Z"
    );
    assert_eq!(
        format_rfc3339_ms(1_796_695_680_407),
        "2026-12-08T02:08:00.407Z"
    );
    let now = now_rfc3339();
    assert_eq!(now.len(), 24, "{now}");
    assert!(now.ends_with('Z'), "{now}");
}

/// 经新路径发布的进程级信封事件：全局视图恰一条并落 `global_delivery` 标记，
/// 已绑定会话的工作区视图（以及其他工作区视图）各读到同一条事实。
#[tokio::test]
async fn process_envelope_publication_lands_once_and_reaches_workspace_views() {
    let mut state = ServerState::default();
    let _runtime = support::mount(&mut state).await;
    let scopes = state.event_scopes().unwrap();
    let origin = workspace("delivery");
    scopes
        .0
        .bind_session("delivery-session", &origin, 1, SessionVisibility::Public)
        .unwrap();
    let bound = normalize_workspace(&origin).unwrap();
    let other = normalize_workspace(&workspace("delivery-other")).unwrap();
    let journal = state.sse_event_bus().unwrap().journal();
    let before = journal.position();
    publish(&scopes, "server.reloaded", serde_json::json!({}))
        .await
        .unwrap();
    let count = |view: EventView| {
        journal
            .read(&view, before, 64)
            .unwrap()
            .records
            .into_iter()
            .filter(|record| record.public_event().unwrap().r#type == "server.reloaded")
            .count()
    };
    let global_records: Vec<_> = journal
        .read(&EventView::global(None), before, 64)
        .unwrap()
        .records
        .into_iter()
        .filter(|record| record.public_event().unwrap().r#type == "server.reloaded")
        .collect();
    assert_eq!(global_records.len(), 1);
    assert!(
        global_records[0].global_delivery,
        "an envelope-carrying process record must carry the global delivery mark"
    );
    assert_eq!(count(EventView::global(None)), 1);
    assert_eq!(count(EventView::workspace(bound)), 1);
    assert_eq!(count(EventView::workspace(other)), 1);
}

/// 全局流帧形状与直写口时代逐字段一致（directory 为 null、无 workspace 键、
/// 载荷直通、事件名不变）；唯一既定新增是已绑定会话的实例流也读到同一条事实。
#[tokio::test]
async fn process_envelope_events_keep_the_legacy_global_frame_and_reach_instance_streams() {
    let mut state = ServerState::default();
    let _runtime = support::mount(&mut state).await;
    let scopes = state.event_scopes().unwrap();
    let origin = workspace("frames");
    scopes.0.bind_session("frames-session", &origin, 1, SessionVisibility::Public).unwrap();
    let (_host, app) = support::router(state).await;
    let mut instance = support::open(
        &app,
        &format!("/api/v2/event?{}", query(&origin)),
        None,
        None,
    )
    .await;
    let mut global = support::open(&app, "/api/v2/global/event", None, None).await;
    support::next_event(&mut instance, "server.connected").await;
    support::next_event(&mut global, "server.connected").await;
    let payload = serde_json::json!({"scope": "all", "types": ["skills"]});
    publish(&scopes, "server.reloaded", payload.clone())
        .await
        .unwrap();
    let (cursor, process) = support::next_event(&mut global, "server.reloaded").await;
    assert!(cursor.is_none());
    assert!(process["directory"].is_null());
    assert!(process.get("workspace").is_none());
    assert_eq!(process["payload"]["type"], "server.reloaded");
    assert!(process["payload"]["id"].is_string());
    assert_eq!(process["payload"]["properties"], payload);
    let (_, visible): (Option<String>, Value) =
        support::next_event(&mut instance, "server.reloaded").await;
    assert_eq!(visible["type"], "server.reloaded");
    assert_eq!(visible["properties"], payload);
}
