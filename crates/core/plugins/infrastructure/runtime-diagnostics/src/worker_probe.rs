//! Deadline and result policy for active worker health probes.

use crate::health::{CheckSource, CheckStatus};
use std::{future::Future, time::Duration};
use tokio::time::{Instant, timeout_at};

/// Health outcomes reported by the host's worker RPC adapter.
pub enum ProbeOutcome {
    Healthy,
    Degraded,
    TimedOut,
    Unavailable,
}

/// Acquires the host's read permit and keeps it through result classification.
/// Permit acquisition and the RPC share one deadline. `available` is checked
/// before and after acquisition and again when the RPC completes or times out.
pub async fn run<P, F>(
    budget: Duration,
    available: impl Fn() -> bool,
    acquire_permit: impl FnOnce() -> Option<P> + Send + 'static,
    probe: impl FnOnce(Duration) -> F,
) -> (CheckSource, CheckStatus)
where
    P: Send + 'static,
    F: Future<Output = ProbeOutcome>,
{
    if !available() {
        return (CheckSource::Observation, CheckStatus::Unavailable);
    }
    if budget.is_zero() {
        return (CheckSource::Observation, CheckStatus::TimedOut);
    }
    let deadline = Instant::now() + budget;
    let permit = match timeout_at(deadline, tokio::task::spawn_blocking(acquire_permit)).await {
        Ok(Ok(Some(permit))) => permit,
        Ok(_) => return (CheckSource::Observation, CheckStatus::Unavailable),
        Err(_) => return (CheckSource::Observation, CheckStatus::TimedOut),
    };
    if !available() {
        return (CheckSource::Observation, CheckStatus::Unavailable);
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return (CheckSource::Observation, CheckStatus::TimedOut);
    }
    let reply = timeout_at(deadline, probe(remaining)).await;
    let status = match reply {
        _ if !available() => CheckStatus::Unavailable,
        Ok(ProbeOutcome::Healthy) => CheckStatus::Healthy,
        Ok(ProbeOutcome::Degraded) => CheckStatus::Degraded,
        Err(_) | Ok(ProbeOutcome::TimedOut) => CheckStatus::TimedOut,
        Ok(ProbeOutcome::Unavailable) => CheckStatus::Unavailable,
    };
    drop(permit);
    (CheckSource::Probe, status)
}

/// Stop awaiting an active probe as soon as the selected Worker retires.
/// An already running blocking permit acquisition retains its own lease until it returns.
pub async fn until_retired(
    retired: impl Future<Output = ()>,
    probe: impl Future<Output = (CheckSource, CheckStatus)>,
) -> (CheckSource, CheckStatus) {
    use futures_util::future::{Either, select};
    match select(std::pin::pin!(retired), std::pin::pin!(probe)).await {
        Either::Left(_) => (CheckSource::Observation, CheckStatus::Unavailable),
        Either::Right((result, _)) => result,
    }
}
