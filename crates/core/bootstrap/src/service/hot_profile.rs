//! 原子持久选版和热策略发布。快照句柄在整个消费周期内不可变。

use codeagent_plugin_configuration_and_feature_flags::{
    ConfigError, ConfigManager, ConfigSnapshot, ConfigSource, Profile, ProfileService,
    PublishedProfile, UpdatePolicy,
};
use codeagent_plugin_session_management::storage::{
    ProfileSnapshotCommit, ProfileSnapshotOperation, ProfileSnapshotWrite, SqliteStore,
    StorageError, StoredProfileSnapshot,
};
use configuration_and_feature_flags_contracts::config::{
    PlatformLoginProfile, PluginCatalog, Runtime,
};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs, io,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

mod http;
mod startup;
pub(super) use http::routes;
pub(super) use startup::StartupProfile;
#[cfg(test)]
#[path = "../../tests/unit/service/hot_profile/tests.rs"]
mod tests;

const LAUNCHER: &str = "local-user";
const MAX_CONFIRMATIONS: usize = 64;
const CONFIRMATION_TTL: Duration = Duration::from_secs(60);

/// Resolve the effective login policy and probe deadline under the instance lock.
pub(crate) fn resolve_platform_login_policy(
    data_dir: &Path,
    explicit_yaml: Option<&str>,
) -> io::Result<(PlatformLoginProfile, Duration)> {
    let active = read_active_login_profile(data_dir)?.unwrap_or_default();
    let profile = match explicit_yaml {
        Some(yaml) => {
            // Inherit the committed deadline through YAML's leaf-wise overlay. Other
            // fields retain the existing standalone CLI Profile semantics.
            let baseline = Profile {
                runtime: Runtime {
                    health_probe_deadline_seconds: active.runtime.health_probe_deadline_seconds,
                    ..Runtime::default()
                },
                ..Profile::default()
            };
            let candidate = baseline
                .overlay("platform login profile", yaml, &PluginCatalog::new())
                .map_err(io::Error::other)?;
            candidate
                .security
                .platform_login
                .ensure_stricter(
                    &active.security.platform_login,
                    "platform login CLI profile",
                )
                .map_err(io::Error::other)?;
            candidate
        }
        None => active,
    };
    Ok((
        profile.security.platform_login,
        Duration::from_secs(profile.runtime.health_probe_deadline_seconds),
    ))
}

fn read_active_login_profile(data_dir: &Path) -> io::Result<Option<Profile>> {
    let db_dir = data_dir.join("db");
    match super::backup_catalog::plain_directory(&db_dir) {
        Ok(true) => {}
        Ok(false) => {
            return Err(io::Error::other(
                "platform login profile database directory is invalid",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    let database = db_dir.join("codeagent.sqlite");
    match fs::symlink_metadata(&database) {
        Ok(metadata) => super::backup_catalog::require_regular(&metadata)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    SqliteStore::read_existing_active_profile(&database)
        .map_err(io::Error::other)?
        .as_ref()
        .map(|snapshot| decode(snapshot).map(|value| value.profile))
        .transpose()
}

#[derive(Clone)]
pub(super) struct HotProfile {
    publication: PublishedProfile,
    service: Option<Arc<ProfileService>>,
    inner: Arc<Mutex<RuntimeProfile>>,
    _instance_lock: Arc<std::fs::File>,
}

struct RuntimeProfile {
    store: SqliteStore,
    manager: ConfigManager,
    current: StoredProfileSnapshot,
    confirmations: BTreeMap<String, Confirmation>,
}

struct Confirmation {
    digest: [u8; 32],
    expires: Instant,
}

enum Action {
    Apply { yaml: String },
    Rollback,
}

struct Command {
    action: Action,
    request_id: String,
    idempotency_key: String,
    expected_revision: u64,
    confirmation_token: Option<String>,
    device_id: Option<String>,
}

#[derive(Debug)]
enum Failure {
    Invalid,
    Conflict,
    Unavailable,
}

impl HotProfile {
    #[cfg(test)]
    pub(super) fn open(
        store: SqliteStore,
        startup: Profile,
        instance_lock: Arc<std::fs::File>,
    ) -> io::Result<Self> {
        StartupProfile::prepare(store, startup, instance_lock)?
            .commit()
            .map(|(profile, _)| profile)
    }

    pub(super) fn publication(&self) -> PublishedProfile {
        self.publication.clone()
    }

    pub(super) fn bind_service(&mut self, service: Arc<ProfileService>) -> io::Result<()> {
        if !service.owns_publication(&self.publication) || !service.is_active() {
            return Err(io::Error::other(
                "profile service is unavailable or has a different publication",
            ));
        }
        self.service = Some(service);
        Ok(())
    }

    fn read(&self) -> Result<serde_json::Value, Failure> {
        let runtime = self.inner.lock().map_err(|_| Failure::Unavailable)?;
        let snapshot = match &self.service {
            Some(service) => service.current().ok_or(Failure::Unavailable)?,
            None => runtime.manager.current(),
        };
        Ok(view(&runtime.current, &snapshot.profile))
    }

    fn change(&self, command: Command) -> Result<serde_json::Value, Failure> {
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
            .map_err(storage_failure)?
        {
            if command.confirmation_token.is_none() {
                return Err(Failure::Conflict);
            }
            // 原确认命令可以修复“提交成功、读取回执失败”的内存选版。历史回执不能覆盖当前值。
            if snapshot.revision > runtime.current.revision
                && runtime
                    .store
                    .active_profile_snapshot()
                    .map_err(storage_failure)?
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
                    .map_err(storage_failure)?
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
            .map_err(storage_failure)?;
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

fn recover_commit(
    store: &SqliteStore,
    key: &str,
    digest: &str,
    subject: &str,
    device_id: Option<&str>,
    original: StorageError,
) -> Result<ProfileSnapshotCommit, StorageError> {
    // COMMIT 后恢复连接设置仍可能失败。只有已核验的精确回执与活动选版一致才发布。
    if let Ok(Some(snapshot)) = store.replay_profile_snapshot(key, digest, subject, device_id)
        && store
            .active_profile_snapshot()
            .is_ok_and(|active| active.as_ref() == Some(&snapshot))
    {
        return Ok(ProfileSnapshotCommit {
            snapshot,
            replayed: false,
        });
    }
    Err(original)
}

fn manager(store: &SqliteStore, current: &StoredProfileSnapshot) -> io::Result<ConfigManager> {
    let previous = if let Some(previous) = current.previous_id.as_deref() {
        Some(
            store
                .profile_snapshot(previous)
                .map_err(io::Error::other)?
                .ok_or_else(|| io::Error::other("last Profile snapshot is missing"))?,
        )
    } else {
        None
    };
    ConfigManager::restore(decode(current)?, previous.as_ref().map(decode).transpose()?)
        .map_err(io::Error::other)
}

fn decode(snapshot: &StoredProfileSnapshot) -> io::Result<ConfigSnapshot> {
    let created_at = time::OffsetDateTime::parse(
        &snapshot.created_at,
        &time::format_description::well_known::Rfc3339,
    )
    .map(SystemTime::from)
    .map_err(io::Error::other)?;
    Ok(ConfigSnapshot {
        revision: snapshot.revision,
        schema_version: snapshot.schema_version,
        created_at,
        profile: serde_json::from_str(&snapshot.effective_json).map_err(io::Error::other)?,
        sources: vec![ConfigSource {
            path: "published-profile".into(),
            sha256: snapshot.source_digest.clone(),
        }],
    })
}

fn hash(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

impl Command {
    fn durable_key(&self) -> String {
        // 运行时请求键与启动装配键使用独立命名空间。
        hash(format!("codeagent.profile-api-key.v1\0{}", self.idempotency_key).as_bytes())
    }

    fn durable_digest(&self, digest: &str) -> String {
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

    fn digest(&self) -> String {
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

fn receipt(record: &StoredProfileSnapshot) -> serde_json::Value {
    serde_json::json!({"state":"applied", "revision":record.revision, "snapshot_id":record.snapshot_id})
}

fn view(record: &StoredProfileSnapshot, profile: &Profile) -> serde_json::Value {
    serde_json::json!({
        "revision":record.revision, "snapshot_id":record.snapshot_id,
        "previous_snapshot_id":record.previous_id, "schema_version":record.schema_version,
        "rate_limit":profile.rate_limit, "plugin_health":profile.runtime.plugin_health,
    })
}

fn config_failure(error: ConfigError) -> Failure {
    match error {
        ConfigError::UpdateRequires { .. }
        | ConfigError::NoPreviousSnapshot
        | ConfigError::WeakerSecurity { .. } => Failure::Conflict,
        _ => Failure::Invalid,
    }
}

fn storage_failure(error: StorageError) -> Failure {
    match error {
        StorageError::Conflict(_) | StorageError::DuplicateIdempotency => Failure::Conflict,
        _ => Failure::Unavailable,
    }
}
