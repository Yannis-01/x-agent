//! Bounded in-memory login attempts and per-attempt polling admission.

use super::store::random_bytes;
use identity_and_credentials_contracts::platform_login::{
    AttemptId, LoginCaller, LoginError, LoginInteraction, LoginProgress, LoginScope, LoginSecret,
    LoginTerminal,
};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::time::Instant;

const MAX_ATTEMPTS: usize = 128;
const ATTEMPT_LIFETIME: Duration = Duration::from_secs(300);
const MIN_POLL_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Clone)]
pub(super) struct AttemptBinding {
    pub scope: LoginScope,
    pub owner: LoginCaller,
    pub generation: u64,
    pub epoch: u64,
    pub login_version: u64,
}

#[derive(Default)]
pub(super) struct Attempts(BTreeMap<AttemptId, Attempt>);

pub(super) struct Attempt {
    pub binding: AttemptBinding,
    deadline: Instant,
    phase: Phase,
}

enum Phase {
    Starting(Weak<()>),
    Waiting(Waiting),
    Complete(LoginProgress),
}

struct Waiting {
    remote: LoginSecret,
    interaction: LoginInteraction,
    next_poll: Instant,
    checking: Arc<AtomicBool>,
}

pub(super) enum PollClaim {
    Local(LoginProgress),
    Remote(RemotePoll),
}

pub(super) struct RemotePoll {
    checking: Arc<AtomicBool>,
    pub remote: LoginSecret,
}

impl Drop for RemotePoll {
    fn drop(&mut self) {
        self.checking.store(false, Ordering::Release);
    }
}

impl Attempts {
    pub fn start(&mut self, binding: AttemptBinding) -> Result<(AttemptId, Arc<()>), LoginError> {
        let now = Instant::now();
        self.0
            .retain(|_, attempt| now < attempt.deadline && !attempt.abandoned());
        self.cancel_scope(&binding.scope);
        if self.0.len() >= MAX_ATTEMPTS
            && let Some(id) = self.0.iter().find_map(|(id, attempt)| match attempt.phase {
                Phase::Complete(_) => Some(*id),
                _ => None,
            })
        {
            self.0.remove(&id);
        }
        if self.0.len() >= MAX_ATTEMPTS {
            return Err(LoginError::ProviderUnavailable);
        }
        let id = AttemptId::from_bytes(random_bytes()?);
        let deadline = now
            .checked_add(ATTEMPT_LIFETIME)
            .ok_or(LoginError::Storage)?;
        match self.0.entry(id) {
            std::collections::btree_map::Entry::Vacant(entry) => {
                // The caller owns this marker until it has received the result.
                // A failed or dropped begin has no public ID and needs no slot.
                let owner = Arc::new(());
                entry.insert(Attempt {
                    binding,
                    deadline,
                    phase: Phase::Starting(Arc::downgrade(&owner)),
                });
                Ok((id, owner))
            }
            std::collections::btree_map::Entry::Occupied(_) => Err(LoginError::Storage),
        }
    }

    pub fn lookup_for_caller(
        &mut self,
        owner: &LoginCaller,
        scope: &LoginScope,
        id: &AttemptId,
    ) -> Result<&mut Attempt, LoginError> {
        let attempt = self.0.get_mut(id).ok_or(LoginError::AttemptUnavailable)?;
        if &attempt.binding.scope != scope || &attempt.binding.owner != owner {
            return Err(LoginError::AttemptUnavailable);
        }
        if Instant::now() >= attempt.deadline {
            attempt.stop(LoginTerminal::Expired);
        }
        Ok(attempt)
    }

    pub fn live(&mut self, id: &AttemptId) -> Result<&mut Attempt, LoginError> {
        let attempt = self.0.get_mut(id).ok_or(LoginError::StaleResult)?;
        if !attempt.is_live() {
            attempt.stop(LoginTerminal::Expired);
            return Err(LoginError::StaleResult);
        }
        Ok(attempt)
    }

    pub fn cancel_scope(&mut self, scope: &LoginScope) {
        for attempt in self.0.values_mut() {
            if &attempt.binding.scope == scope {
                attempt.stop(LoginTerminal::Cancelled);
            }
        }
    }

    pub fn has_live_attempt(&self, scope: &LoginScope) -> bool {
        self.0
            .values()
            .any(|attempt| &attempt.binding.scope == scope && attempt.is_live())
    }

    pub fn retire_through(&mut self, generation: u64) {
        for attempt in self.0.values_mut() {
            if attempt.binding.generation <= generation {
                attempt.stop(LoginTerminal::Cancelled);
            }
        }
    }
}

impl Attempt {
    fn abandoned(&self) -> bool {
        matches!(&self.phase, Phase::Starting(owner) if owner.strong_count() == 0)
    }

    fn is_live(&self) -> bool {
        Instant::now() < self.deadline
            && !self.abandoned()
            && !matches!(self.phase, Phase::Complete(_))
    }

    pub fn waiting(
        &mut self,
        id: AttemptId,
        remote: LoginSecret,
        interaction: LoginInteraction,
    ) -> Result<LoginProgress, LoginError> {
        validate_interaction(&interaction)?;
        let now = Instant::now();
        let expiry = now
            .checked_add(interaction.expires_in.min(ATTEMPT_LIFETIME))
            .ok_or(LoginError::InvalidInput)?;
        self.deadline = self.deadline.min(expiry);
        let mut waiting = Waiting {
            remote,
            interaction,
            next_poll: now,
            checking: Arc::new(AtomicBool::new(false)),
        };
        waiting.apply_interval(waiting.interaction.poll_interval, self.deadline)?;
        let progress = waiting.progress(now, self.deadline, id);
        self.phase = Phase::Waiting(waiting);
        Ok(progress)
    }

    pub fn poll(&mut self, id: AttemptId) -> Result<PollClaim, LoginError> {
        match &mut self.phase {
            Phase::Starting(_) => Err(LoginError::AttemptUnavailable),
            Phase::Waiting(waiting) => {
                let now = Instant::now();
                if now < waiting.next_poll || waiting.checking.load(Ordering::Acquire) {
                    return Ok(PollClaim::Local(waiting.progress(now, self.deadline, id)));
                }
                waiting.apply_interval(waiting.interaction.poll_interval, self.deadline)?;
                waiting.checking.store(true, Ordering::Release);
                Ok(PollClaim::Remote(RemotePoll {
                    checking: waiting.checking.clone(),
                    remote: waiting.remote.clone(),
                }))
            }
            Phase::Complete(progress) => Ok(PollClaim::Local(progress.clone())),
        }
    }

    pub fn waiting_again(
        &mut self,
        id: AttemptId,
        interval: Duration,
    ) -> Result<LoginProgress, LoginError> {
        let Phase::Waiting(waiting) = &mut self.phase else {
            return Err(LoginError::StaleResult);
        };
        waiting.apply_interval(interval, self.deadline)?;
        Ok(waiting.progress(Instant::now(), self.deadline, id))
    }

    pub fn complete(&mut self, progress: LoginProgress) {
        self.phase = Phase::Complete(progress);
    }

    pub fn cancel(&mut self) -> Result<(LoginProgress, Option<LoginSecret>), LoginError> {
        let remote = match &self.phase {
            Phase::Waiting(waiting) => Some(waiting.remote.clone()),
            Phase::Complete(progress) => return Ok((progress.clone(), None)),
            Phase::Starting(_) => None,
        };
        let progress = LoginProgress::Terminal(LoginTerminal::Cancelled);
        self.complete(progress.clone());
        Ok((progress, remote))
    }

    fn stop(&mut self, terminal: LoginTerminal) {
        if !matches!(self.phase, Phase::Complete(_)) {
            self.complete(LoginProgress::Terminal(terminal));
        }
    }
}

impl Waiting {
    fn apply_interval(&mut self, interval: Duration, deadline: Instant) -> Result<(), LoginError> {
        let interval = interval.clamp(MIN_POLL_INTERVAL, ATTEMPT_LIFETIME);
        let next = Instant::now()
            .checked_add(interval)
            .ok_or(LoginError::InvalidInput)?;
        self.next_poll = next.min(deadline);
        self.interaction.poll_interval = interval;
        Ok(())
    }

    fn progress(&self, now: Instant, deadline: Instant, id: AttemptId) -> LoginProgress {
        let mut interaction = self.interaction.clone();
        interaction.expires_in = deadline.saturating_duration_since(now);
        interaction.poll_interval = self
            .next_poll
            .saturating_duration_since(now)
            .max(Duration::from_millis(250))
            .min(interaction.expires_in);
        LoginProgress::AwaitingUser {
            attempt_id: id,
            interaction,
        }
    }
}

fn validate_interaction(interaction: &LoginInteraction) -> Result<(), LoginError> {
    if interaction.verification_url.len() > 2_048
        || interaction.verification_url.chars().any(char::is_control)
        || interaction.expires_in.is_zero()
        || interaction
            .user_code
            .as_ref()
            .is_some_and(|code| code.len() > 64 || code.chars().any(char::is_control))
    {
        return Err(LoginError::InvalidInput);
    }
    let url =
        url::Url::parse(&interaction.verification_url).map_err(|_| LoginError::InvalidInput)?;
    if url.scheme() != "https"
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(LoginError::InvalidInput);
    }
    Ok(())
}

#[cfg(test)]
#[path = "../../tests/unit/platform_login/attempts.rs"]
mod tests;
