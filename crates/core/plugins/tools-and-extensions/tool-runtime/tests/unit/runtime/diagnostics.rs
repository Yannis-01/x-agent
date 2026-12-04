use super::*;
use codeagent_plugin_observability_service::{
    OperationRecordLimits, OperationRecordsHost, OperationRecordsPlugin,
};
use cordis_plugin_sdk::ServiceVisibility;
use cordis_plugin_sdk::sdk::PropertyContextExt;
use observability_service_contracts::OperationQueryService;
use observability_service_contracts::OperationRelation;
use std::{num::NonZeroUsize, sync::Arc};

#[tokio::test]
async fn late_parent_links_are_roots_but_capacity_failure_never_retries_a_new_root() {
    let n = |v| NonZeroUsize::new(v).unwrap();
    let host = Arc::new(
        OperationRecordsHost::new(OperationRecordLimits {
            max_operations: n(2),
            max_active: n(2),
            max_marks: n(2),
            max_query: n(2),
            max_storage_bytes: n(65536),
        })
        .unwrap(),
    );
    let runtime = cordis_plugin_sdk::Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let publication = context
        .plugin(OperationRecordsPlugin, host.clone())
        .await
        .unwrap();
    let query = context
        .reflect()
        .get::<OperationQueryService>(ServiceVisibility::Published)
        .ok()
        .flatten()
        .unwrap();
    let diagnostics = Diagnostics::new(host.recorder());
    let parent = diagnostics.call();
    let reference = parent.reference().unwrap();
    parent.outcome(OperationOutcome::Success);
    parent
        .notice(RuntimeNotificationKind::Result, false)
        .outcome(OperationOutcome::Success);
    assert!(
        query
            .recent(n(2))
            .unwrap()
            .operations
            .iter()
            .any(|r| r.start.relation
                == OperationRelation::Root {
                    reason: OperationRootReason::FollowsCompletedOperation,
                    link: Some(reference.clone())
                })
    );
    let active = diagnostics.call();
    let blocker = diagnostics.call();
    let drops = query.health().unwrap().starts_dropped.full;
    let rejected = active.notice(RuntimeNotificationKind::Running, false);
    assert!(rejected.reference().is_none());
    assert_eq!(
        query.health().unwrap().starts_dropped.full,
        drops + 1,
        "Full is not retried as a fresh root"
    );
    active.outcome(OperationOutcome::Success);
    blocker.outcome(OperationOutcome::Success);
    parent
        .notice(RuntimeNotificationKind::Progress, false)
        .outcome(OperationOutcome::Success);
    let page = query.recent(n(2)).unwrap();
    assert!(page.operations.iter().any(|r| r.start.kind
        == OperationKind::Notification(RuntimeNotificationKind::Progress)
        && r.start.relation
            == OperationRelation::Root {
                reason: OperationRootReason::FollowsCompletedOperation,
                link: Some(reference.clone())
            }));
    assert_eq!(page.health.active, 0);
    publication.dispose().await.unwrap();
}
