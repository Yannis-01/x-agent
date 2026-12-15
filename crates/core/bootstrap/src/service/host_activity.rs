//! 共享宿主的空闲退出。持有连接租约直到响应流或升级后的套接字关闭。
use super::access::LocalAccess;
use crate::ServerState;
use agent_coordination_contracts::AgentCoordinationService;
use agent_runtime_activity::DetachedWrites;
use agent_runtime_contracts::execution_and_scheduling::{LoopStatus, VisibilityStatus};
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

type RotateCredential = dyn Fn(&str) -> std::io::Result<()> + Send + Sync;

/// The identity and its rotation callback are installed together before serving.
#[derive(Clone)]
pub(crate) struct ResidentDevice {
    pub(crate) device_id: Arc<str>,
    pub(super) logout: Arc<RotateCredential>,
}

/// One boot owns its progress cache and recovery journal across plugin reloads.
/// Clones share activity counters and handles, never a cached plugin generation.
#[derive(Clone, Default)]
pub(crate) struct HostLifecycle {
    pub(super) boot_id: String,
    pub(super) live_progress: super::live_progress::LiveProgress,
    pub(super) execution_recovery: Option<super::execution_recovery::Journal>,
    pub(super) job_activity: codeagent_plugin_task_jobs::plugin::jobs::JobActivity,
    pub(super) handoff: Option<PathBuf>,
    pub(crate) host_config: Option<PathBuf>,
    pub(crate) resident: Option<ResidentDevice>,
}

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

fn live_ticket(path: Option<&std::path::Path>) -> Option<[u8; 32]> {
    use std::io::Read;
    let path = path?;
    if !path
        .symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() == 32)
    {
        return None;
    }
    let mut file = File::open(path).ok()?;
    if !matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock)) {
        return None;
    }
    let mut ticket = [0; 32];
    file.read_exact(&mut ticket).ok()?;
    Some(ticket)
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

/// During drain only the owner of an existing operation may settle it. A
/// settlement is still a writer and must release its lease before turnover.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AdmissionKind {
    Read,
    NewWrite,
    Settlement,
}

/// Plugin routes run inside the HTTP fallback, after host admission. Both
/// draining and work-item checks must identify the same registered operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Settlement {
    Permission,
    Question,
    Task,
    Abort,
}

pub(in crate::service) fn route_parameter<'a>(template: &str, path: &'a str) -> Option<&'a str> {
    let (prefix, rest) = template.split_once('{')?;
    let (_, suffix) = rest.split_once('}')?;
    let id = path.strip_prefix(prefix)?.strip_suffix(suffix)?;
    (!id.is_empty() && !id.contains('/')).then_some(id)
}

impl Settlement {
    pub(crate) fn resolve(path: &str) -> Option<(Self, &str)> {
        if let Some(id) = route_parameter(codeagent_plugin_session_controller::ABORT_PATH, path) {
            return Some((Self::Abort, id));
        }
        let groups = [
            (
                Self::Permission,
                codeagent_plugin_permission_approval::HTTP_ROUTES,
            ),
            (Self::Question, codeagent_plugin_tool_ask_user::HTTP_ROUTES),
            (Self::Task, codeagent_plugin_task_jobs::HTTP_ROUTES),
        ];
        for (kind, routes) in groups {
            for route in routes {
                if route.method != axum::http::Method::POST {
                    continue;
                }
                let action = route.path.rsplit('/').next()?;
                if matches!(
                    (kind, action),
                    (Self::Permission, "reply")
                        | (Self::Question, "reply" | "reject")
                        | (Self::Task, "cancel")
                ) && let Some(id) = route_parameter(route.path, path)
                {
                    return Some((kind, id));
                }
            }
        }
        None
    }
}

impl AdmissionKind {
    pub(super) fn mutation(method: &axum::http::Method, path: &str) -> Self {
        if method == axum::http::Method::POST && Settlement::resolve(path).is_some() {
            Self::Settlement
        } else {
            Self::NewWrite
        }
    }
}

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
        self.enter_request(AdmissionKind::Read, None)
    }

    #[cfg(test)]
    fn enter_http(&self, write: bool) -> Option<Arc<Lease>> {
        self.enter_request(
            if write {
                AdmissionKind::NewWrite
            } else {
                AdmissionKind::Read
            },
            None,
        )
    }

    pub(super) fn enter_request(
        &self,
        kind: AdmissionKind,
        handoff: Option<&std::path::Path>,
    ) -> Option<Arc<Lease>> {
        let mut gate = self.0.lock().ok()?;
        let write = kind != AdmissionKind::Read;
        // A launcher can withdraw its handoff between monitor ticks. Recheck
        // ownership under the commit lock before rejecting the next writer.
        if write && gate.draining && !gate.closed && handoff.is_some() && !live_handoff(handoff) {
            gate.draining = false;
        }
        if gate.closed || (kind == AdmissionKind::NewWrite && gate.draining) {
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
    #[serde(skip)]
    running_sessions: Vec<String>,
    waiting_for_action: usize,
    running_members: u64,
    live_jobs: usize,
    pending_writes: usize,
}

impl Counts {
    fn include_agent(&mut self, state: &VisibilityStatus, loop_status: &LoopStatus, session: &str) {
        match state {
            VisibilityStatus::Busy => {
                self.active_agents += 1;
                if *loop_status == LoopStatus::Running {
                    self.running_sessions.push(session.to_owned());
                }
            }
            VisibilityStatus::RequiresAction => {
                self.waiting_for_action += 1;
                if *loop_status == LoopStatus::Running {
                    self.running_sessions.push(session.to_owned());
                }
            }
            VisibilityStatus::Idle => {}
        }
    }

    fn include_teams(
        &mut self,
        teams: &[agent_coordination_contracts::team::TeamSummary],
    ) -> Option<()> {
        // 收到关闭请求之后，成员仍可能在执行或写入。只排除已经空闲的成员。
        self.running_members = teams.iter().try_fold(0u64, |total, team| {
            let occupied = team.member_count.checked_sub(team.idle_count)?;
            if occupied < team.running_count {
                return None;
            }
            total.checked_add(u64::from(occupied))
        })?;
        Some(())
    }

    fn idle(&self) -> bool {
        self.active_agents == 0 && self.waiting_for_action == 0 && self.handoff_candidate()
    }

    fn handoff_candidate(&self) -> bool {
        self.active_turns == 0
            && self.queued_turns == 0
            // The journal must account for every waiting session at commit.
            && self.active_agents + self.waiting_for_action == self.running_sessions.len()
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
        if self.state.task_jobs().is_some() {
            counts.live_jobs = self.state.host.job_activity.live_count()?;
        }
        if let Some(runtime) = self.state.agent_runtime() {
            for agent in runtime.api.list().ok()? {
                counts.include_agent(
                    &agent.agent_state.status,
                    &agent.agent_state.loop_status,
                    agent.identity.session_id.as_str(),
                );
            }
        }
        Some(counts)
    }

    pub(super) async fn sample(&self) -> Option<Counts> {
        let mut counts = self.sample_memory()?;
        if let Some(teams) = self.teams.as_ref() {
            let summary = teams.team.list_teams(None).await.ok()?;
            counts.include_teams(&summary)?;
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

    async fn release_dialogs(&self, dialogs: Vec<(String, String)>) {
        use codeagent_plugin_permission_approval::contracts::permission_approval::{
            CancelAsk, ManagePermissionApproval,
        };
        use codeagent_plugin_permission_approval::contracts::services::permission_approval::PermissionApprovalService as ApprovalService;
        async fn release(service: &ApprovalService, dialogs: Vec<(String, String)>) {
            for (session, request_id) in dialogs {
                let Ok(view) = service.get_permission_ask(request_id.clone()).await else {
                    continue;
                };
                if view.scope.session.as_ref() != Some(&session) {
                    continue;
                }
                let _ = service
                    .cancel_permission_ask(CancelAsk {
                        request_id,
                        command_id: "host-handoff".into(),
                    })
                    .await;
            }
        }
        if let Some(context) = self.state.lifecycle_context() {
            if let Ok(lease) = context.get::<ApprovalService>() {
                let _ = lease
                    .call_async(move |service, _| async move { release(&service, dialogs).await })
                    .await;
            }
        }
    }

    pub(super) async fn wait(self) {
        let gate = &self.access.gate;
        let mut idle = None;
        let handoff = self.state.host.handoff.as_deref();
        let journal = self.state.host.execution_recovery.as_ref();
        let mut deadline = None;
        let mut previous_ticket = None;
        loop {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let ticket = live_ticket(handoff);
            let requested = ticket.is_some();
            if !requested {
                deadline = None;
            } else if ticket != previous_ticket {
                deadline = self
                    .config
                    .parent()
                    .and_then(|dir| drain_timeout(dir).ok())
                    .map(|duration| Instant::now() + duration);
            }
            previous_ticket = ticket;
            let active = deadline.is_some_and(|end| end > Instant::now());
            let drained = gate.prepare_handoff(active);
            if let Some(journal) = journal {
                // Settling a pending approval may keep a response open. It
                // delays commit, but never un-parks a previous checkpoint.
                journal.request_handoff(deadline);
            }
            if let Some(ticket) = ticket {
                idle = None;
                if drained
                    && !self.access.is_maintenance()
                    && self.sample().await.is_some_and(|s| s.handoff_candidate())
                    && gate.commit_handoff(|| {
                        let Some(counts) = self.sample_memory().filter(Counts::handoff_candidate)
                        else {
                            return false;
                        };
                        let live = || {
                            live_ticket(handoff) == Some(ticket)
                                && deadline.is_some_and(|end| end > Instant::now())
                        };
                        match journal {
                            Some(journal) => {
                                journal.commit_handoff(&counts.running_sessions, &ticket, live)
                            }
                            None => counts.idle() && live(),
                        }
                    })
                {
                    if let Some(dialogs) = journal.and_then(|j| j.committed_dialogs(&ticket).ok())
                        && !dialogs.is_empty()
                    {
                        // The old authorization must close while both plugins
                        // are still serving. Shutdown remains the bounded fallback.
                        let _ = tokio::time::timeout(
                            Duration::from_secs(2),
                            self.release_dialogs(dialogs),
                        )
                        .await;
                    }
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
