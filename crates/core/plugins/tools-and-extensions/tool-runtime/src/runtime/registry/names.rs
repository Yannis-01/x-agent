//! Resolve explicit alternate names together with their canonical registration.
use super::{Entry, State};
use std::{collections::BTreeMap, sync::Arc};
use tool_execution_contracts::{ScopeKey, ToolName, ToolRegistration};

pub(super) type Mapping<'a> = BTreeMap<ToolName, &'a Arc<Entry>>;

fn from_entries<'a>(entries: &[&'a Arc<Entry>], scope: &ScopeKey) -> Mapping<'a> {
    let mut names = BTreeMap::new();
    let mut current = Some(scope);
    while let Some(route) = current {
        let mut local: Vec<_> = entries
            .iter()
            .copied()
            .filter(|entry| entry.options.enabled && entry.registration.scope() == route)
            .collect();
        local.sort_by_key(|entry| std::cmp::Reverse(entry.options.priority));
        for entry in local {
            let canonical = entry.registration.name();
            // A hidden canonical group contributes no alternate names. A
            // lower-priority definition cannot bypass its canonical winner.
            if names.contains_key(canonical) {
                continue;
            }
            names.insert(canonical.clone(), entry);
            for alias in &entry.definition.aliases {
                names.entry(alias.clone()).or_insert(entry);
            }
        }
        current = route.parent();
    }
    names
}
pub(super) fn visible<'a>(state: &'a State, scope: &ScopeKey) -> Mapping<'a> {
    from_entries(&state.entries.iter().collect::<Vec<_>>(), scope)
}

/// All distinct runtime mappings occur at registration routes: routes without
/// their own entries inherit their nearest such ancestor's mapping. Alias group
/// suppression can unhide an ancestor group at a child, so looking only at the
/// changed registration's own route would miss real descendant changes.
pub(super) fn changes_view(
    state: &State,
    added: Option<&Arc<Entry>>,
    removed: Option<&ToolRegistration>,
) -> bool {
    let before: Vec<_> = state.entries.iter().collect();
    let after: Vec<_> = state
        .entries
        .iter()
        .filter(|entry| removed.is_none_or(|removed| &entry.registration != removed))
        .chain(added)
        .collect();
    let mut scopes: Vec<&ScopeKey> = Vec::new();
    for entry in before.iter().chain(&after) {
        let scope = entry.registration.scope();
        if !scopes.contains(&scope) {
            scopes.push(scope);
        }
    }
    scopes.into_iter().any(|scope| {
        let old = from_entries(&before, scope);
        let new = from_entries(&after, scope);
        old.len() != new.len()
            || old.iter().any(|(name, entry)| {
                !new.get(name)
                    .is_some_and(|current| Arc::ptr_eq(entry, current))
            })
    })
}

#[cfg(test)]
#[path = "../../../tests/unit/runtime/registry/names.rs"]
mod tests;
