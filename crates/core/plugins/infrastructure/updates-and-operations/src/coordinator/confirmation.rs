//! 短期确认只绑定一个动作、原请求和原修订，持久库只保存令牌摘要。

use super::{Action, Command, Failure};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;

const TTL: Duration = Duration::from_secs(60);
const MAX_PENDING: usize = 32;

#[derive(Default)]
pub(crate) struct Confirmations(Mutex<HashMap<String, Candidate>>);

struct Candidate {
    action: Action,
    request_id: String,
    revision: u64,
    token: String,
    digest: String,
    expires_at: Instant,
}

impl Candidate {
    fn permits(&self, action: Action, command: &Command) -> bool {
        self.action == action
            && self.request_id == command.request_id
            && self.revision == command.expected_revision
    }
}

impl Confirmations {
    pub(crate) async fn retire(&self, activity: &agent_runtime_activity::DetachedWrites) {
        activity.pause();
        activity.wait_for_idle().await;
        self.clear();
    }

    pub(crate) fn prepare(
        &self,
        action: Action,
        command: &Command,
    ) -> Result<(String, u64), Failure> {
        let mut pending = self.0.lock().map_err(|_| Failure::Unavailable)?;
        let now = Instant::now();
        pending.retain(|_, entry| now < entry.expires_at);
        if let Some(entry) = pending.get(&command.idempotency_key) {
            return if entry.permits(action, command) {
                Ok((
                    entry.token.clone(),
                    entry.expires_at.duration_since(now).as_secs().max(1),
                ))
            } else {
                Err(Failure::Conflict)
            };
        }
        if pending.len() >= MAX_PENDING {
            return Err(Failure::Unavailable);
        }
        let mut random = [0; 32];
        getrandom::fill(&mut random).map_err(|_| Failure::Unavailable)?;
        let token = hex::encode(random);
        let digest = hex::encode(Sha256::digest(token.as_bytes()));
        pending.insert(
            command.idempotency_key.clone(),
            Candidate {
                action,
                request_id: command.request_id.clone(),
                revision: command.expected_revision,
                token: token.clone(),
                digest,
                expires_at: now + TTL,
            },
        );
        Ok((token, TTL.as_secs()))
    }

    pub(crate) fn verify(
        &self,
        action: Action,
        command: &Command,
        digest: &str,
    ) -> Result<(), Failure> {
        let pending = self.0.lock().map_err(|_| Failure::Unavailable)?;
        if pending.get(&command.idempotency_key).is_some_and(|entry| {
            Instant::now() < entry.expires_at
                && entry.permits(action, command)
                && bool::from(entry.digest.as_bytes().ct_eq(digest.as_bytes()))
        }) {
            Ok(())
        } else {
            Err(Failure::Conflict)
        }
    }

    pub(crate) fn remove(&self, key: &str) {
        if let Ok(mut pending) = self.0.lock() {
            pending.remove(key);
        }
    }

    pub(crate) fn clear(&self) {
        if let Ok(mut pending) = self.0.lock() {
            pending.clear();
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/coordinator/confirmation/tests.rs"]
mod tests;
