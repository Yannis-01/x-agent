//! Committed session model selection notifications.

use cordis_rs::Event;
use core_domain_events::{EventEnvelope, EventVisibility};

/// A committed change to this session's saved selection. In-process only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionModelChanged {
    pub model_id: String,
    pub provider_id: Option<String>,
}

pub struct SessionModelChangedEvent;

impl SessionModelChangedEvent {
    pub const VISIBILITY: EventVisibility = EventVisibility::Internal;
}

impl Event for SessionModelChangedEvent {
    const NAME: &'static str = "model-selection/session.model_changed";
    type Args = EventEnvelope<SessionModelChanged>;
    type Output = ();
}
