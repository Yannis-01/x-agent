//! 内核发布接缝（`SsePublicationBus`）走作用域绑定 cordis 事件路径的行为测试：
//! 发布落账、发布键去重与 journal 精确失败分类（同键异文 → Conflict）。

use crate::events::agent_kernel_sink::SsePublicationBus;
use agent_event_journal::EventView;
use codeagent_plugin_agent_kernel::{PublicationBus, PublicationFailure};
use codeagent_plugin_plugin_framework::EventScopesPlugin;
use codeagent_plugin_sdk_integration::sse_event_bus::{
    EventBusOptions, PublicEventCatalog, SseEventBusConfig, SseEventBusPlugin, SseEventBusService,
    EventVisibility,
};
use core_contracts::sse_event::EventAppendInput;
use core_runtime_services::event_scopes::SessionVisibility;
use cordis_plugin_sdk::Runtime;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// 挂作用域目录与总线（临时账本），返回接缝与检查句柄。
async fn mounted(workspace: &str) -> (Arc<dyn PublicationBus>, Arc<agent_event_journal::EventJournal>) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let scopes = context.plugin(EventScopesPlugin, ()).await.unwrap();
    scopes.ready().await.unwrap();
    let registry = context
        .get::<core_runtime_services::event_scopes::EventScopesService>()
        .unwrap()
        .call(|service, _| service.0.clone())
        .unwrap();
    registry
        .bind_session("session-9", workspace, 1, SessionVisibility::Public)
        .unwrap();
    let journal = Arc::new(agent_event_journal::EventJournal::temporary().unwrap());
    let bus = context
        .plugin(
            SseEventBusPlugin,
            SseEventBusConfig {
                catalog: {
                    let mut catalog = PublicEventCatalog::default();
                    catalog
                        .register("session.completed", EventVisibility::Workspace)
                        .unwrap();
                    catalog
                },
                output: None,
                scopes: Some(Arc::new(
                    context
                        .get::<core_runtime_services::event_scopes::EventScopesService>()
                        .unwrap()
                        .call(|service, _| service.clone())
                        .unwrap(),
                )),
                options: EventBusOptions {
                    journal: Some(journal.clone()),
                    ..Default::default()
                },
            },
        )
        .await
        .unwrap();
    bus.ready().await.unwrap();
    let service = context
        .get::<SseEventBusService>()
        .unwrap()
        .call(|service, _| service.clone())
        .unwrap();
    let seam = Arc::new(SsePublicationBus::new(service, registry));
    (seam, journal)
}

fn input(payload: serde_json::Value) -> EventAppendInput {
    EventAppendInput::new("session.completed", Some("session-9".into()), payload)
}

/// 当前 UTC 纳秒：与生产 sink 的时钟口径一致（去重窗口内）。
fn now_nanos() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_nanos()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

#[tokio::test]
async fn kernel_publishes_through_scope_bindings_into_the_journal() {
    const WORKSPACE: &str = "c:/tmp/sse-kernel-seam";
    let (seam, journal) = mounted(WORKSPACE).await;
    let receipt = seam
        .publish(
            None,
            "turn:t-1".into(),
            now_nanos(),
            input(serde_json::json!({ "reason": "completed", "turnID": "t-1" })),
        )
        .await
        .expect("publication lands through the binding path");
    assert!(receipt.event.sequence >= 1);
    // 记录进了会话所在工作区视图：经 binding → 写线程 → 桥接 → accept_sync 的
    // 同一条 cordis 事件路径，而不是直连总线服务。
    let records = journal
        .read(&EventView::workspace(WORKSPACE.to_owned()), 0, 8)
        .unwrap()
        .records;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].event.event_type, "session.completed");
    assert_eq!(records[0].event.session_id.as_deref(), Some("session-9"));

    // 同键同文重发：幂等命中，返回原回执不重复落账。
    let replay = seam
        .publish(
            None,
            "turn:t-1".into(),
            now_nanos(),
            input(serde_json::json!({ "reason": "completed", "turnID": "t-1" })),
        )
        .await
        .expect("idempotent replay returns the original receipt");
    assert_eq!(replay.event.id, receipt.event.id);
    assert_eq!(
        journal.read(&EventView::workspace(WORKSPACE.to_owned()), 0, 8).unwrap().records.len(),
        1
    );

    // 同键异文：journal 的精确分类经接缝原样传出，不再依赖直写探测。
    let conflict = seam
        .publish(
            None,
            "turn:t-1".into(),
            now_nanos(),
            input(serde_json::json!({ "reason": "aborted", "turnID": "t-1" })),
        )
        .await
        .expect_err("conflicting payload is rejected");
    assert_eq!(conflict, PublicationFailure::Conflict);
}

#[tokio::test]
async fn kernel_publish_reports_throughput_within_a_millisecond_budget() {
    const WORKSPACE: &str = "c:/tmp/sse-kernel-seam-fast";
    let (seam, _journal) = mounted(WORKSPACE).await;
    // 单条发布的路径预算：绑定解析 + 排队 + 落账回执，应在毫秒级完成。
    let started = Instant::now();
    seam.publish(
        None,
        "turn:t-2".into(),
        now_nanos(),
        input(serde_json::json!({ "reason": "completed" })),
    )
    .await
    .unwrap();
    assert!(started.elapsed().as_millis() < 1000);
}

#[test]
fn filtered_append_error_maps_to_filtered_publication_failure() {
    use super::map_append_error;
    assert_eq!(
        map_append_error(core_contracts::sse_event::EventAppendError::Filtered),
        PublicationFailure::Filtered
    );
}
