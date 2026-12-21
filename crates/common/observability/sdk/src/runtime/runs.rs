//! Correlate lifecycle callbacks and child submissions without holding locks across awaits.
use super::{Context, Identity, Incoming};
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex, MutexGuard},
    time::{Duration, Instant},
};

const LIMIT: usize = 4096;
const TTL: Duration = Duration::from_secs(3600);
#[derive(Clone, Copy, Debug)]
pub enum SubagentRelationship {
    Sync,
    Detached,
}
impl SubagentRelationship {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Sync => "sync",
            Self::Detached => "detached",
        }
    }
}
struct Pending {
    parent_session: String,
    parent: Option<Context>,
    agent_id: String,
    relationship: SubagentRelationship,
    registered: Instant,
}
struct Run {
    root: Context,
    turn: Option<Context>,
    finished: Option<Instant>,
}
impl Run {
    fn active(&self) -> &Context {
        self.turn.as_ref().unwrap_or(&self.root)
    }
}
#[derive(Default)]
struct Registry {
    runs: HashMap<(String, String), Run>,
    children: HashMap<String, Pending>,
}
static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(Mutex::default);
fn registry() -> MutexGuard<'static, Registry> {
    REGISTRY.lock().unwrap_or_else(|e| e.into_inner())
}

/// A failed submission removes only its own pending relationship.
pub struct Registration {
    key: Option<(String, Instant)>,
}
impl Registration {
    pub fn commit(mut self) {
        self.key = None;
    }
}
impl Drop for Registration {
    fn drop(&mut self) {
        if let Some((id, registered)) = self.key.take() {
            let mut store = registry();
            if store
                .children
                .get(&id)
                .is_some_and(|p| p.registered == registered)
            {
                store.children.remove(&id);
            }
        }
    }
}
impl Context {
    pub fn register_subagent(
        &self,
        child_session: &str,
        agent_id: &str,
        relationship: SubagentRelationship,
    ) -> Registration {
        let Some(parent_session) = self.session_id() else {
            return Registration { key: None };
        };
        register_subagent(
            parent_session,
            Some(self.clone()),
            child_session,
            agent_id,
            relationship,
        )
    }
}

/// Register the business relationship even when the delegating run is unavailable.
pub fn register_subagent(
    parent_session: &str,
    parent: Option<Context>,
    child_session: &str,
    agent_id: &str,
    relationship: SubagentRelationship,
) -> Registration {
    if parent_session.is_empty() || child_session.is_empty() || parent_session == child_session {
        return Registration { key: None };
    }
    let mut store = registry();
    store.children.retain(|_, p| p.registered.elapsed() < TTL);
    if store.children.len() >= LIMIT || store.children.contains_key(child_session) {
        return Registration { key: None };
    }
    let registered = Instant::now();
    store.children.insert(
        child_session.to_owned(),
        Pending {
            parent_session: parent_session.to_owned(),
            parent: parent.filter(|ctx| ctx.session_id() == Some(parent_session)),
            agent_id: agent_id.to_owned(),
            relationship,
            registered,
        },
    );
    Registration {
        key: Some((child_session.to_owned(), registered)),
    }
}
fn ids(session: &str) -> Identity {
    Identity {
        session_id: Some(session.to_owned()),
        ..Default::default()
    }
}

pub fn begin_run(session: &str, run: &str) {
    begin_run_with_parent(session, run, None);
}

pub fn begin_run_with_parent(session: &str, run: &str, incoming: Option<Incoming>) {
    let mut store = registry();
    let key = (session.to_owned(), run.to_owned());
    store.runs.retain(|_, r| match r.finished {
        Some(at) => at.elapsed() < Duration::from_secs(30),
        None => r.active().started.elapsed() < TTL,
    });
    if store.runs.contains_key(&key) || store.runs.len() >= LIMIT {
        return;
    }
    let mut identity = ids(session);
    identity.operation_id = Some(run.to_owned());
    let mut delegation = None;
    let (name, parent, link) = match store
        .children
        .remove(session)
        .filter(|p| p.registered.elapsed() < TTL)
    {
        Some(p) => {
            identity.agent_id = Some(p.agent_id);
            identity.journey_id = p.parent.as_ref().and_then(|ctx| ctx.ids.journey_id.clone());
            let source = p.parent.as_ref().map(Context::identity);
            delegation = Some((p.parent_session, p.relationship));
            match p.relationship {
                SubagentRelationship::Sync => ("agent.subagent.sync", source, None),
                SubagentRelationship::Detached => ("agent.subagent.detached", None, source),
            }
        }
        None => {
            let parent = incoming.and_then(|request| {
                identity.journey_id = request.journey;
                request.parent
            });
            ("agent.run", parent, None)
        }
    };
    let mut root = Context::start("agent-core", name, parent, link, identity);
    root.delegation = delegation;
    let started = root.delegation.is_some().then(|| root.clone());
    store.runs.insert(
        key,
        Run {
            root,
            turn: None,
            finished: None,
        },
    );
    drop(store);
    if let Some(ctx) = started {
        ctx.record("log", name, Some("started"), None, None);
    }
}

pub fn begin_turn(session: &str, run: &str, turn: &str) {
    begin_run(session, run);
    let mut store = registry();
    let Some(state) = store.runs.get_mut(&(session.to_owned(), run.to_owned())) else {
        return;
    };
    if state.finished.is_some() || state.active().ids.turn_id.as_deref() == Some(turn) {
        return;
    }
    let mut ctx = state.root.span("agent.turn");
    ctx.ids.turn_id = Some(turn.to_owned());
    ctx.set_attribute("turn_id", turn.to_owned());
    let previous = state.turn.replace(ctx);
    drop(store);
    if let Some(previous) = previous {
        previous.finish("continued");
    }
}

/// Finish the identified turn at its own decision boundary and retain its context for publication.
pub fn finish_turn(session: &str, run: &str, turn: &str, outcome: &'static str) {
    let context = {
        let store = registry();
        store
            .runs
            .get(&(session.to_owned(), run.to_owned()))
            .filter(|state| state.finished.is_none())
            .and_then(|state| state.turn.as_ref())
            .filter(|context| context.ids.turn_id.as_deref() == Some(turn))
            .cloned()
    };
    if let Some(context) = context {
        context.finish(outcome);
    }
}

pub fn finish_run(session: &str, run: &str, outcome: &'static str) {
    let mut store = registry();
    let Some(state) = store.runs.get_mut(&(session.to_owned(), run.to_owned())) else {
        return;
    };
    if state.finished.is_some() {
        return;
    }
    state.finished = Some(Instant::now());
    let root = state.root.clone();
    let turn = state.turn.clone();
    drop(store);
    if let Some(ctx) = turn {
        ctx.finish(outcome);
    }
    root.finish_with_metric("agent.run.duration_ms", outcome);
}

/// Stable identity for an external projection, including while a turn is active.
pub fn run_root(session: &str, run: &str) -> Option<Context> {
    lookup(session, run, |state| &state.root)
}

pub fn for_run(session: &str, run: &str) -> Option<Context> {
    lookup(session, run, Run::active)
}

fn lookup(session: &str, run: &str, select: fn(&Run) -> &Context) -> Option<Context> {
    let store = registry();
    let state = store.runs.get(&(session.to_owned(), run.to_owned()))?;
    if state
        .finished
        .is_some_and(|at| at.elapsed() >= Duration::from_secs(30))
    {
        return None;
    }
    Some(select(state).clone())
}
/// An ambiguous session must never be attached to a different run.
pub fn current(session: &str) -> Option<Context> {
    let store = registry();
    let mut matches = store.runs.iter().filter(|((id, _), r)| {
        id == session && r.finished.is_none() && r.active().started.elapsed() < TTL
    });
    let (_, state) = matches.next()?;
    matches.next().is_none().then(|| state.active().clone())
}
/// Find an existing execution context for publication without starting a span.
pub fn publication_context(session: Option<&str>, operation: Option<&str>) -> Option<Context> {
    let session = session?;
    match operation {
        Some(run) => for_run(session, run),
        None => current(session),
    }
}

pub fn publication(session: Option<&str>, run: Option<&str>) -> Context {
    if let Some(context) = publication_context(session, run) {
        return context;
    }
    if let Some(id) = session {
        let mut identity = ids(id);
        identity.operation_id = run.map(str::to_owned);
        Context::start(
            "agent-core",
            "core-wire.message.publish",
            None,
            None,
            identity,
        )
    } else {
        Context::root("agent-core", "core-wire.message.publish")
    }
}
