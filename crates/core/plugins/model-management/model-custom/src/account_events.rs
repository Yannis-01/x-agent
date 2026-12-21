//! Compare committed provider bindings. Never use credentials as account IDs.
use cac_llm_contracts::events::envelope;
use cordis_plugin_sdk::PluginRunContext;
use model_providers_contracts::events::{
    ProviderAccountAdded, ProviderAccountAddedEvent, ProviderAccountRemoved,
    ProviderAccountRemovedEvent, ProviderAccountSwitched, ProviderAccountSwitchedEvent,
};
use model_providers_contracts::services::ProviderAccounts;
#[cfg(test)]
#[path = "../tests/unit/account_events.rs"]
mod tests;

/// Called after the writer makes a new snapshot durable and active. A key
/// rotation under an existing ID is neither a new account nor a switch.
pub(crate) fn accounts_published(
    publisher: &PluginRunContext,
    provider: &str,
    before: &ProviderAccounts,
    after: &ProviderAccounts,
) {
    for (id, &auth_version) in &after.bindings {
        if !before.bindings.contains_key(id) {
            let event = envelope::<ProviderAccountAddedEvent, _>(
                "model-custom",
                ProviderAccountAdded {
                    provider_id: provider.into(),
                    account_id: id.clone(),
                    auth_version,
                },
            )
            .with_visibility(ProviderAccountAddedEvent::VISIBILITY);
            let _ = publisher.emit::<ProviderAccountAddedEvent>(event);
        }
    }
    for (id, &auth_version) in &before.bindings {
        if !after.bindings.contains_key(id) {
            let event = envelope::<ProviderAccountRemovedEvent, _>(
                "model-custom",
                ProviderAccountRemoved {
                    provider_id: provider.into(),
                    account_id: id.clone(),
                    auth_version,
                },
            )
            .with_visibility(ProviderAccountRemovedEvent::VISIBILITY);
            let _ = publisher.emit::<ProviderAccountRemovedEvent>(event);
        }
    }
    if before.active != after.active
        && let Some(id) = &after.active
        && let Some(&auth_version) = after.bindings.get(id)
    {
        let event = envelope::<ProviderAccountSwitchedEvent, _>(
            "model-custom",
            ProviderAccountSwitched {
                provider_id: provider.into(),
                account_id: id.clone(),
                previous_account_id: before.active.clone(),
                auth_version,
            },
        )
        .with_visibility(ProviderAccountSwitchedEvent::VISIBILITY);
        let _ = publisher.emit::<ProviderAccountSwitchedEvent>(event);
    }
}
