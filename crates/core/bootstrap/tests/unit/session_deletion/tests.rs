//! 二次确认所用的 Cordis 代次不能在退役后提交删除。

use super::*;
use crate::service::builtin_runtime::BuiltinRuntime;
use cordis_rs::Service;
use session_management_contracts::{
    SessionDeletionCommit, SessionDeletionError, SessionDeletionPreview, SessionDeletionReceipt,
    SessionDeletionStore,
};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

struct Backend {
    previews: AtomicUsize,
    staged: AtomicUsize,
    committed: AtomicUsize,
}

impl SessionDeletionStore for Backend {
    fn preview(
        &self,
        command: SessionDeletion<'_>,
        token_digest: [u8; 32],
    ) -> Result<SessionDeletionPreview, SessionDeletionError> {
        assert_eq!(command.owner_id, "local-user");
        assert_eq!(command.request_id, "delete");
        assert_eq!(token_digest, [42; 32]);
        self.previews.fetch_add(1, Ordering::Relaxed);
        Ok(SessionDeletionPreview {
            state_version: command.expected_version,
            expires_at_unix_seconds: 123,
        })
    }

    fn stage_confirmation<'a>(
        &'a self,
        command: SessionDeletion<'a>,
        token_digest: [u8; 32],
    ) -> Result<SessionDeletionCommit<'a>, SessionDeletionError> {
        assert_eq!(command.idempotency_key, "only-once");
        assert_eq!(token_digest, [42; 32]);
        self.staged.fetch_add(1, Ordering::Relaxed);
        Ok(Box::new(move || {
            self.committed.fetch_add(1, Ordering::Relaxed);
            Ok(SessionDeletionReceipt {
                state_version: command.expected_version + 1,
                replayed: false,
            })
        }))
    }
}

#[tokio::test]
async fn retirement_rejects_preview_and_a_prepared_uncommitted_deletion() {
    let backend = Arc::new(Backend {
        previews: AtomicUsize::new(0),
        staged: AtomicUsize::new(0),
        committed: AtomicUsize::new(0),
    });
    let mut runtime = BuiltinRuntime::new();
    let service = runtime
        .mount_service::<_, SessionDeletionService>(SessionDeletionPlugin, backend.clone())
        .await
        .unwrap();
    let command = SessionDeletion {
        session_id: "session",
        owner_id: "local-user",
        expected_version: 7,
        request_id: "delete",
        idempotency_key: "only-once",
    };
    assert_eq!(service.preview(command, [42; 32]).unwrap().state_version, 7);
    assert_eq!(
        service.stage_confirmation(command, [42; 32]).unwrap()()
            .unwrap()
            .state_version,
        8
    );
    let staged = service.stage_confirmation(command, [42; 32]).unwrap();
    runtime
        .unmount(&SessionDeletionService::NAME.into())
        .await
        .unwrap();
    assert!(matches!(
        service.preview(command, [42; 32]),
        Err(SessionDeletionError::Unavailable)
    ));
    assert!(matches!(
        service.stage_confirmation(command, [42; 32]),
        Err(SessionDeletionError::Unavailable)
    ));
    assert!(matches!(staged(), Err(SessionDeletionError::Unavailable)));
    assert_eq!(backend.previews.load(Ordering::Relaxed), 1);
    assert_eq!(backend.staged.load(Ordering::Relaxed), 2);
    assert_eq!(backend.committed.load(Ordering::Relaxed), 1);
}
