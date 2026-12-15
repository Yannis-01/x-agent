//! 已发布 Profile 的热更新运行时与确认令牌。

use super::*;
use crate::{ConfigError, UpdatePolicy};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub(super) const LAUNCHER: &str = "local-user";
const MAX_CONFIRMATIONS: usize = 64;
const CONFIRMATION_TTL: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub struct HotProfile<S> {
    publication: PublishedProfile,
    service: Option<Arc<crate::ProfileService>>,
    pub(super) inner: Arc<Mutex<RuntimeProfile<S>>>,
}

pub(super) struct RuntimeProfile<S> {
    pub(super) store: S,
    pub(super) manager: ConfigManager,
    pub(super) current: ProfileSnapshotRecord,
    confirmations: BTreeMap<String, Confirmation>,
}

struct Confirmation {
    digest: [u8; 32],
    expires: Instant,
}

pub enum Action {
    Apply { yaml: String },
    Rollback,
}

pub struct Command {
    pub action: Action,
    pub request_id: String,
    pub idempotency_key: String,
    pub expected_revision: u64,
    pub confirmation_token: Option<String>,
    pub device_id: Option<String>,
}

#[derive(Debug)]
pub enum Failure {
    Invalid,
    Conflict,
    Unavailable,
}

impl<S> HotProfile<S> {
    pub fn new(
        publication: PublishedProfile,
        store: S,
        manager: ConfigManager,
        current: ProfileSnapshotRecord,
    ) -> Self {
        Self {
            publication,
            service: None,
            inner: Arc::new(Mutex::new(RuntimeProfile {
                store,
                manager,
                current,
                confirmations: BTreeMap::new(),
            })),
        }
    }

    pub fn publication(&self) -> PublishedProfile {
        self.publication.clone()
    }

    pub fn bind_service(&mut self, service: Arc<crate::ProfileService>) -> io::Result<()> {
        if !service.owns_publication(&self.publication) || !service.is_active() {
            return Err(io::Error::other(
                "profile service is unavailable or has a different publication",
            ));
        }
        self.service = Some(service);
        Ok(())
    }
}

impl<S: ProfileSnapshotStore> HotProfile<S> {
    pub fn read(&self) -> Result<serde_json::Value, Failure> {
        let runtime = self.inner.lock().map_err(|_| Failure::Unavailable)?;
        let snapshot = match &self.service {
            Some(service) => service.current().ok_or(Failure::Unavailable)?,
            None => runtime.manager.current(),
        };
        Ok(view(&runtime.current, &snapshot.profile))
    }

    pub fn change(&self, command: Command) -> Result<serde_json::Value, Failure> {
        let mut runtime = self.inner.lock().map_err(|_| Failure::Unavailable)?;
        if self
            .service
            .as_ref()
            .is_some_and(|service| !service.is_active())
        {
            return Err(Failure::Unavailable);
        }
        let digest = command.digest();
        let durable_digest = command.durable_digest(&digest);
        let key = command.durable_key();
        if let Some(snapshot) = runtime
            .store
            .replay_profile_snapshot(
                &key,
                &durable_digest,
                LAUNCHER,
                command.device_id.as_deref(),
            )
            .map_err(|error| storage_failure::<S>(error))?
        {
            if command.confirmation_token.is_none() {
                return Err(Failure::Conflict);
            }
            // 原确认命令可以修复“提交成功、读取回执失败”的内存选版。历史回执不能覆盖当前值。
            if snapshot.revision > runtime.current.revision
                && runtime
                    .store
                    .active_profile_snapshot()
                    .map_err(|error| storage_failure::<S>(error))?
                    .as_ref()
                    == Some(&snapshot)
            {
                let restored =
                    manager(&runtime.store, &snapshot).map_err(|_| Failure::Unavailable)?;
                self.publication.publish(restored.current());
                runtime.manager = restored;
                runtime.current = snapshot.clone();
            }
            runtime.confirmations.remove(&digest);
            return Ok(receipt(&snapshot));
        }
        if runtime.current.revision != command.expected_revision {
            return Err(Failure::Conflict);
        }
        let proposal = match &command.action {
            Action::Apply { yaml } => {
                runtime
                    .manager
                    .prepare_apply("runtime-profile", yaml, UpdatePolicy::HotUpdate)
            }
            Action::Rollback => runtime.manager.prepare_rollback(UpdatePolicy::HotUpdate),
        }
        .map_err(config_failure)?;
        if proposal.fields().is_empty() {
            return Err(Failure::Conflict);
        }
        let now = Instant::now();
        runtime.confirmations.retain(|_, entry| entry.expires > now);
        let Some(token) = command.confirmation_token.as_ref() else {
            if runtime.confirmations.len() >= MAX_CONFIRMATIONS
                && !runtime.confirmations.contains_key(&digest)
            {
                return Err(Failure::Unavailable);
            }
            let mut bytes = [0; 32];
            getrandom::fill(&mut bytes).map_err(|_| Failure::Unavailable)?;
            let token = hex::encode(bytes);
            runtime.confirmations.insert(
                digest,
                Confirmation {
                    digest: Sha256::digest(token.as_bytes()).into(),
                    expires: now + CONFIRMATION_TTL,
                },
            );
            return Ok(serde_json::json!({
                "state":"confirmation_required", "revision":command.expected_revision,
                "confirmation_token":token, "expires_in_seconds":CONFIRMATION_TTL.as_secs(),
                "fields":proposal.fields().iter().map(|field| &field.path).collect::<Vec<_>>(),
            }));
        };
        use subtle::ConstantTimeEq;
        let token_digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        if !runtime
            .confirmations
            .get(&digest)
            .is_some_and(|entry| bool::from(entry.digest.ct_eq(&token_digest)))
        {
            return Err(Failure::Conflict);
        }
        let (operation, source_digest) = match &command.action {
            Action::Apply { yaml } => (ProfileSnapshotOperation::Apply, hash(yaml.as_bytes())),
            Action::Rollback => {
                let previous = runtime
                    .current
                    .previous_id
                    .as_ref()
                    .ok_or(Failure::Conflict)?;
                let record = runtime
                    .store
                    .profile_snapshot(previous)
                    .map_err(|error| storage_failure::<S>(error))?
                    .ok_or(Failure::Unavailable)?;
                (
                    ProfileSnapshotOperation::Rollback {
                        snapshot_id: previous,
                    },
                    record.source_digest,
                )
            }
        };
        let committed = runtime
            .store
            .commit_profile_snapshot(ProfileSnapshotWrite {
                expected_revision: command.expected_revision,
                operation,
                profile: &proposal.snapshot().profile,
                source_digest: &source_digest,
                request_id: &command.request_id,
                idempotency_key: &key,
                command_digest: &durable_digest,
                subject_id: LAUNCHER,
                device_id: command.device_id.as_deref(),
                fields: proposal.fields(),
            })
            .or_else(|error| {
                recover_commit(
                    &runtime.store,
                    &key,
                    &durable_digest,
                    LAUNCHER,
                    command.device_id.as_deref(),
                    error,
                )
            })
            .map_err(|error| storage_failure::<S>(error))?;
        runtime.confirmations.remove(&digest);
        if !committed.replayed {
            let change = runtime
                .manager
                .commit(proposal)
                .map_err(|_| Failure::Unavailable)?;
            runtime.current = committed.snapshot.clone();
            self.publication.publish(change.snapshot);
        }
        Ok(receipt(&committed.snapshot))
    }
}

fn config_failure(error: ConfigError) -> Failure {
    match error {
        ConfigError::UpdateRequires { .. }
        | ConfigError::NoPreviousSnapshot
        | ConfigError::WeakerSecurity { .. } => Failure::Conflict,
        _ => Failure::Invalid,
    }
}

fn storage_failure<S: ProfileSnapshotStore>(error: S::Error) -> Failure {
    if S::is_conflict(&error) {
        Failure::Conflict
    } else {
        Failure::Unavailable
    }
}

impl Command {
    pub(super) fn durable_key(&self) -> String {
        // 运行时请求键与启动装配键使用独立命名空间。
        hash(format!("codeagent.profile-api-key.v1\0{}", self.idempotency_key).as_bytes())
    }

    pub(super) fn durable_digest(&self, digest: &str) -> String {
        self.confirmation_token.as_ref().map_or_else(
            || digest.to_owned(),
            |token| {
                hash(
                    format!(
                        "codeagent.profile-confirmed.v1\0{digest}\0{}",
                        hash(token.as_bytes())
                    )
                    .as_bytes(),
                )
            },
        )
    }

    pub(super) fn digest(&self) -> String {
        let payload = match &self.action {
            Action::Apply { yaml } => ("apply", hash(yaml.as_bytes())),
            Action::Rollback => ("rollback", String::new()),
        };
        let encoded = serde_json::to_vec(&(
            self.expected_revision,
            &self.request_id,
            &self.idempotency_key,
            &self.device_id,
            payload,
        ))
        .expect("primitive Profile command");
        hash(&encoded)
    }
}

fn receipt(record: &ProfileSnapshotRecord) -> serde_json::Value {
    serde_json::json!({"state":"applied", "revision":record.revision, "snapshot_id":record.snapshot_id})
}

fn view(record: &ProfileSnapshotRecord, profile: &Profile) -> serde_json::Value {
    serde_json::json!({
        "revision":record.revision, "snapshot_id":record.snapshot_id,
        "previous_snapshot_id":record.previous_id, "schema_version":record.schema_version,
        "rate_limit":profile.rate_limit, "plugin_health":profile.runtime.plugin_health,
    })
}
