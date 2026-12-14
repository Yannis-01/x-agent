//! 宿主侧 Profile 装配与持久化适配。原子选版、热更新与确认逻辑由配置插件提供。

use codeagent_plugin_configuration_and_feature_flags::hot_profile::{
    self, ProfileSnapshotCommit as PluginCommit, ProfileSnapshotOperation as PluginOperation,
    ProfileSnapshotRecord, ProfileSnapshotStore, ProfileSnapshotWrite as PluginWrite,
    StartupProfile as PluginStartupProfile, decode_snapshot,
};
use codeagent_plugin_configuration_and_feature_flags::{Profile, ProfileService, PublishedProfile};
use codeagent_plugin_session_management::storage::{
    ProfileSnapshotOperation, ProfileSnapshotWrite, RestoredTurnQueue, SqliteStore, StorageError,
    StoredProfileSnapshot,
};
use configuration_and_feature_flags_contracts::config::PlatformLoginProfile;
use std::{fs, io, path::Path, sync::Arc, time::Duration};

use crate::mock_runtime::application::AppState;

mod http;
pub(super) use hot_profile::{Action, Command, Failure};
pub(super) use http::routes;

/// Resolve the effective login policy and probe deadline under the instance lock.
pub(crate) fn resolve_platform_login_policy(
    data_dir: &Path,
    explicit_yaml: Option<&str>,
) -> io::Result<(PlatformLoginProfile, Duration)> {
    let active = read_active_login_profile(data_dir)?;
    codeagent_plugin_configuration_and_feature_flags::resolve_platform_login_policy(
        active,
        explicit_yaml,
    )
    .map_err(io::Error::other)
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
        .map(|snapshot| decode_snapshot(&record(snapshot.clone())).map(|value| value.profile))
        .transpose()
}

/// 组合根保留实例锁与 HTTP 边界；持久化实现通过端口注入配置插件。
#[derive(Clone)]
pub(super) struct HotProfile {
    profile: hot_profile::HotProfile<HostProfileStore>,
    _instance_lock: Arc<std::fs::File>,
}

impl HotProfile {
    pub(super) fn publication(&self) -> PublishedProfile {
        self.profile.publication()
    }

    pub(super) fn bind_service(&mut self, service: Arc<ProfileService>) -> io::Result<()> {
        self.profile.bind_service(service)
    }

    fn read(&self) -> Result<serde_json::Value, Failure> {
        self.profile.read()
    }

    fn change(&self, command: Command) -> Result<serde_json::Value, Failure> {
        self.profile.change(command)
    }
}

pub(super) struct StartupProfile {
    prepared: PluginStartupProfile,
    store: SqliteStore,
    instance_lock: Arc<std::fs::File>,
}

impl StartupProfile {
    pub(super) fn prepare(
        store: SqliteStore,
        startup: Profile,
        instance_lock: Arc<std::fs::File>,
    ) -> io::Result<Self> {
        let prepared = PluginStartupProfile::prepare(&HostProfileStore(store.clone()), startup)?;
        Ok(Self {
            prepared,
            store,
            instance_lock,
        })
    }

    pub(super) fn publication(&self) -> PublishedProfile {
        self.prepared.publication()
    }

    pub(super) fn commit(self) -> io::Result<(HotProfile, AppState)> {
        let Self {
            prepared,
            store,
            instance_lock,
        } = self;
        let committed = prepared.commit(&HostProfileStore(store.clone()), |queue| {
            crate::persistence::app_from_restored_queue(store.queue_limit(), queue)
                .map_err(io::Error::other)
        })?;
        let (publication, manager, current, app) = committed.into_parts();
        Ok((
            HotProfile {
                profile: hot_profile::HotProfile::new(
                    publication,
                    HostProfileStore(store),
                    manager,
                    current,
                ),
                _instance_lock: instance_lock,
            },
            app,
        ))
    }
}

#[derive(Clone)]
struct HostProfileStore(SqliteStore);

impl ProfileSnapshotStore for HostProfileStore {
    type Error = StorageError;
    type Queue = RestoredTurnQueue;

    fn active_profile_snapshot(&self) -> Result<Option<ProfileSnapshotRecord>, Self::Error> {
        self.0
            .active_profile_snapshot()
            .map(|value| value.map(record))
    }

    fn profile_snapshot(&self, id: &str) -> Result<Option<ProfileSnapshotRecord>, Self::Error> {
        self.0.profile_snapshot(id).map(|value| value.map(record))
    }

    fn profile_hot_override_paths(&self) -> Result<Vec<String>, Self::Error> {
        self.0.profile_hot_override_paths()
    }

    fn replay_profile_snapshot(
        &self,
        idempotency_key: &str,
        command_digest: &str,
        subject_id: &str,
        device_id: Option<&str>,
    ) -> Result<Option<ProfileSnapshotRecord>, Self::Error> {
        self.0
            .replay_profile_snapshot(idempotency_key, command_digest, subject_id, device_id)
            .map(|value| value.map(record))
    }

    fn commit_profile_snapshot(&self, write: PluginWrite<'_>) -> Result<PluginCommit, Self::Error> {
        self.0
            .commit_profile_snapshot(storage_write(write))
            .map(|commit| PluginCommit {
                snapshot: record(commit.snapshot),
                replayed: commit.replayed,
            })
    }

    fn commit_startup_profile_snapshot(
        &self,
        write: PluginWrite<'_>,
    ) -> Result<(PluginCommit, Self::Queue), Self::Error> {
        self.0
            .commit_startup_profile_snapshot(storage_write(write))
            .map(|(commit, queue)| {
                (
                    PluginCommit {
                        snapshot: record(commit.snapshot),
                        replayed: commit.replayed,
                    },
                    queue,
                )
            })
    }

    fn read_restored_turn_queue(&self) -> Result<Self::Queue, Self::Error> {
        self.0.read_restored_turn_queue()
    }

    fn restore_turn_queue(&self) -> Result<Self::Queue, Self::Error> {
        self.0.restore_turn_queue()
    }

    fn is_conflict(error: &Self::Error) -> bool {
        matches!(
            error,
            StorageError::Conflict(_) | StorageError::DuplicateIdempotency
        )
    }
}

fn record(snapshot: StoredProfileSnapshot) -> ProfileSnapshotRecord {
    ProfileSnapshotRecord {
        snapshot_id: snapshot.snapshot_id,
        revision: snapshot.revision,
        previous_id: snapshot.previous_id,
        effective_json: snapshot.effective_json,
        source_digest: snapshot.source_digest,
        schema_version: snapshot.schema_version,
        created_at: snapshot.created_at,
    }
}

fn storage_write(write: PluginWrite<'_>) -> ProfileSnapshotWrite<'_> {
    ProfileSnapshotWrite {
        expected_revision: write.expected_revision,
        operation: match write.operation {
            PluginOperation::Initialize => ProfileSnapshotOperation::Initialize,
            PluginOperation::Apply => ProfileSnapshotOperation::Apply,
            PluginOperation::Rollback { snapshot_id } => {
                ProfileSnapshotOperation::Rollback { snapshot_id }
            }
            PluginOperation::Rebase => ProfileSnapshotOperation::Rebase,
        },
        profile: write.profile,
        source_digest: write.source_digest,
        command_digest: write.command_digest,
        request_id: write.request_id,
        idempotency_key: write.idempotency_key,
        subject_id: write.subject_id,
        device_id: write.device_id,
        fields: write.fields,
    }
}
