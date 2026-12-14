use core_contracts::sse_event::{EventAppendError, EventAppendInput};
pub use core_runtime_services::public_events::EventVisibility;
use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
};

/// 公开事件目录。克隆共享同一份目录，因此适配器可以在插件激活时补登记。
#[derive(Clone, Default)]
pub struct PublicEventCatalog(Arc<RwLock<HashMap<String, EventVisibility>>>);

impl PublicEventCatalog {
    pub fn register(
        &self,
        event_type: impl Into<String>,
        visibility: EventVisibility,
    ) -> Result<(), EventAppendError> {
        let event_type = event_type.into();
        if event_type.is_empty()
            || event_type.len() > 256
            || event_type.contains(['\r', '\n', '\0'])
        {
            return Err(EventAppendError::InvalidContext);
        }
        let mut entries = self
            .0
            .write()
            .unwrap_or_else(|error| error.into_inner());
        if entries
            .get(&event_type)
            .is_some_and(|existing| *existing != visibility)
        {
            return Err(EventAppendError::InvalidContext);
        }
        entries.insert(event_type, visibility);
        Ok(())
    }

    pub(super) fn validate(
        &self,
        workspace: Option<&str>,
        input: &EventAppendInput,
    ) -> Result<(), EventAppendError> {
        let entries = self
            .0
            .read()
            .unwrap_or_else(|error| error.into_inner());
        if !entries
            .get(&input.event_type)
            .is_some_and(|visibility| visibility.allows(workspace.is_some()))
            || !input.payload.is_object()
        {
            return Err(EventAppendError::InvalidContext);
        }
        Ok(())
    }
}
