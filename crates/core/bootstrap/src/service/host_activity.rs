//! 共享宿主的空闲退出。持有连接租约直到响应流或升级后的套接字关闭。
use super::access::LocalAccess;
use crate::ServerState;
use agent_coordination_contracts::AgentCoordinationService;
use agent_runtime_activity::DetachedWrites;
use agent_runtime_contracts::execution_and_scheduling::VisibilityStatus;
use axum::body::HttpBody;
use axum::{body::Body, response::Response};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::Instant;

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(default)]
struct Policy {
    idle_exit_enabled: bool,
    idle_grace_seconds: u64,
    drain_seconds: u64,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            idle_exit_enabled: false,
            idle_grace_seconds: 900,
            drain_seconds: 60,
        }
    }
}

#[derive(Default, Deserialize)]
struct Config {
    #[serde(default)]
    host: Policy,
}

impl Policy {
    fn grace(self) -> Option<Duration> {
        (self.idle_exit_enabled && self.idle_grace_seconds <= 86_400)
            .then(|| Duration::from_secs(self.idle_grace_seconds))
    }
}

pub(crate) fn drain_timeout(dir: &std::path::Path) -> std::io::Result<Duration> {
    use std::io;
    let policy = match std::fs::read(dir.join("host.json")) {
        Ok(bytes) => serde_json::from_slice::<Config>(&bytes)?.host,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Policy::default(),
        Err(error) => return Err(error),
    };
    if !(1..=300).contains(&policy.drain_seconds) || policy.idle_grace_seconds > 86_400 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid shared host time budget",
        ));
    }
    Ok(Duration::from_secs(policy.drain_seconds))
}

fn live_handoff(path: Option<&std::path::Path>) -> bool {
    let Some(path) = path else { return false };
    if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return false;
    }
    File::open(path).is_ok_and(|f| matches!(f.try_lock(), Err(std::fs::TryLockError::WouldBlock)))
}

#[derive(Default)]
struct Admission {
    draining: bool,
    writes: usize,
    connections: usize,
    generation: u64,
    closed: bool,
}

#[derive(Default, Clone)]
pub(crate) struct Gate(Arc<Mutex<Admission>>);

pub(crate) struct Lease(Gate, bool);

impl Drop for Lease {
    fn drop(&mut self) {
        let mut gate = self.0.0.lock().unwrap_or_else(|err| err.into_inner());
        gate.connections -= 1;
        gate.writes -= usize::from(self.1);
    }
}

struct LeasedBody {
    inner: Body,
    _lease: Arc<Lease>,
}

impl HttpBody for LeasedBody {
    type Data = <Body as HttpBody>::Data;
    type Error = <Body as HttpBody>::Error;

    fn poll_frame(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<hyper::body::Frame<Self::Data>, Self::Error>>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> hyper::body::SizeHint {
        self.inner.size_hint()
    }
}

impl Lease {
    pub(super) fn hold(self: Arc<Self>, response: Response) -> Response {
        response.map(|inner| {
            Body::new(LeasedBody {
                inner,
                _lease: self,
            })
        })
    }
}

impl Gate {
    pub(crate) fn enter(&self) -> Option<Arc<Lease>> {
        self.enter_http(false)
    }

    pub(super) fn enter_http(&self, write: bool) -> Option<Arc<Lease>> {
        let mut gate = self.0.lock().ok()?;
        if gate.closed || (write && gate.draining) {
            return None;
        }
        gate.generation = gate.generation.checked_add(1)?;
        gate.connections += 1;
        gate.writes += usize::from(write);
        Some(Arc::new(Lease(self.clone(), write)))
    }

    pub(super) fn draining(&self) -> bool {
        self.0.lock().map_or(true, |g| g.draining)
    }

    fn prepare_handoff(&self, active: bool) -> bool {
        let Ok(mut gate) = self.0.lock() else {
            return false;
        };
        gate.draining = active;
        active && !gate.closed && gate.writes == 0
    }

    fn commit_handoff(&self, ready: impl FnOnce() -> bool) -> bool {
        let Ok(mut gate) = self.0.lock() else {
            return false;
        };
        if !gate.draining || gate.closed || gate.writes != 0 || !ready() {
            return false;
        }
        gate.closed = true;
        true
    }

    fn candidate(&self) -> Option<u64> {
        let gate = self.0.lock().ok()?;
        (!gate.closed && gate.connections == 0 && gate.generation != 0).then_some(gate.generation)
    }

    // 采样期间进来又离开的请求也会改变代次。
    fn close_if_idle(&self, generation: u64, quiet: impl FnOnce() -> bool) -> bool {
        let Ok(mut gate) = self.0.lock() else {
            return false;
        };
        if gate.closed || gate.connections != 0 || gate.generation != generation || !quiet() {
            return false;
        }
        gate.closed = true;
        true
    }
}

#[derive(Serialize, Default)]
pub(super) struct Counts {
    active_turns: u64,
    queued_turns: u64,
    active_agents: usize,
    waiting_for_action: usize,
    running_members: u64,
    live_jobs: usize,
    pending_writes: usize,
}

impl Counts {
    fn idle(&self) -> bool {
        self.active_turns == 0
            && self.queued_turns == 0
            && self.active_agents == 0
            && self.waiting_for_action == 0
            && self.running_members == 0
            && self.live_jobs == 0
            && self.pending_writes == 0
    }
}

#[derive(Clone)]
pub(super) struct Monitor {
    pub state: ServerState,
    pub teams: Option<Arc<AgentCoordinationService>>,
    pub background: DetachedWrites,
    pub access: LocalAccess,
    pub lock: Arc<File>,
    pub config: PathBuf,
}

impl Monitor {
    fn sample_memory(&self) -> Option<Counts> {
        let mut counts = Counts {
            pending_writes: self.background.in_flight() + self.access.pending_writes(),
            ..Default::default()
        };
        if self.state.task_jobs.is_some() {
            counts.live_jobs = self.state.job_activity.live_count()?;
        }
        if let Some(runtime) = self.state.agent_runtime() {
            for agent in runtime.api.list().ok()? {
                match agent.agent_state.status {
                    VisibilityStatus::Busy => counts.active_agents += 1,
                    VisibilityStatus::RequiresAction => counts.waiting_for_action += 1,
                    VisibilityStatus::Idle => {}
                }
            }
        }
        Some(counts)
    }

    pub(super) async fn sample(&self) -> Option<Counts> {
        let mut counts = self.sample_memory()?;
        if let Some(teams) = self.teams.as_ref() {
            let summary = teams.team.list_teams(None).await.ok()?;
            counts.running_members = summary
                .iter()
                .map(|team| u64::from(team.running_count))
                .sum();
        }
        if let Some(store) = self.state.storage.clone() {
            let lease = self.lock.clone();
            let queue = tokio::task::spawn_blocking(move || {
                let _lease = lease;
                store.status_observation(true).ok()?.activity
            })
            .await
            .ok()??;
            counts.active_turns = queue.active_turns;
            counts.queued_turns = queue.queued_turns;
        }
        Some(counts)
    }

    async fn grace(&self) -> Option<Duration> {
        let bytes = tokio::fs::read(&self.config).await.ok()?;
        serde_json::from_slice::<Config>(&bytes).ok()?.host.grace()
    }

    pub(super) async fn wait(self) {
        let gate = &self.access.gate;
        let mut idle = None;
        let handoff = self.state.handoff.as_deref();
        loop {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let requested = live_handoff(handoff);
            let drained = gate.prepare_handoff(requested);
            if requested {
                idle = None;
                if drained
                    && !self.access.is_maintenance()
                    && self.sample().await.is_some_and(|s| s.idle())
                    && gate.commit_handoff(|| {
                        live_handoff(handoff) && self.sample_memory().is_some_and(|s| s.idle())
                    })
                {
                    return;
                }
                continue;
            }
            let Some(generation) = gate.candidate() else {
                idle = None;
                continue;
            };
            let Some(grace) = self.grace().await else {
                idle = None;
                continue;
            };
            if self.access.is_maintenance() || !self.sample().await.is_some_and(|s| s.idle()) {
                idle = None;
                continue;
            }
            let now = Instant::now();
            let (_, _, since) = *idle.get_or_insert((generation, grace, now));
            if idle != Some((generation, grace, since)) {
                idle = Some((generation, grace, now));
                continue;
            }
            if now.duration_since(since) < grace {
                continue;
            }
            if self.grace().await == Some(grace)
                && self.sample().await.is_some_and(|s| s.idle())
                && gate.close_if_idle(generation, || {
                    !self.access.is_maintenance() && self.sample_memory().is_some_and(|s| s.idle())
                })
            {
                return;
            }
            idle = None;
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/service/host_activity.rs"]
mod tests;
