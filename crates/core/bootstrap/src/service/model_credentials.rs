//! 回环模型凭据由系统凭据库按 Turn 绑定版本解析。

use agent_local_credentials::{
    load_model_credential, remove_model_credential, save_model_credential,
};
use codeagent_plugin_model_providers::{
    LoopbackModelProbe, LoopbackModelProvider, ModelBearerLookup, ModelCredentialResolver,
    bearer_header,
};
use codeagent_plugin_session_management::storage::{
    ModelCredentialRotation, SqliteStore, StorageError,
};
use core_contracts::{ErrorCategory, TurnId};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::File,
    io,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio::sync::watch;
use zeroize::Zeroizing;

mod http;
pub(super) use http::routes;
#[cfg(test)]
#[path = "../../tests/unit/service/model_credentials/tests.rs"]
mod tests;

const CONFIRMATION_TTL: Duration = Duration::from_secs(60);
const MAX_CONFIRMATIONS: usize = 32;

pub(crate) struct ModelCredentials {
    store: SqliteStore,
    scope: String,
    probe: Mutex<Option<LoopbackModelProbe>>,
    vault: Arc<dyn Vault>,
    pending: Mutex<BTreeMap<String, Pending>>,
    _instance_lock: Arc<File>,
}

struct Pending {
    version: String,
    request_key: String,
    actor: String,
    credential: Zeroizing<String>,
    probe: LoopbackModelProbe,
    expires: Instant,
}

trait Vault: Send + Sync {
    fn load(&self, version: &str) -> io::Result<Option<Zeroizing<String>>>;
    fn save(&self, version: &str, key: &str) -> io::Result<()>;
    fn remove(&self, version: &str) -> io::Result<()>;
}

struct SystemVault;

impl Vault for SystemVault {
    fn load(&self, version: &str) -> io::Result<Option<Zeroizing<String>>> {
        load_model_credential(version)
            .map(|key| key.map(|key| Zeroizing::new(key.as_str().to_owned())))
            .map_err(io::Error::other)
    }

    fn save(&self, version: &str, key: &str) -> io::Result<()> {
        save_model_credential(version, key).map_err(io::Error::other)
    }

    fn remove(&self, version: &str) -> io::Result<()> {
        remove_model_credential(version).map_err(io::Error::other)
    }
}

#[derive(Debug)]
enum Failure {
    Invalid,
    Conflict,
    Unavailable,
}

impl From<StorageError> for Failure {
    fn from(error: StorageError) -> Self {
        match error {
            StorageError::Conflict(_) | StorageError::DuplicateIdempotency => Self::Conflict,
            _ => Self::Unavailable,
        }
    }
}

impl ModelCredentials {
    pub(super) fn new(
        store: SqliteStore,
        provider: LoopbackModelProvider,
        instance_lock: Arc<File>,
    ) -> Self {
        Self::with_vault(store, provider, instance_lock, Arc::new(SystemVault))
    }

    fn with_vault(
        store: SqliteStore,
        provider: LoopbackModelProvider,
        instance_lock: Arc<File>,
        vault: Arc<dyn Vault>,
    ) -> Self {
        Self {
            scope: hex::encode(provider.credential_scope()),
            probe: Mutex::new(None),
            store,
            vault,
            pending: Mutex::new(BTreeMap::new()),
            _instance_lock: instance_lock,
        }
    }

    pub(super) fn bind_probe(&self, probe: LoopbackModelProbe) -> io::Result<()> {
        if !probe.is_active() || hex::encode(probe.credential_scope()) != self.scope {
            return Err(io::Error::other(
                "model credential probe scope is unavailable",
            ));
        }
        let mut bound = self
            .probe
            .lock()
            .map_err(|_| io::Error::other("model probe lock is poisoned"))?;
        *bound = Some(probe);
        Ok(())
    }

    pub(crate) fn scope(&self) -> &str {
        &self.scope
    }

    pub(super) fn active(&self) -> Result<Option<String>, StorageError> {
        self.store.active_model_credential(&self.scope)
    }

    pub(super) fn allows_static_bearer(&self) -> Result<bool, StorageError> {
        Ok(self.active()?.is_none() && !self.store.has_unfinished_model_credential_pins()?)
    }

    pub(super) fn active_health_bearer(
        &self,
    ) -> Result<Option<axum::http::HeaderValue>, ErrorCategory> {
        // 健康探测没有 Turn，只读取该模型作用域已生效的版本。
        self.active()
            .map_err(|_| ErrorCategory::Unavailable)?
            .as_deref()
            .map(|version| stored_bearer(self.vault.as_ref(), version))
            .transpose()
    }

    async fn probe(&self, credential: &str) -> Result<LoopbackModelProbe, Failure> {
        let bearer = bearer_header(credential).map_err(|_| Failure::Invalid)?;
        let probe = self
            .probe
            .lock()
            .map_err(|_| Failure::Unavailable)?
            .clone()
            .ok_or(Failure::Unavailable)?;
        probe
            .probe_bearer(&bearer)
            .await
            .map_err(|error| match error {
                ErrorCategory::Validation | ErrorCategory::PermissionDenied => Failure::Invalid,
                _ => Failure::Unavailable,
            })?;
        Ok(probe)
    }

    fn prepare(
        &self,
        command: &http::Command,
        credential: Zeroizing<String>,
        probe: LoopbackModelProbe,
    ) -> Result<String, Failure> {
        if !probe.is_active() || hex::encode(probe.credential_scope()) != self.scope {
            return Err(Failure::Unavailable);
        }
        if self.active()? != command.expected_version {
            return Err(Failure::Conflict);
        }
        let confirmation = nonce::<32>()?;
        let proof = command.confirmation_hash(&confirmation);
        let candidate = Pending {
            version: nonce::<16>()?,
            request_key: command.request_key(),
            actor: command.actor.clone(),
            credential,
            probe,
            expires: Instant::now() + CONFIRMATION_TTL,
        };
        let mut pending = self.pending.lock().map_err(|_| Failure::Unavailable)?;
        if !candidate.probe.is_active() {
            return Err(Failure::Unavailable);
        }
        pending.retain(|_, candidate| candidate.expires > Instant::now());
        if pending.len() >= MAX_CONFIRMATIONS {
            return Err(Failure::Unavailable);
        }
        pending.insert(proof, candidate);
        Ok(confirmation)
    }

    fn confirm(&self, command: &http::Command, confirmation: &str) -> Result<String, Failure> {
        let mut pending = self.pending.lock().map_err(|_| Failure::Unavailable)?;
        let proof = command.confirmation_hash(confirmation);
        let key = command.request_key();
        if let Some(version) = self.receipt(&key, &proof, &command.actor)? {
            return Ok(version);
        }
        let candidate = pending
            .get(&proof)
            .filter(|candidate| {
                candidate.expires > Instant::now()
                    && candidate.actor == command.actor
                    && candidate.request_key == key
            })
            .ok_or(Failure::Conflict)?;
        // 只在接纳新确认时检查实际完成探测的代次，已提交回执和在途事务仍可完成。
        if !candidate.probe.is_active() {
            return Err(Failure::Unavailable);
        }
        let rotation = ModelCredentialRotation {
            scope: &self.scope,
            version: &candidate.version,
            previous: command.expected_version.as_deref(),
            request_key: &key,
            confirmation_hash: &proof,
            actor: &command.actor,
        };
        self.store.stage_model_credential(&rotation)?;
        match self
            .vault
            .load(rotation.version)
            .map_err(|_| Failure::Unavailable)?
        {
            Some(existing)
                if bool::from(existing.as_bytes().ct_eq(candidate.credential.as_bytes())) => {}
            Some(_) => return Err(Failure::Conflict),
            None => self
                .vault
                .save(rotation.version, &candidate.credential)
                .map_err(|_| Failure::Unavailable)?,
        }
        // 写入系统库后，只有已核验的选版事务能改变后续 Turn 的绑定。
        let version = match self.store.publish_model_credential(&rotation) {
            Ok(()) => rotation.version.to_owned(),
            Err(error) => self
                .receipt(&key, &proof, &command.actor)?
                .ok_or_else(|| Failure::from(error))?,
        };
        pending.remove(&proof);
        Ok(version)
    }

    fn receipt(&self, key: &str, proof: &str, actor: &str) -> Result<Option<String>, Failure> {
        self.store
            .model_credential_receipt(&self.scope, key, proof, actor)
            .map_err(Failure::from)
    }

    pub(super) async fn run_cleanup(
        self: Arc<Self>,
        mut stop: watch::Receiver<bool>,
        writes: super::access::detached_writes::DetachedWrites,
    ) {
        let mut interval = tokio::time::interval(Duration::from_secs(10));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                _ = stop.changed() => break,
                _ = interval.tick() => {
                    let Some(permit) = writes.wait_admit(&mut stop).await else {
                        break;
                    };
                    let credentials = self.clone();
                    if tokio::task::spawn_blocking(move || {
                        // 系统凭据库操作不可取消，闸门必须等实际退休批次完成。
                        let _permit = permit;
                        credentials.cleanup()
                    })
                    .await
                    .is_ok_and(|result| result.is_ok())
                    {
                        continue;
                    }
                    tracing::warn!("model credential retirement deferred");
                }
            }
        }
    }

    fn cleanup(&self) -> io::Result<()> {
        if let Ok(mut pending) = self.pending.try_lock() {
            pending.retain(|_, candidate| candidate.expires > Instant::now());
        }
        let versions = self
            .store
            .claim_retired_model_credentials()
            .map_err(io::Error::other)?;
        let mut deferred = false;
        for version in versions {
            match self.vault.remove(&version) {
                Ok(()) => self
                    .store
                    .finish_model_credential_retirement(&version)
                    .map_err(io::Error::other)?,
                Err(_) => deferred = true,
            }
        }
        if deferred {
            Err(io::Error::other("model credential retirement deferred"))
        } else {
            Ok(())
        }
    }
}

impl ModelCredentialResolver for ModelCredentials {
    fn bearer(&self, turn: TurnId) -> ModelBearerLookup<'_> {
        let (store, scope, vault, instance_lock) = (
            self.store.clone(),
            self.scope.clone(),
            self.vault.clone(),
            self._instance_lock.clone(),
        );
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let _guard = instance_lock;
                let version = store.turn_model_credential(turn.as_str(), &scope).map_err(
                    |error| match error {
                        StorageError::Conflict(_) | StorageError::NotFound(_) => {
                            ErrorCategory::Conflict
                        }
                        _ => ErrorCategory::Unavailable,
                    },
                )?;
                version
                    .as_deref()
                    .map(|version| {
                        stored_secret(vault.as_ref(), version)
                            .map(core_contracts::ModelBearer::from_secret)
                    })
                    .transpose()
            })
            .await
            .map_err(|_| ErrorCategory::Unavailable)?
        })
    }
}

fn stored_secret(vault: &dyn Vault, version: &str) -> Result<Zeroizing<String>, ErrorCategory> {
    let key = vault
        .load(version)
        .map_err(|_| ErrorCategory::Unavailable)?
        .ok_or(ErrorCategory::PermissionDenied)?;
    if key.is_empty() || !key.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(ErrorCategory::PermissionDenied);
    }
    let mut bearer = Zeroizing::new(String::with_capacity(7 + key.len()));
    bearer.push_str("Bearer ");
    bearer.push_str(&key);
    Ok(bearer)
}

fn stored_bearer(
    vault: &dyn Vault,
    version: &str,
) -> Result<axum::http::HeaderValue, ErrorCategory> {
    let key = vault
        .load(version)
        .map_err(|_| ErrorCategory::Unavailable)?
        .ok_or(ErrorCategory::PermissionDenied)?;
    bearer_header(&key).map_err(|_| ErrorCategory::PermissionDenied)
}

fn nonce<const N: usize>() -> Result<String, Failure> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|_| Failure::Unavailable)?;
    Ok(hex::encode(bytes))
}

fn digest(domain: &[u8], values: &[&str]) -> String {
    let mut hash = Sha256::new();
    hash.update(domain);
    for value in values {
        hash.update((value.len() as u64).to_le_bytes());
        hash.update(value.as_bytes());
    }
    hex::encode(hash.finalize())
}
