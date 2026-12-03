use super::*;
use cordis_rs::sdk::PropertyContextExt as _;
use cordis_rs::{PreparedPlugin, Runtime};
use core_contracts::{VerifiedEventReadError, VerifiedEventReader};
use std::sync::Arc;

struct NativeFixture;

impl VerifiedEventReader for NativeFixture {
    fn event_head(&self, session: &str) -> Result<Option<i64>, VerifiedEventReadError> {
        Ok((session == "s").then_some(8))
    }

    fn event_position_exists(
        &self,
        session: &str,
        sequence: i64,
    ) -> Result<bool, VerifiedEventReadError> {
        Ok(session == "s" && sequence == 7)
    }

    fn read_verified_events(
        &self,
        session: &str,
        sequence: i64,
        limit: usize,
    ) -> Result<VerifiedEventPage, VerifiedEventReadError> {
        if (session, sequence, limit) != ("s", 7, 2) {
            return Err(VerifiedEventReadError::InvalidBounds);
        }
        Ok(VerifiedEventPage::Page(vec![EventRecord {
            event_id: "fixture-event".into(),
            session_id: session.into(),
            turn_id: None,
            sequence: 8,
            event_type: "FixtureFact".into(),
            event_version: 1,
            payload_json: Some("{}".into()),
            payload_digest: "fixture-digest".into(),
            payload_reference: None,
            occurred_at: "2026-11-24T00:00:00Z".into(),
        }]))
    }
}

#[tokio::test]
async fn verified_reader_uses_the_selected_native_backend_and_fails_closed_when_retired() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let prepared = PreparedPlugin::prepare(EventReadPlugin, Arc::new(NativeFixture)).unwrap();
    let fiber = ctx.spawn(prepared).await.unwrap();
    let mut state = ServerState::with_storage(SqliteStore::open_in_memory().unwrap());
    state.bind_verified_event_reader(
        ctx.reflect()
            .get(cordis_rs::ServiceVisibility::Published)
            .unwrap()
            .unwrap(),
    );
    let reader = EventReader::open(
        &state,
        "s",
        EventQuery {
            cursor: Some("s:7".into()),
            limit: Some(2),
        },
        None,
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        reader.read_after(7, 2).await.unwrap()[0].event_id,
        "fixture-event"
    );

    fiber.dispose().await.unwrap();
    assert!(matches!(
        reader.read_after(7, 2).await,
        Err(EventReadError::Storage)
    ));
}
