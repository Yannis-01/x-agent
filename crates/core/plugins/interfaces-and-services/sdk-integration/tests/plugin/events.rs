use codeagent_plugin_sdk_integration::events::EventReadPlugin;
use context_management_contracts::services::EventReadService;
use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use core_contracts::{VerifiedEventPage, VerifiedEventReadError, VerifiedEventReader};
use std::sync::Arc;

struct Reader(i64);
impl VerifiedEventReader for Reader {
    fn event_head(&self, _: &str) -> Result<Option<i64>, VerifiedEventReadError> {
        Ok(Some(self.0))
    }
    fn event_position_exists(
        &self,
        _: &str,
        sequence: i64,
    ) -> Result<bool, VerifiedEventReadError> {
        Ok(sequence <= self.0)
    }
    fn read_verified_events(
        &self,
        _: &str,
        _: i64,
        _: usize,
    ) -> Result<VerifiedEventPage, VerifiedEventReadError> {
        Ok(VerifiedEventPage::Page(vec![]))
    }
}

// This consumer imports only the public service and its normative port.
mod consumer {
    use context_management_contracts::services::EventReadService;
    use core_contracts::{VerifiedEventReadError, VerifiedEventReader};
    pub fn head(reader: &EventReadService) -> Result<Option<i64>, VerifiedEventReadError> {
        reader.event_head("s")
    }
}

#[tokio::test]
async fn the_same_service_slot_accepts_a_replacement_without_reopening_old_handles() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let first = ctx
        .spawn(PreparedPlugin::prepare(EventReadPlugin, Arc::new(Reader(7))).unwrap())
        .await
        .unwrap();
    let old = ctx
        .reflect()
        .get::<EventReadService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    assert_eq!(consumer::head(&old).unwrap(), Some(7));
    first.dispose().await.unwrap();
    let replacement = ctx
        .spawn(PreparedPlugin::prepare(EventReadPlugin, Arc::new(Reader(11))).unwrap())
        .await
        .unwrap();
    let current = ctx
        .reflect()
        .get::<EventReadService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    assert_eq!(consumer::head(&current).unwrap(), Some(11));
    assert!(consumer::head(&old).is_err());
    replacement.dispose().await.unwrap();
}
