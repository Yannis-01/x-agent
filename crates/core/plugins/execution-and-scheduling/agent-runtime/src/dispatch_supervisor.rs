//! Supervision of durable Turn dispatch and maintenance draining.

use crate::{
    dispatch_work::DispatchWork,
    maintenance::{self, Maintenance, MaintenanceDispatch},
};
use core_contracts::{CancellationToken, SessionId, TurnId};
use futures_util::{StreamExt, stream::FuturesUnordered};
use std::{future::Future, hash::Hash, io, time::Duration};
use tokio::{
    sync::{mpsc, watch},
    time::{MissedTickBehavior, interval, sleep},
};

const MAX_CONCURRENT_TURNS: usize = 4;
const DISCOVERY_INTERVAL: Duration = Duration::from_millis(50);

pub trait DispatchTurn {
    fn session(&self) -> &SessionId;
    fn id(&self) -> &TurnId;
    fn version(&self) -> i64;
    fn running(&self) -> bool;
    fn waiting_approval(&self) -> bool;
}

/// Execution facts reported by an adapter. The supervisor owns retry and retention policy.
pub enum DispatchResult<P> {
    Released,
    WaitingApproval { pending: P, durable: bool },
    Stopping,
    Failed(DispatchFailure),
}

/// Storage and kernel adapters translate their native errors at the execution boundary.
pub enum DispatchFailure {
    Unavailable,
    PinnedRouteUnavailable,
    Terminal,
    ApprovalCheckpoint(io::Error),
    Storage(io::Error),
    Other(io::Error),
}

impl DispatchFailure {
    fn retry(&self, resuming_approval: bool) -> bool {
        match self {
            Self::Unavailable => true,
            Self::PinnedRouteUnavailable | Self::ApprovalCheckpoint(_) | Self::Storage(_) => {
                resuming_approval
            }
            Self::Terminal | Self::Other(_) => false,
        }
    }
}

impl<P> DispatchResult<P> {
    fn into_outcome(self, resuming_approval: bool) -> DispatchOutcome<P> {
        match self {
            Self::Released | Self::Stopping | Self::WaitingApproval { durable: true, .. } => {
                DispatchOutcome::Released
            }
            Self::WaitingApproval {
                pending,
                durable: false,
            } => DispatchOutcome::WaitingApproval(pending),
            Self::Failed(error) => {
                let retry = error.retry(resuming_approval);
                let failure = match error {
                    DispatchFailure::Unavailable
                    | DispatchFailure::PinnedRouteUnavailable
                    | DispatchFailure::Terminal => None,
                    DispatchFailure::ApprovalCheckpoint(error)
                    | DispatchFailure::Storage(error)
                    | DispatchFailure::Other(error) => Some(error),
                };
                DispatchOutcome::Blocked { retry, failure }
            }
        }
    }
}

/// The supervisor’s interpretation of an execution result.
enum DispatchOutcome<P> {
    Released,
    WaitingApproval(P),
    Blocked {
        retry: bool,
        failure: Option<io::Error>,
    },
}

fn complete<T: DispatchTurn, A: Eq + Hash, P>(
    work: &mut DispatchWork<A, P>,
    turn: T,
    approval: Option<A>,
    result: DispatchResult<P>,
) -> Option<io::Error> {
    work.release(turn.session());
    match result.into_outcome(approval.is_some()) {
        DispatchOutcome::Released => None,
        DispatchOutcome::WaitingApproval(pending) => {
            work.keep_approval(turn.id().clone(), pending);
            None
        }
        DispatchOutcome::Blocked { retry, failure } => {
            work.block(turn.id().clone(), turn.version(), approval, retry);
            failure
        }
    }
}

pub trait DispatchBackend: Sync {
    type Turn: DispatchTurn + Send;
    type Approval: Copy + Eq + Hash + Send;
    type Pending: Send;
    type Renewal: Send;

    fn faulted(&self) -> bool;
    /// A busy source returns `Ok(None)` and is polled again on the next tick.
    fn active(&self) -> io::Result<Option<Vec<Self::Turn>>>;
    fn execute(
        &self,
        turn: Self::Turn,
        shutdown: watch::Receiver<bool>,
        cancel: CancellationToken,
        approval: Option<Self::Approval>,
    ) -> impl Future<
        Output = (
            Self::Turn,
            Option<Self::Approval>,
            DispatchResult<Self::Pending>,
        ),
    > + Send;
    fn renew(
        &self,
        renewal: Self::Renewal,
        shutdown: watch::Receiver<bool>,
    ) -> impl Future<Output = ()> + Send;
    fn reject_renewal(&self, renewal: Self::Renewal);
}

pub trait DispatchApprovals<T, A> {
    fn pending(&self) -> bool;
    fn scan(&mut self, turns: &[T]);
    fn disposition(&self, turn: &T) -> Option<A>;
    fn complete(&mut self) -> impl Future<Output = ()> + Send;
    fn drain(&mut self) -> impl Future<Output = ()> + Send;
}

pub async fn supervise<B: DispatchBackend>(
    backend: &B,
    mut approvals: impl DispatchApprovals<B::Turn, B::Approval>,
    control: Option<&MaintenanceDispatch>,
    mut renewal_queue: Option<mpsc::Receiver<B::Renewal>>,
    mut shutdown: watch::Receiver<bool>,
    drain_timeout: Duration,
) -> io::Result<()> {
    let mut jobs = FuturesUnordered::new();
    let mut work = DispatchWork::default();
    let mut renewals = FuturesUnordered::new();
    let mut maintenance = Maintenance::attach(control)?;
    let mut ticks = interval(DISCOVERY_INTERVAL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut drain_failure = None;

    while !*shutdown.borrow() && !backend.faulted() {
        maintenance.finish_if_idle(jobs.is_empty() && renewals.is_empty() && !approvals.pending());
        let serving = maintenance.serving();
        let maintenance_deadline = maintenance.deadline();
        tokio::select! {
            biased;
            signal = shutdown.changed() => {
                if signal.is_err() || *shutdown.borrow() {
                    break;
                }
            }
            command = maintenance.command() => {
                maintenance.apply(command, drain_timeout);
            }
            () = maintenance::wait_deadline(maintenance_deadline) => {
                work.cancel_running();
                maintenance.timed_out();
            }
            Some((turn, approval, outcome)) = jobs.next() => {
                if let Some(error) = complete(&mut work, turn, approval, outcome) {
                    maintenance.record_failure(error);
                }
            }
            Some(queued) = receive_renewal(&mut renewal_queue), if renewals.is_empty() => {
                if serving {
                    renewals.push(backend.renew(queued, maintenance.signal(&shutdown)));
                } else {
                    // 维护前已接收但尚未派发的续期没有写入，立即结束原请求。
                    backend.reject_renewal(queued);
                }
            }
            Some(()) = renewals.next() => {}
            () = approvals.complete() => {}
            _ = ticks.tick(), if serving => {
                // 接纳事务占用应用锁时等待下一次扫描，避免延误已有模型的取消与时限。
                let mut active = match backend.active() {
                    Ok(Some(active)) => active,
                    Ok(None) => continue,
                    Err(error) => {
                        drain_failure = Some(error);
                        break;
                    }
                };
                active.sort_unstable_by(|left, right| left.session().cmp(right.session()));
                work.retain_current(active.iter().map(|turn| (turn.id(), turn.version(), turn.waiting_approval())));
                approvals.scan(&active);
                for turn in active {
                    if jobs.len() == MAX_CONCURRENT_TURNS || backend.faulted() {
                        break;
                    }
                    let approval = approvals.disposition(&turn);
                    if let Some(cancel) = work.reserve(turn.session(), turn.id(), turn.version(), turn.running(), approval) {
                        jobs.push(backend.execute(turn, maintenance.signal(&shutdown), cancel, approval));
                    }
                }
            }
        }
    }
    maintenance.close_fence();
    drop(renewal_queue);
    let deadline = sleep(drain_timeout);
    tokio::pin!(deadline);
    let mut cancellation_sent = false;
    while !jobs.is_empty() || !renewals.is_empty() {
        tokio::select! {
            _ = &mut deadline, if !cancellation_sent => {
                // 排空到期后取消当前 Provider 调用，再等待 Suspended 原子提交。
                work.cancel_running();
                cancellation_sent = true;
            }
            Some((turn, approval, outcome)) = jobs.next() => {
                if let Some(error) = complete(&mut work, turn, approval, outcome)
                    && !backend.faulted()
                {
                    drain_failure.get_or_insert(error);
                }
            }
            Some(()) = renewals.next() => {}
        }
    }
    approvals.drain().await;
    drain_failure.map_or(Ok(()), Err)
}

async fn receive_renewal<T>(queue: &mut Option<mpsc::Receiver<T>>) -> Option<T> {
    match queue {
        Some(queue) => queue.recv().await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
#[path = "../tests/unit/dispatch_supervisor.rs"]
mod tests;
