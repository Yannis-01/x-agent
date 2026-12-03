//! 取通知时必须使用当前装配代次，而不是访问默认数据库。

use super::*;
use crate::{router, service::builtin_runtime::BuiltinRuntime};
use axum::body::Body;
use cordis_rs::Service;
use sdk_integration_contracts::{NotificationInbox, NotificationStoreError};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tower::ServiceExt;

struct Inbox(AtomicUsize);

impl NotificationInbox for Inbox {
    fn check_health(&self) -> Result<(), NotificationStoreError> {
        Ok(())
    }

    fn list(
        &self,
        owner: &str,
        after: Option<&str>,
        limit: u32,
    ) -> Result<Vec<InboxNotification>, NotificationStoreError> {
        assert_eq!((owner, after, limit), ("local-user", Some("cut"), 3));
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(Vec::new())
    }

    fn acknowledge(
        &self,
        _: OwnerNotificationAck<'_>,
    ) -> Result<sdk_integration_contracts::NotificationAckReceipt, NotificationStoreError> {
        unreachable!("只读请求不能提交确认")
    }
}

#[tokio::test]
async fn list_uses_published_inbox_and_fails_closed_after_retirement() {
    let mut runtime = BuiltinRuntime::new();
    let backend = Arc::new(Inbox(AtomicUsize::new(0)));
    let selected = runtime
        .mount_service::<_, NotificationService>(NotificationPlugin, backend.clone())
        .await
        .unwrap();
    let mut state = ServerState::with_auth_token("launcher");
    state.storage =
        Some(codeagent_plugin_session_management::storage::SqliteStore::open_in_memory().unwrap());
    state.bind_notification_inbox(selected);
    let app = router(state);
    let list = || {
        axum::http::Request::get("/api/v1/notifications?limit=2&after=cut")
            .header("authorization", "Bearer launcher")
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(
        app.clone().oneshot(list()).await.unwrap().status(),
        StatusCode::OK
    );
    runtime
        .unmount(&NotificationService::NAME.into())
        .await
        .unwrap();
    assert_eq!(
        app.oneshot(list()).await.unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(backend.0.load(Ordering::Relaxed), 1);
}
