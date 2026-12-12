use core_contracts::sse_event::{EventAppendError, EventAppendInput};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventVisibility {
    Workspace,
    Process,
    WorkspaceOrProcess,
}

impl EventVisibility {
    pub(crate) fn allows(self, workspace: bool) -> bool {
        match self {
            Self::Workspace => workspace,
            Self::Process => !workspace,
            Self::WorkspaceOrProcess => true,
        }
    }
}

#[derive(Clone, Default)]
pub struct PublicEventCatalog(HashMap<String, EventVisibility>);

impl PublicEventCatalog {
    pub fn register(
        &mut self,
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
        if self
            .0
            .get(&event_type)
            .is_some_and(|existing| *existing != visibility)
        {
            return Err(EventAppendError::InvalidContext);
        }
        self.0.insert(event_type, visibility);
        Ok(())
    }

    pub(super) fn validate(
        &self,
        workspace: Option<&str>,
        input: &EventAppendInput,
    ) -> Result<(), EventAppendError> {
        if !self
            .0
            .get(&input.event_type)
            .is_some_and(|visibility| visibility.allows(workspace.is_some()))
            || !input.payload.is_object()
        {
            return Err(EventAppendError::InvalidContext);
        }
        Ok(())
    }
}
