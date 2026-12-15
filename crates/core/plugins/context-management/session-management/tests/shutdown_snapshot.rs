use codeagent_plugin_session_management::{
    capture_shutdown_snapshots, storage::SqliteStore, turn_storage::SNAPSHOT_SCHEMA_VERSION,
};
use context_management_contracts::{
    SnapshotCapture, SnapshotCaptureError, SnapshotCaptureReceipt, SnapshotCaptureRequest,
    SnapshotTrigger,
};
use std::sync::Mutex;

#[derive(Default)]
struct RecordingCapture(Mutex<Vec<(String, String, String)>>);

impl SnapshotCapture for RecordingCapture {
    fn capture(
        &self,
        request: SnapshotCaptureRequest<'_>,
    ) -> Result<Option<SnapshotCaptureReceipt>, SnapshotCaptureError> {
        assert_eq!(request.schema_version, SNAPSHOT_SCHEMA_VERSION);
        assert_eq!(request.trigger, SnapshotTrigger::Shutdown);
        self.0.lock().unwrap().push((
            request.session_id.into(),
            request.snapshot_id.into(),
            request.created_at.into(),
        ));
        match request.session_id {
            "a" => Err(SnapshotCaptureError::Busy),
            "b" => Err(SnapshotCaptureError::Unavailable),
            _ => Ok(None),
        }
    }

    fn pending_sessions(&self, _: &str) -> Result<Vec<String>, SnapshotCaptureError> {
        unreachable!("shutdown visits all sessions")
    }

    fn check_pending(&self, _: &str, _: &str) -> Result<bool, SnapshotCaptureError> {
        unreachable!("shutdown does not use the snapshot threshold")
    }
}

#[test]
fn shutdown_captures_all_sessions_and_returns_the_first_failure() {
    let store = SqliteStore::open_in_memory().unwrap();
    for session in ["a", "b", "c"] {
        store.create_legacy_local_session(session).unwrap();
    }
    store
        .append_event(
            "first",
            "c",
            None,
            "Fixture",
            1,
            Some("{}"),
            "44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a",
            None,
            "2026-11-23T00:00:00Z",
        )
        .unwrap();
    let capture = RecordingCapture::default();

    let error = capture_shutdown_snapshots(&store, &capture).unwrap_err();
    assert_eq!(
        error
            .get_ref()
            .unwrap()
            .downcast_ref::<SnapshotCaptureError>(),
        Some(&SnapshotCaptureError::Busy),
    );
    let requests = capture.0.into_inner().unwrap();
    assert_eq!(
        requests
            .iter()
            .map(|(session, snapshot, _)| (session.as_str(), snapshot.as_str()))
            .collect::<Vec<_>>(),
        [
            ("a", "shutdown:a:0"),
            ("b", "shutdown:b:0"),
            ("c", "shutdown:c:1")
        ],
    );
    assert!(!requests[0].2.is_empty());
    assert!(requests.iter().all(|(_, _, time)| time == &requests[0].2));
}
