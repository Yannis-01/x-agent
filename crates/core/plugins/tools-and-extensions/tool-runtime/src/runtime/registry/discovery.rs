//! Explicit per-session discovery state and the presentation metadata that
//! decides which registrations may be discovered at all.
//!
//! The registry never searches and never knows which tool performs discovery.
//! It only records what a trusted caller explicitly submitted, revalidates
//! every submitted name against the live authorized view, and lets a schema
//! query without an explicit selection see the session's discovered set in
//! addition to the always-visible registrations.
use super::{Entry, LocalToolRegistry, State, names};
use core_contracts::SessionId;
use std::collections::{BTreeMap, BTreeSet};
use tool_execution_contracts::{ToolAccessPolicy, ToolInfo, ToolName, ToolRuntimeError};

/// Model-facing presentation hints owned by one registration.
///
/// Neither field is interpreted by the runtime beyond projection: a deferred
/// registration is hidden from callers without discovery state, and the search
/// hint is opaque text carried for discovery consumers.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ToolPresentation {
    /// Extra retrieval text that discovery services may index.
    pub search_hint: Option<String>,
    /// A deferred registration is only shown after explicit session discovery.
    pub defer_loading: bool,
}

/// A rejected explicit discovery update.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum DiscoveryError {
    #[error(transparent)]
    Runtime(#[from] ToolRuntimeError),
    #[error("tool {name} is not eligible for deferred discovery")]
    NotDeferred { name: ToolName },
}

/// Confirmation of one accepted explicit discovery update.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiscoveryReceipt {
    /// Every name now discovered for this session, including earlier updates.
    pub discovered: BTreeSet<ToolName>,
    /// Monotonic selection version for this session. Callers that cache a
    /// projection pass it as `ToolSchemaQuery::plan_version`.
    pub selection_version: u64,
}

#[derive(Default)]
pub(super) struct SessionDiscovery {
    pub(super) names: BTreeSet<ToolName>,
    pub(super) version: u64,
}

pub(super) fn presentation_of<'a>(
    presentations: &'a [(tool_execution_contracts::ToolRegistration, ToolPresentation)],
    entry: &'a Entry,
) -> Option<&'a ToolPresentation> {
    presentations
        .iter()
        .find(|(registration, _)| registration == &entry.registration)
        .map(|(_, presentation)| presentation)
}

pub(super) fn is_deferred(
    presentations: &[(tool_execution_contracts::ToolRegistration, ToolPresentation)],
    entry: &Entry,
) -> bool {
    presentation_of(presentations, entry).is_some_and(|p| p.defer_loading)
}

/// Character volume of one deferrable tool's terms, saturated at `u64::MAX`.
pub(super) fn accumulated(terms: &[u64]) -> u64 {
    terms
        .iter()
        .fold(0u64, |total, term| total.saturating_add(*term))
}

/// Session-keyed effective selection for callers that did not pass one.
///
/// `None` means the caller has no discovery state, so nothing is added.
pub(super) fn session_selection<'a>(
    discovery: &'a BTreeMap<SessionId, SessionDiscovery>,
    session: Option<&SessionId>,
) -> Option<&'a BTreeSet<ToolName>> {
    session
        .and_then(|session| discovery.get(session))
        .map(|s| &s.names)
}

impl LocalToolRegistry {
    /// Record that a session explicitly discovered these names.
    ///
    /// Every name must resolve to a live registration that the same policy may
    /// use and that declared `defer_loading`; one invalid name rejects the whole
    /// update so a session never observes a partially applied discovery.
    pub(super) fn discover_in(
        &self,
        state: &mut State,
        session: &SessionId,
        names: &BTreeSet<ToolName>,
        access: &ToolAccessPolicy,
    ) -> Result<DiscoveryReceipt, DiscoveryError> {
        self.authority
            .validate_policy(access)
            .map_err(ToolRuntimeError::from)?;
        let mapping = names::visible(state, access.scope());
        let mut resolved = Vec::with_capacity(names.len());
        for name in names {
            let Some(entry) = mapping.get(name).copied() else {
                return Err(ToolRuntimeError::NotFound { name: name.clone() }.into());
            };
            if !access.permits(name, &entry.definition.required_capabilities)
                || !access.permits(
                    entry.registration.name(),
                    &entry.definition.required_capabilities,
                )
            {
                return Err(ToolRuntimeError::NotVisible { name: name.clone() }.into());
            }
            if !is_deferred(&state.presentations, entry) {
                return Err(DiscoveryError::NotDeferred { name: name.clone() });
            }
            resolved.push(entry.registration.name().clone());
        }
        let discovery = state.discovery.entry(session.clone()).or_default();
        let changed = resolved
            .iter()
            .any(|name| discovery.names.insert(name.clone()));
        if changed {
            discovery.version = discovery
                .version
                .checked_add(1)
                .ok_or(ToolRuntimeError::Unavailable)?;
        }
        Ok(DiscoveryReceipt {
            discovered: discovery.names.clone(),
            selection_version: discovery.version,
        })
    }

    /// Deferred registrations visible under one policy with their presentation.
    pub(crate) fn deferred_presented(
        &self,
        access: &ToolAccessPolicy,
    ) -> Result<Vec<(ToolInfo, ToolPresentation)>, ToolRuntimeError> {
        let state = self.state()?;
        let mapping = names::visible(&state, access.scope());
        let mut infos: Vec<(ToolInfo, ToolPresentation)> = mapping
            .iter()
            .filter_map(|(name, entry)| {
                (name == entry.registration.name())
                    .then(|| presentation_of(&state.presentations, entry))
                    .flatten()
                    .filter(|presentation| presentation.defer_loading)
                    .map(|presentation| {
                        (
                            Self::mapped_info(entry, &mapping, access),
                            presentation.clone(),
                        )
                    })
            })
            .filter(|(info, _)| info.permits_requested(&info.schema.name, access))
            .collect();
        infos.sort_by(|left, right| left.0.schema.name.cmp(&right.0.schema.name));
        Ok(infos)
    }

    /// Character volume of the deferrable registrations visible under one policy.
    ///
    /// The volume is the sum, over each deferrable tool, of its name length,
    /// description length and serialized input schema length. A serialization
    /// failure contributes zero for that tool instead of failing the listing.
    pub(in crate::runtime) fn deferrable_chars(
        &self,
        access: &ToolAccessPolicy,
    ) -> Result<u64, ToolRuntimeError> {
        let state = self.state()?;
        let mapping = names::visible(&state, access.scope());
        let mut total = 0u64;
        for (name, entry) in mapping.iter() {
            if *name != *entry.registration.name() || !is_deferred(&state.presentations, entry) {
                continue;
            }
            let info = Self::mapped_info(entry, &mapping, access);
            if !info.permits_requested(&info.schema.name, access) {
                continue;
            }
            let schema_chars = serde_json::to_string(&entry.definition.input_schema)
                .map(|text| text.chars().count() as u64)
                .unwrap_or(0);
            total = accumulated(&[
                total,
                entry.definition.name.as_str().chars().count() as u64,
                entry.definition.description.chars().count() as u64,
                schema_chars,
            ]);
        }
        Ok(total)
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/runtime/registry/discovery.rs"]
mod tests;
