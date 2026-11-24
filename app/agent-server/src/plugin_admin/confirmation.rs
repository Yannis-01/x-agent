//! 短期确认绑定完整命令，持久授权和结果由 SQLite 审计路径保管。

use super::{Command, Failure, MaintenanceWrite};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

const TTL: Duration = Duration::from_secs(60);
const MAX_ENTRIES: usize = 32;

#[derive(Clone, Default)]
pub(super) struct Confirmations(Arc<Mutex<HashMap<String, Entry>>>);

struct Entry {
    command: Command,
    // 维护代次约束临时令牌，已确认命令的持久化回执仍按原有身份和摘要重放。
    maintenance: Option<MaintenanceWrite>,
    digest: [u8; 32],
    expires: Instant,
    expiry_unix_seconds: u64,
    secret: Option<Zeroizing<String>>,
}

pub(super) struct Challenge {
    pub(super) token: Zeroizing<String>,
    pub(super) expires_at_unix_seconds: u64,
}

pub(super) struct Claim {
    table: Confirmations,
    key: String,
    secret: Option<Zeroizing<String>>,
    expires: Instant,
}

impl Drop for Claim {
    fn drop(&mut self) {
        if let Ok(mut entries) = self.table.0.lock() {
            if let Some(token) = self.secret.take()
                && let Some(entry) = entries.get_mut(&self.key)
                && entry.expires > Instant::now()
            {
                // 持久接纳前的暂时故障可以沿用原确认。审计已接纳后令牌不得恢复。
                entry.secret = Some(token);
            } else {
                entries.remove(&self.key);
            }
        }
    }
}

impl Claim {
    pub(super) fn expires_at(&self) -> Instant {
        self.expires
    }

    pub(super) fn consume(&mut self) {
        self.secret.take();
    }
}

impl Confirmations {
    pub(super) fn preview(
        &self,
        command: &Command,
        maintenance: Option<MaintenanceWrite>,
    ) -> Result<Challenge, Failure> {
        let mut entries = self.0.lock().map_err(|_| Failure::Unavailable)?;
        let now = Instant::now();
        prune(&mut entries, now);
        if let Some(entry) = entries.get(&command.idempotency_key) {
            if entry.command != *command || entry.maintenance != maintenance {
                return Err(Failure::Conflict);
            }
            let token = entry.secret.as_ref().ok_or(Failure::Busy)?.clone();
            return Ok(Challenge {
                token,
                expires_at_unix_seconds: entry.expiry_unix_seconds,
            });
        }
        if entries.len() >= MAX_ENTRIES {
            return Err(Failure::Busy);
        }
        let expires_at_unix_seconds = (SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Failure::Unavailable)?
            + TTL)
            .as_secs();
        let mut random = Zeroizing::new([0_u8; 32]);
        getrandom::fill(&mut *random).map_err(|_| Failure::Unavailable)?;
        let token = Zeroizing::new(hex::encode(random.as_ref()));
        entries.insert(
            command.idempotency_key.clone(),
            Entry {
                command: command.clone(),
                maintenance,
                digest: token_digest(&command.actor, &token),
                expires: now + TTL,
                expiry_unix_seconds: expires_at_unix_seconds,
                secret: Some(token.clone()),
            },
        );
        Ok(Challenge {
            token,
            expires_at_unix_seconds,
        })
    }

    pub(super) fn claim(
        &self,
        command: &Command,
        digest: [u8; 32],
        maintenance: Option<MaintenanceWrite>,
    ) -> Result<Option<Claim>, Failure> {
        let mut entries = self.0.lock().map_err(|_| Failure::Unavailable)?;
        prune(&mut entries, Instant::now());
        let plugin_is_busy = entries
            .values()
            .any(|entry| entry.secret.is_none() && entry.command.plugin_id == command.plugin_id);
        let Some(entry) = entries.get_mut(&command.idempotency_key) else {
            // 无活动令牌只能读取已持久化的精确回执，不得再次执行。
            return Ok(None);
        };
        if entry.command != *command
            || entry.maintenance != maintenance
            || !bool::from(digest.ct_eq(&entry.digest))
        {
            return Err(Failure::Conflict);
        }
        // 对同一插件串行接纳。活跃请求可重试，重启后遗留的持久意图才需要对账。
        if plugin_is_busy {
            return Err(Failure::Busy);
        }
        let secret = entry.secret.take().ok_or(Failure::Busy)?;
        Ok(Some(Claim {
            table: self.clone(),
            key: command.idempotency_key.clone(),
            secret: Some(secret),
            expires: entry.expires,
        }))
    }
}

fn prune(entries: &mut HashMap<String, Entry>, now: Instant) {
    // 正在提交的挑战由 Claim 移除，保留至事务结果确定。
    entries.retain(|_, entry| entry.secret.is_none() || entry.expires > now);
}

pub(super) fn token_digest(actor: &str, token: &str) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(b"codeagent.plugin-admin-confirmation.v1\0");
    hash.update((actor.len() as u64).to_be_bytes());
    hash.update(actor.as_bytes());
    hash.update(token.as_bytes());
    hash.finalize().into()
}

#[cfg(test)]
#[path = "../../tests/unit/plugin_admin/confirmation/tests.rs"]
mod tests;
