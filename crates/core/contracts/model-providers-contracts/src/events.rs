//! Provider catalog, availability and account notifications.

use cordis_rs::Event;
use core_domain_events::{EventEnvelope, EventVisibility};

/// A deployment refresh is public. Owner-specific snapshots stay in-process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogUpdated {
    pub revision: u64,
    pub changed_provider_ids: Vec<String>,
}

pub struct CatalogUpdatedEvent;

impl CatalogUpdatedEvent {
    pub const VISIBILITY: EventVisibility = EventVisibility::Public;
}

impl Event for CatalogUpdatedEvent {
    const NAME: &'static str = "cac-llm/catalog.updated";
    type Args = EventEnvelope<CatalogUpdated>;
    type Output = ();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionLossReason {
    PermissionLost,
    ModelNotInCatalog,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogEmptyReason {
    CatalogFetchFailed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionModelPermissionLost {
    pub model: String,
    pub reason: PermissionLossReason,
    pub message: String,
}

pub struct SessionModelPermissionLostEvent;

impl SessionModelPermissionLostEvent {
    pub const VISIBILITY: EventVisibility = EventVisibility::Public;
}

impl Event for SessionModelPermissionLostEvent {
    const NAME: &'static str = "cac-llm/session.model_permission_lost";
    type Args = EventEnvelope<SessionModelPermissionLost>;
    type Output = ();
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionModelPermissionRestored {
    pub model: String,
}

pub struct SessionModelPermissionRestoredEvent;

impl SessionModelPermissionRestoredEvent {
    pub const VISIBILITY: EventVisibility = EventVisibility::Public;
}

impl Event for SessionModelPermissionRestoredEvent {
    const NAME: &'static str = "cac-llm/session.model_permission_restored";
    type Args = EventEnvelope<SessionModelPermissionRestored>;
    type Output = ();
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogEmpty {
    pub reason: CatalogEmptyReason,
    pub message: String,
}

pub struct CatalogEmptyEvent;

impl CatalogEmptyEvent {
    pub const VISIBILITY: EventVisibility = EventVisibility::Public;
}

impl Event for CatalogEmptyEvent {
    const NAME: &'static str = "cac-llm/catalog.empty";
    type Args = EventEnvelope<CatalogEmpty>;
    type Output = ();
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogModelUpdated {
    pub provider_id: String,
    pub model_id: String,
    pub revision: u64,
    /// Captured at this revision. None means the model was removed.
    pub capabilities: Option<core_contracts::ModelCapabilities>,
}

pub struct CatalogModelUpdatedEvent;

impl CatalogModelUpdatedEvent {
    pub const VISIBILITY: EventVisibility = EventVisibility::Public;
}

impl Event for CatalogModelUpdatedEvent {
    const NAME: &'static str = "cac-llm/catalog.model_updated";
    type Args = EventEnvelope<CatalogModelUpdated>;
    type Output = ();
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderAccountAdded {
    pub provider_id: String,
    pub account_id: String,
    pub auth_version: Option<u64>,
}

pub struct ProviderAccountAddedEvent;

impl ProviderAccountAddedEvent {
    pub const VISIBILITY: EventVisibility = EventVisibility::Internal;
}

impl Event for ProviderAccountAddedEvent {
    const NAME: &'static str = "model-custom/account.added";
    type Args = EventEnvelope<ProviderAccountAdded>;
    type Output = ();
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderAccountRemoved {
    pub provider_id: String,
    pub account_id: String,
    pub auth_version: Option<u64>,
}

pub struct ProviderAccountRemovedEvent;

impl ProviderAccountRemovedEvent {
    pub const VISIBILITY: EventVisibility = EventVisibility::Internal;
}

impl Event for ProviderAccountRemovedEvent {
    const NAME: &'static str = "model-custom/account.removed";
    type Args = EventEnvelope<ProviderAccountRemoved>;
    type Output = ();
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderAccountSwitched {
    pub provider_id: String,
    pub account_id: String,
    pub previous_account_id: Option<String>,
    pub auth_version: Option<u64>,
}

pub struct ProviderAccountSwitchedEvent;

impl ProviderAccountSwitchedEvent {
    pub const VISIBILITY: EventVisibility = EventVisibility::Internal;
}

impl Event for ProviderAccountSwitchedEvent {
    const NAME: &'static str = "model-custom/account.switched";
    type Args = EventEnvelope<ProviderAccountSwitched>;
    type Output = ();
}
