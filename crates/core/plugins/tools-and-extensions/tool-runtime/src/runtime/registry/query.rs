//! Reauthorize and select first; cache only immutable presentation afterwards.
use super::{Entry, LocalToolRegistry, names};
use observability_service_contracts::{
    OperationFact, OperationKind, QueryOperation, RecordedCacheEvent, RecordedCacheReason,
};
use std::{collections::LinkedList, mem::size_of, num::NonZeroUsize};
use tool_execution_contracts::{
    ToolInfo, ToolRegistryViewReference, ToolRuntimeError, ToolSchemaOrder, ToolSchemaProjection,
    ToolSchemaQuery, ToolSchemaSnapshot,
};

#[derive(Default)]
struct InsertFacts {
    entry_evictions: u64,
    entry_bytes: u64,
    byte_evictions: u64,
    byte_bytes: u64,
    inserted_bytes: u64,
    oversized: bool,
}

#[derive(PartialEq)]
struct Key {
    view: ToolRegistryViewReference,
    revision: u64,
    plan: u64,
    order: ToolSchemaOrder,
    explicit_selection: bool,
    defer_loading: bool,
    // Within this exact view generations never repeat, even when an invisible
    // registration did not change its effective revision. No Entry or control
    // receipt needs to survive in the cache to identify these actual instances.
    selected_instances: Vec<u64>,
}
pub(super) struct CachedProjection {
    key: Key,
    projection: ToolSchemaProjection,
    bytes: usize,
}
pub(super) struct ProjectionCache {
    entries: LinkedList<CachedProjection>,
    bytes: usize,
    entry_limit: usize,
    byte_limit: usize,
}
impl Default for ProjectionCache {
    fn default() -> Self {
        Self::new(
            NonZeroUsize::new(usize::MAX).expect("nonzero"),
            NonZeroUsize::new(usize::MAX).expect("nonzero"),
        )
    }
}
impl ProjectionCache {
    pub(super) fn new(entries: NonZeroUsize, bytes: NonZeroUsize) -> Self {
        Self {
            entries: LinkedList::new(),
            bytes: 0,
            entry_limit: entries.get(),
            byte_limit: bytes.get(),
        }
    }
    fn key_fits(&self, selected: usize) -> bool {
        size_of::<CachedProjection>()
            .saturating_add(4 * size_of::<usize>())
            .saturating_add(selected.saturating_mul(size_of::<u64>()))
            <= self.byte_limit
    }
    fn get(&mut self, key: &Key) -> Option<(ToolSchemaProjection, usize)> {
        let index = self.entries.iter().position(|entry| &entry.key == key)?;
        let mut tail = self.entries.split_off(index);
        let entry = tail.pop_front().expect("the located cache entry exists");
        let value = (entry.projection.clone(), entry.bytes);
        self.entries.append(&mut tail);
        self.entries.push_back(entry);
        Some(value)
    }
    fn insert(
        &mut self,
        key: Key,
        projection: ToolSchemaProjection,
    ) -> (LinkedList<CachedProjection>, InsertFacts) {
        // The list has no spare capacity: account the node, all key capacity,
        // shared view header and every retained projection allocation. Opaque
        // capabilities/ToolInfo never reside in this cache at all.
        let bytes = size_of::<CachedProjection>()
            .saturating_add(4 * size_of::<usize>())
            .saturating_add(
                key.selected_instances
                    .capacity()
                    .saturating_mul(size_of::<u64>()),
            )
            .saturating_add(projection.retained_bytes());
        let mut expired = LinkedList::new();
        let mut facts = InsertFacts::default();
        if bytes > self.byte_limit {
            facts.oversized = true;
            expired.push_back(CachedProjection {
                key,
                projection,
                bytes,
            });
            return (expired, facts);
        }
        while self.entries.len() >= self.entry_limit || self.bytes > self.byte_limit - bytes {
            let entry_limit = self.entries.len() >= self.entry_limit;
            let Some(old) = self.entries.pop_front() else {
                break;
            };
            self.bytes -= old.bytes;
            if entry_limit {
                facts.entry_evictions += 1;
                facts.entry_bytes = facts.entry_bytes.saturating_add(old.bytes as u64);
            } else {
                facts.byte_evictions += 1;
                facts.byte_bytes = facts.byte_bytes.saturating_add(old.bytes as u64);
            }
            expired.push_back(old);
        }
        self.bytes += bytes;
        facts.inserted_bytes = bytes as u64;
        self.entries.push_back(CachedProjection {
            key,
            projection,
            bytes,
        });
        (expired, facts)
    }
    fn clear(&mut self) -> LinkedList<CachedProjection> {
        self.bytes = 0;
        std::mem::take(&mut self.entries)
    }
}
impl LocalToolRegistry {
    pub(super) fn record_cache_clear(
        &self,
        expired: &LinkedList<CachedProjection>,
        reason: RecordedCacheReason,
        span: &super::super::diagnostics::Span,
    ) {
        span.fact(OperationFact::Cache {
            event: RecordedCacheEvent::Invalidated,
            reason: Some(reason),
            entries: expired.len() as u64,
            bytes: expired
                .iter()
                .fold(0u64, |sum, e| sum.saturating_add(e.bytes as u64)),
        });
    }
    /// Called while the registry lock is held; the caller releases returned
    /// data after releasing that lock. Cache poisoning only disables this
    /// optimization, never bypasses catalog validation or changes its result.
    pub(super) fn clear_projection_cache(&self) -> LinkedList<CachedProjection> {
        // Unlike executable registry state, this lock holds only disposable
        // presentation data. Even a poisoned cache must release its old rows
        // on retirement; queries never use poisoned entries for a hit.
        let mut cache = self
            .schema_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache.clear()
    }
    pub(super) fn query_schemas(
        &self,
        query: &ToolSchemaQuery,
    ) -> Result<ToolSchemaSnapshot, ToolRuntimeError> {
        let observation = self
            .diagnostics
            .root(OperationKind::Query(QueryOperation::Schemas));
        let result = (|| {
            self.authority.validate_policy(&query.access)?;
            let state = self.state()?;
            let session_discovered = super::discovery::session_selection(
                &state.discovery,
                Some(query.access.caller().session_id()),
            );
            let mapping = names::visible(&state, query.access.scope());
            let mut selected: Vec<(&Entry, ToolInfo)> = mapping
                .iter()
                .filter(|(name, entry)| *name == entry.registration.name())
                .map(|(_, entry)| {
                    let info = Self::mapped_info(entry, &mapping, &query.access);
                    (entry.as_ref(), info)
                })
                .filter(|(entry, info)| {
                    // A deferred registration is hidden only when this request
                    // asks for deferral, and then until the session discovers
                    // it. An explicit caller selection never grants or revokes
                    // access, and neither does the deferral flag.
                    let deferred = query.defer_loading
                        && super::discovery::is_deferred(&state.presentations, entry);
                    info.permits_requested(&info.schema.name, &query.access)
                        && (!deferred
                            || session_discovered
                                .is_some_and(|names| names.contains(&info.schema.name)))
                        && query.selection.as_ref().is_none_or(|names| {
                            names
                                .iter()
                                .any(|name| info.permits_requested(name, &query.access))
                        })
                })
                .collect();
            selected.sort_by(|(left, _), (right, _)| {
                let order = match query.order {
                    ToolSchemaOrder::Name => std::cmp::Ordering::Equal,
                    ToolSchemaOrder::Registration => {
                        left.options.display_order.cmp(&right.options.display_order)
                    }
                };
                order.then_with(|| left.registration.name().cmp(right.registration.name()))
            });
            // Reject an oversized key before allocating/cloning its instance list.
            let allowed_key = self
                .schema_cache
                .lock()
                .map(|cache| cache.key_fits(selected.len()));
            let mut bypass = match allowed_key {
                Ok(true) => None,
                Ok(false) => Some(RecordedCacheReason::OversizedKey),
                Err(_) => Some(RecordedCacheReason::Unavailable),
            };
            let key = bypass.is_none().then(|| Key {
                view: self.view.clone(),
                revision: state.version,
                plan: query.plan_version,
                order: query.order,
                explicit_selection: query.selection.is_some(),
                defer_loading: query.defer_loading,
                // Selection names absent from this live authorized set have no
                // presentation effect. An explicit empty selection differs from
                // an unrestricted query; equivalent effective selections may share.
                selected_instances: selected
                    .iter()
                    .map(|(entry, _)| entry.registration.generation())
                    .collect(),
            });
            let cached = key.as_ref().and_then(|key| match self.schema_cache.lock() {
                Ok(mut cache) => cache.get(key),
                Err(_) => {
                    bypass = Some(RecordedCacheReason::Unavailable);
                    None
                }
            });
            let snapshot = crate::runtime::schema_projection::project(
                self.view.clone(),
                state.version,
                query,
                selected.into_iter().map(|(_, info)| info).collect(),
                cached.as_ref().map(|(projection, _)| projection),
            );
            let reused = cached
                .as_ref()
                .is_some_and(|(p, _)| std::ptr::eq(p.bytes().as_ptr(), snapshot.bytes().as_ptr()));
            let mut insertion = InsertFacts::default();
            let expired = if cached.is_none() {
                key.and_then(|key| match self.schema_cache.lock() {
                    Ok(mut cache) => {
                        let (expired, facts) = cache.insert(key, snapshot.projection().clone());
                        insertion = facts;
                        Some(expired)
                    }
                    Err(_) => {
                        bypass = Some(RecordedCacheReason::Unavailable);
                        None
                    }
                })
            } else {
                None
            };
            // The state guard spans selection, projection and cache insertion.
            // Unregister/retire cannot interleave and refill an invalidated view.
            drop(state);
            drop(expired);
            if insertion.oversized {
                bypass = Some(RecordedCacheReason::OversizedProjection);
            }
            let (event, reason, entries, bytes) = if let Some(reason) = bypass {
                (RecordedCacheEvent::Bypass, Some(reason), 0, 0)
            } else if reused {
                (
                    RecordedCacheEvent::Hit,
                    None,
                    1,
                    cached.as_ref().map_or(0, |(_, bytes)| *bytes as u64),
                )
            } else {
                (
                    RecordedCacheEvent::Miss,
                    Some(RecordedCacheReason::KeyMiss),
                    u64::from(insertion.inserted_bytes != 0),
                    insertion.inserted_bytes,
                )
            };
            observation.fact(OperationFact::Cache {
                event,
                reason,
                entries,
                bytes,
            });
            for (entries, bytes, reason) in [
                (
                    insertion.entry_evictions,
                    insertion.entry_bytes,
                    RecordedCacheReason::EntryLimit,
                ),
                (
                    insertion.byte_evictions,
                    insertion.byte_bytes,
                    RecordedCacheReason::ByteLimit,
                ),
            ] {
                if entries != 0 {
                    observation.fact(OperationFact::Cache {
                        event: RecordedCacheEvent::Evicted,
                        reason: Some(reason),
                        entries,
                        bytes,
                    });
                }
            }
            observation.fact(OperationFact::Projection {
                entries: snapshot.schemas().len() as u64,
                bytes: snapshot.projection().retained_bytes() as u64,
                reused,
            });
            Ok(snapshot)
        })();
        observation.result(result)
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/runtime/registry/query.rs"]
mod tests;
