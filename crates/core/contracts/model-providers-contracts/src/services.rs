//! In-process hooks for provider account writers.

use std::{collections::BTreeMap, sync::Arc};

#[derive(Default)]
pub struct ProviderAccounts {
    /// Opaque stable account ID -> authentication version (not a token).
    pub bindings: BTreeMap<String, Option<u64>>,
    pub active: Option<String>,
}

/// Writer-facing hook. Supply snapshots only after both durability and activation succeed.
pub struct ProviderAccountNotifications(
    pub Arc<dyn Fn(&str, &ProviderAccounts, &ProviderAccounts) + Send + Sync>,
);

impl cordis_rs::Service for ProviderAccountNotifications {
    const NAME: &'static str = "codeagent.model.provider-account-notifications";
}
