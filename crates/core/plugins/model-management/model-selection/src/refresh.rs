//! One bounded worker pool per plugin generation. Keep scope keys and
//! fingerprints only, never another copy of the response or credentials.
mod contributors;
use crate::{CatalogReader, RefreshPublisher, http};
use contributors::{Batch, Completions};
use core_contracts::ModelRouteScope;
use std::{
    collections::{BTreeMap, VecDeque},
    future::Future,
    io,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::mpsc,
    task::JoinSet,
    time::{Instant, MissedTickBehavior},
};

type Scope = Option<ModelRouteScope>;
const INTERVAL: Duration = Duration::from_secs(300);
const ACTIVE_TTL: Duration = Duration::from_secs(1800);
const WORKERS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogTrigger {
    List,
    Force(Instant),
    Periodic,
}

pub type CatalogRefresh = Arc<
    dyn Fn(Scope, CatalogTrigger) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send>>
        + Send
        + Sync,
>;

#[derive(Default)]
struct State {
    // True means another request arrived while this scope was refreshing.
    pending: BTreeMap<Scope, bool>,
    revisions: BTreeMap<(Scope, String), (u64, String)>,
    active: BTreeMap<Scope, (Instant, Option<u64>)>,
}

#[derive(Clone)]
pub(crate) struct Coordinator {
    state: Arc<Mutex<State>>,
    refresh: Option<CatalogRefresh>,
    finished: Option<RefreshPublisher>,
    changed: Option<RefreshPublisher>,
    queue: mpsc::Sender<(Pending, Batch)>,
    completions: Completions,
    pub(crate) context: Option<cordis_plugin_sdk::Context>,
}

// Release the scope on cancellation, timeout, worker failure or normal exit.
pub(crate) struct Pending {
    requested: Instant,
    state: Arc<Mutex<State>>,
    scope: Scope,
    released: bool,
}
impl Pending {
    fn take_repeat(&mut self, release: bool) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        if let Some(repeat) = state.pending.get_mut(&self.scope)
            && std::mem::take(repeat)
        {
            return true;
        }
        if release {
            state.pending.remove(&self.scope);
            self.released = true;
        }
        false
    }
}
impl Drop for Pending {
    fn drop(&mut self) {
        if !self.released
            && let Ok(mut state) = self.state.lock()
        {
            state.pending.remove(&self.scope);
        }
    }
}

impl Coordinator {
    pub(crate) fn deployment_refresh_activity(
        &self,
    ) -> model_selection_contracts::services::CatalogRefreshActivity {
        let state = self.state.clone();
        let publishes_completion = self.finished.is_some();
        model_selection_contracts::services::CatalogRefreshActivity(Arc::new(move || {
            // A forced workspace refresh also refreshes the deployment catalog.
            publishes_completion && state.lock().is_ok_and(|state| !state.pending.is_empty())
        }))
    }

    pub fn new(
        refresh: Option<CatalogRefresh>,
        finished: Option<RefreshPublisher>,
        changed: Option<RefreshPublisher>,
    ) -> (Self, mpsc::Receiver<(Pending, Batch)>) {
        let (queue, rx) = mpsc::channel(64);
        (
            Self {
                state: Default::default(),
                refresh,
                finished,
                changed,
                queue,
                completions: Default::default(),
                context: None,
            },
            rx,
        )
    }

    pub async fn observe(&self, scope: Scope, force: bool) {
        let Some(refresh) = &self.refresh else { return };
        let pending = {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            state
                .active
                .entry(scope.clone())
                .or_insert((Instant::now(), None))
                .0 = Instant::now();
            state.pending.contains_key(&scope)
        };
        if !force && !pending && refresh(scope, CatalogTrigger::List).await.is_err() {
            agent_telemetry::event!(
                Warn,
                "Model catalog read retained the last available snapshot",
            );
            tracing::warn!("Model catalog read retained the last available snapshot");
        }
    }

    pub async fn record(&self, scope: Scope, digest: u64) {
        let changed = self
            .state
            .lock()
            .ok()
            .and_then(|mut state| state.active.get_mut(&scope)?.1.replace(digest))
            .is_some_and(|old| old != digest);
        if changed && let Some(notify) = &self.changed {
            notify().await;
        }
    }

    pub(crate) fn begin(&self, scope: Scope) -> io::Result<Option<Pending>> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| io::Error::other("catalog coordinator unavailable"))?;
        if let Some(repeat) = state.pending.get_mut(&scope) {
            *repeat = true;
            return Ok(None);
        }
        state.pending.insert(scope.clone(), false);
        Ok(Some(Pending {
            requested: Instant::now(),
            state: self.state.clone(),
            scope,
            released: false,
        }))
    }

    pub(crate) async fn submit(&self, pending: Pending, batch: Batch) -> io::Result<()> {
        if self.refresh.is_none() && batch.immediate() {
            if let Some(publish) = &self.finished {
                publish().await;
            }
            return Ok(());
        }
        self.queue
            .try_send((pending, batch))
            .map_err(|_| io::Error::other("catalog refresh queue unavailable"))
    }

    async fn snapshot(&self, scope: Scope, reader: &CatalogReader) -> io::Result<()> {
        let read = reader(scope.clone()).await?;
        let context = self.context.clone();
        let key = scope.clone();
        let project = move || {
            let contributors = context.and_then(|ctx| {
                ctx.get::<model_access_contracts::services::CatalogContributorService>()
                    .ok()
            });
            http::catalog_digest(&http::project_catalog(
                read,
                contributors,
                key.as_ref(),
                true,
            ))
        };
        let digest = if self.context.is_some() {
            tokio::task::spawn_blocking(project)
                .await
                .map_err(io::Error::other)?
        } else {
            project()
        };
        self.record(scope, digest).await;
        Ok(())
    }

    async fn run_one(&self, scope: Scope, trigger: CatalogTrigger) -> io::Result<()> {
        if let Some(refresh) = &self.refresh {
            refresh(scope, trigger).await?;
        }
        Ok(())
    }

    async fn force(&self, mut pending: Pending, mut batch: Batch, reader: &CatalogReader) {
        let scope = pending.scope.clone();
        let trigger = CatalogTrigger::Force(pending.requested);
        let catalog = async {
            let (mut custom, external) =
                tokio::join!(self.run_one(scope.clone(), trigger), batch.catalog());
            external?;
            loop {
                if !pending.take_repeat(false) {
                    custom?;
                    self.snapshot(scope.clone(), reader).await?;
                    if !pending.take_repeat(!batch.has_auxiliary()) {
                        break;
                    }
                }
                // Recheck edits received during this wave without fetching
                // unchanged registrations or re-triggering external sources.
                custom = self.run_one(scope.clone(), trigger).await;
            }
            Ok::<(), io::Error>(())
        };
        if !matches!(tokio::time::timeout(INTERVAL, catalog).await, Ok(Ok(()))) {
            agent_telemetry::event!(Warn, "Model catalog refresh failed");
            tracing::warn!("Model catalog refresh failed");
            return;
        }
        if let Some(publish) = &self.finished {
            publish().await;
        }
        if !batch.has_auxiliary() {
            return;
        }
        let auxiliary = async {
            let result = batch.auxiliary().await;
            loop {
                if pending.take_repeat(false) {
                    self.run_one(scope.clone(), trigger).await?;
                }
                self.snapshot(scope.clone(), reader).await?;
                if !pending.take_repeat(true) {
                    break;
                }
                self.run_one(scope.clone(), trigger).await?;
            }
            result
        };
        if matches!(tokio::time::timeout(INTERVAL, auxiliary).await, Ok(Ok(()))) {
            if let Some(publish) = &self.finished {
                publish().await;
            }
        } else {
            agent_telemetry::event!(Warn, "Auxiliary model catalog refresh failed");
            tracing::warn!("Auxiliary model catalog refresh failed");
        }
    }

    fn periodic_scopes(&self) -> VecDeque<Scope> {
        let Ok(mut state) = self.state.lock() else {
            return VecDeque::new();
        };
        state
            .active
            .retain(|scope, (last, _)| scope.is_none() || last.elapsed() < ACTIVE_TTL);
        state.active.entry(None).or_insert((Instant::now(), None));
        state
            .active
            .keys()
            .filter(|s| !state.pending.contains_key(*s))
            .cloned()
            .collect()
    }

    pub async fn run(self, mut rx: mpsc::Receiver<(Pending, Batch)>, reader: CatalogReader) {
        let mut timer = tokio::time::interval_at(Instant::now() + INTERVAL, INTERVAL);
        timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut periodic = VecDeque::new();
        let mut jobs = JoinSet::new();
        let mut contributors = JoinSet::new();
        loop {
            tokio::select! {
                biased;
                Some(result) = jobs.join_next(), if !jobs.is_empty() => {
                    if result.is_err() {
                        tracing::warn!("Model catalog refresh worker stopped unexpectedly");
                    }
                }
                Some(_) = contributors.join_next(), if !contributors.is_empty() => {}
                Some((pending, batch)) = rx.recv(), if jobs.len() < WORKERS => {
                    let worker = self.clone();
                    let reader = reader.clone();
                    jobs.spawn(async move { worker.force(pending, batch, &reader).await });
                }
                _ = timer.tick(), if periodic.is_empty() => {
                    if contributors.is_empty() {
                        let worker = self.clone();
                        contributors.spawn(async move { worker.tick_contributors().await });
                    }
                    if self.refresh.is_some() {
                        periodic = self.periodic_scopes();
                    }
                }
                _ = std::future::ready(()), if jobs.len() < WORKERS && !periodic.is_empty() => {
                    let Some(scope) = periodic.pop_front() else { continue };
                    if self.state.lock().is_ok_and(|state| state.pending.contains_key(&scope)) {
                        continue;
                    }
                    let worker = self.clone();
                    let reader = reader.clone();
                    jobs.spawn(async move {
                        let refresh = async {
                            worker.run_one(scope.clone(), CatalogTrigger::Periodic).await?;
                            worker.snapshot(scope, &reader).await
                        };
                        if !matches!(tokio::time::timeout(INTERVAL, refresh).await, Ok(Ok(()))) {
                            tracing::warn!("Periodic model catalog refresh failed");
                        }
                    });
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/refresh.rs"]
mod tests;
