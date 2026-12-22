//! Route a completion only to the contributor request which allocated its ID.
use super::Scope;
use cordis_plugin_sdk::{CallbackError, Listener, ListenerOptions, PluginRunContext, ServiceRef};
use model_access_contracts::services::{
    CatalogContributorService, CatalogRefreshOutcome as Outcome, CatalogRefreshPhase as Phase,
    CatalogRefreshRequest, CatalogRefreshTrigger as Trigger, ModelCatalogRefreshFinished,
    ModelCatalogUpdated, RefreshDisposition,
};
use model_selection_contracts::{ModelCatalogRefreshFinishedEvent, ModelCatalogUpdatedEvent};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::sync::oneshot;

fn request(scope: Scope, trigger: Trigger) -> CatalogRefreshRequest {
    // Unique across plugin generations within this process, including late callbacks.
    static NEXT: AtomicU64 = AtomicU64::new(1);
    CatalogRefreshRequest {
        scope,
        trigger,
        refresh_id: format!("catalog-{}", NEXT.fetch_add(1, Ordering::Relaxed)),
    }
}

#[derive(Clone, Default)]
pub(super) struct Completions(Arc<Mutex<BTreeMap<String, Slot>>>);
struct Slot {
    scope: Scope,
    provider: String,
    catalog: Option<oneshot::Sender<Outcome>>,
    auxiliary: Option<oneshot::Sender<Outcome>>,
}
struct Ticket {
    id: String,
    registry: Completions,
    catalog: oneshot::Receiver<Outcome>,
    auxiliary: Option<oneshot::Receiver<Outcome>>,
}
impl Drop for Ticket {
    fn drop(&mut self) {
        if let Ok(mut slots) = self.registry.0.lock() {
            slots.remove(&self.id);
        }
    }
}

impl Completions {
    fn register(&self, req: &CatalogRefreshRequest, provider: String) -> io::Result<Ticket> {
        let (tx, catalog) = oneshot::channel();
        let (aux, auxiliary) = oneshot::channel();
        self.0
            .lock()
            .map_err(|_| io::Error::other("catalog completion registry unavailable"))?
            .insert(
                req.refresh_id.clone(),
                Slot {
                    scope: req.scope.clone(),
                    provider,
                    catalog: Some(tx),
                    auxiliary: Some(aux),
                },
            );
        Ok(Ticket {
            id: req.refresh_id.clone(),
            registry: self.clone(),
            catalog,
            auxiliary: Some(auxiliary),
        })
    }
    fn finish(&self, event: ModelCatalogRefreshFinished) {
        let Ok(mut slots) = self.0.lock() else { return };
        let Some(slot) = slots.get_mut(&event.refresh_id) else {
            return;
        };
        if event.trigger != Trigger::ForceRefresh
            || event.scope != slot.scope
            || event.provider_id != slot.provider
        {
            return;
        }
        let tx = match event.phase {
            Phase::CatalogReady => slot.catalog.take(),
            Phase::AuxiliaryReady if slot.catalog.is_none() => slot.auxiliary.take(),
            _ => None,
        };
        if let Some(tx) = tx {
            let _ = tx.send(event.outcome);
        }
    }
}

#[derive(Default)]
pub(crate) struct Batch {
    tickets: Vec<Ticket>,
    failed: bool,
}
impl Batch {
    pub(super) fn immediate(&self) -> bool {
        self.tickets.is_empty() && !self.failed
    }
    pub(super) async fn catalog(&mut self) -> io::Result<()> {
        for ticket in &mut self.tickets {
            self.failed |= !matches!((&mut ticket.catalog).await, Ok(Outcome::Success));
        }
        if self.failed {
            return Err(io::Error::other("catalog contributor failed"));
        }
        Ok(())
    }
    pub(super) fn has_auxiliary(&self) -> bool {
        self.tickets.iter().any(|t| t.auxiliary.is_some())
    }
    pub(super) async fn auxiliary(&mut self) -> io::Result<()> {
        for ticket in &mut self.tickets {
            if let Some(rx) = ticket.auxiliary.take() {
                self.failed |= !matches!(rx.await, Ok(Outcome::Success));
            }
        }
        if self.failed {
            return Err(io::Error::other("catalog auxiliary refresh failed"));
        }
        Ok(())
    }
}

fn schedule_active(sources: &CatalogContributorService) {
    for source in &sources.0 {
        for scope in source.refresh_scopes().into_iter().collect::<BTreeSet<_>>() {
            if source.refresh(request(scope, Trigger::IdleTimer)) == RefreshDisposition::Failed {
                agent_telemetry::event!(Warn, "Periodic catalog contributor refresh failed");
                tracing::warn!("Periodic catalog contributor refresh failed");
            }
        }
    }
}
impl super::Coordinator {
    pub(crate) async fn contributors(
        &self,
        service: ServiceRef<CatalogContributorService>,
        scope: Scope,
        force: bool,
    ) -> io::Result<Batch> {
        let registry = self.completions.clone();
        tokio::task::spawn_blocking(move || {
            service
                .call(|sources, _| {
                    let mut batch = Batch::default();
                    for source in &sources.0 {
                        if !force {
                            source.refresh(request(scope.clone(), Trigger::ListModels));
                            continue;
                        }
                        let req = request(scope.clone(), Trigger::ForceRefresh);
                        // Register before invoking the source: a fast callback can arrive
                        // before refresh() returns Pending.
                        let mut ticket = registry
                            .register(&req, source.contribute(scope.as_ref()).provider_id)?;
                        match source.refresh(req) {
                            RefreshDisposition::Completed => {}
                            RefreshDisposition::Failed => batch.failed = true,
                            RefreshDisposition::Pending { auxiliary } => {
                                if !auxiliary {
                                    ticket.auxiliary = None;
                                }
                                batch.tickets.push(ticket);
                            }
                        }
                    }
                    Ok::<_, io::Error>(batch)
                })
                .map_err(io::Error::other)?
        })
        .await
        .map_err(io::Error::other)?
    }

    pub(super) async fn tick_contributors(&self) {
        let Some(ctx) = self.context.clone() else {
            return;
        };
        let result = tokio::task::spawn_blocking(move || {
            let Ok(sources) = ctx.get::<CatalogContributorService>() else {
                return Ok(());
            };
            sources.call(|sources, _| {
                schedule_active(sources);
            })
        })
        .await;
        if !matches!(result, Ok(Ok(()))) {
            agent_telemetry::event!(Warn, "Catalog contributor scheduling failed");
            tracing::warn!("Catalog contributor scheduling failed");
        }
    }

    pub(crate) fn listen(&self, ctx: &PluginRunContext) -> io::Result<()> {
        let completions = self.completions.clone();
        ctx.on::<ModelCatalogRefreshFinishedEvent>(
            Listener::observer_sync(move |_, event: ModelCatalogRefreshFinished| {
                completions.finish(event);
                Ok::<(), CallbackError>(())
            })
            .options(ListenerOptions::global()),
        )
        .map_err(io::Error::other)?;
        let coordinator = self.clone();
        ctx.on::<ModelCatalogUpdatedEvent>(
            Listener::observer(move |_, event: ModelCatalogUpdated| {
                let worker = coordinator.clone();
                async move {
                    if worker.changed_revision(event)
                        && let Some(publish) = &worker.changed
                    {
                        publish().await;
                    }
                    Ok::<(), CallbackError>(())
                }
            })
            .options(ListenerOptions::global()),
        )
        .map_err(io::Error::other)?;
        Ok(())
    }

    fn changed_revision(&self, event: ModelCatalogUpdated) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        if event.provider_id.is_empty() || event.content_sha256.is_empty() {
            return false;
        }
        let key = (event.scope.clone(), event.provider_id);
        if state
            .revisions
            .get(&key)
            .is_some_and(|(revision, _)| *revision >= event.revision)
        {
            return false;
        }
        let previous = state
            .revisions
            .insert(key, (event.revision, event.content_sha256.clone()));
        if previous.is_some_and(|(_, digest)| digest == event.content_sha256) {
            return false;
        }
        // This publication already invalidates the UI. Rebaseline the next
        // projection to avoid reporting the same revision a second time.
        if let Some((_, digest)) = state.active.get_mut(&event.scope) {
            *digest = None;
        }
        true
    }
}

#[cfg(test)]
#[path = "../../tests/unit/refresh/contributors.rs"]
mod tests;
