//! 配置候选用于私有启动装配，所有启动必需步骤成功后才提交修订。

use super::*;
use codeagent_plugin_agent_runtime::v1::application::AppState;
use codeagent_plugin_configuration_and_feature_flags::FieldChange;
use codeagent_plugin_configuration_and_feature_flags::ProfileExt as _;
use codeagent_plugin_session_management::storage::RestoredTurnQueue;

const STARTUP_ACTOR: &str = "local-service";

pub(in crate::service) struct StartupProfile {
    store: SqliteStore,
    instance_lock: Arc<std::fs::File>,
    publication: PublishedProfile,
    plan: Plan,
}

enum Plan {
    Existing(StoredProfileSnapshot, ConfigManager),
    Write {
        previous: Option<Box<ConfigSnapshot>>,
        source: String,
        fields: Vec<FieldChange>,
    },
}

impl StartupProfile {
    pub(in crate::service) fn prepare(
        store: SqliteStore,
        startup: Profile,
        instance_lock: Arc<std::fs::File>,
    ) -> io::Result<Self> {
        startup
            .validate_startup("startup profile")
            .map_err(io::Error::other)?;
        let source = hash(&serde_json::to_vec(&startup).map_err(io::Error::other)?);
        let current = store.active_profile_snapshot().map_err(io::Error::other)?;
        let (plan, profile) = if let Some(current) = current {
            let previous = manager(&store, &current)?;
            let locked_fields = store
                .profile_hot_override_paths()
                .map_err(io::Error::other)?;
            let (profile, fields) = previous
                .startup_overlay(startup, &locked_fields)
                .map_err(io::Error::other)?;
            if fields.is_empty() {
                let snapshot = previous.current();
                (Plan::Existing(current, previous), snapshot)
            } else {
                let previous = Box::new(decode(&current)?);
                let snapshot = assembly_snapshot(profile, &source, previous.revision);
                (
                    Plan::Write {
                        previous: Some(previous),
                        source,
                        fields,
                    },
                    snapshot,
                )
            }
        } else {
            let snapshot = assembly_snapshot(startup, &source, 0);
            (
                Plan::Write {
                    previous: None,
                    source,
                    fields: Vec::new(),
                },
                snapshot,
            )
        };
        Ok(Self {
            store,
            instance_lock,
            publication: PublishedProfile::new(profile),
            plan,
        })
    }

    pub(in crate::service) fn publication(&self) -> PublishedProfile {
        self.publication.clone()
    }

    pub(in crate::service) fn commit(self) -> io::Result<(HotProfile, AppState)> {
        let (current, manager, queue) = match self.plan {
            Plan::Existing(current, manager) => (
                current,
                manager,
                self.store.restore_turn_queue().map_err(io::Error::other)?,
            ),
            Plan::Write {
                previous,
                source,
                fields,
            } => {
                let profile = self.publication.current();
                let operation = if previous.is_some() {
                    ProfileSnapshotOperation::Rebase
                } else {
                    ProfileSnapshotOperation::Initialize
                };
                let (current, queue) = write(&self.store, &profile, operation, &source, &fields)?;
                let manager =
                    ConfigManager::restore(decode(&current)?, previous.map(|previous| *previous))
                        .map_err(io::Error::other)?;
                (current, manager, queue)
            }
        };
        let app = crate::persistence::app_from_restored_queue(self.store.queue_limit(), queue)
            .map_err(io::Error::other)?;
        self.publication.publish(manager.current());
        Ok((
            HotProfile {
                publication: self.publication,
                service: None,
                inner: Arc::new(Mutex::new(RuntimeProfile {
                    store: self.store,
                    manager,
                    current,
                    confirmations: BTreeMap::new(),
                })),
                _instance_lock: self.instance_lock,
            },
            app,
        ))
    }
}

fn assembly_snapshot(profile: Profile, source: &str, base_revision: u64) -> Arc<ConfigSnapshot> {
    // 运行部件可以读取候选值。此句柄仍是私有的，修订仅在持久提交后推进。
    Arc::new(ConfigSnapshot {
        revision: base_revision,
        schema_version: codeagent_plugin_configuration_and_feature_flags::SCHEMA_VERSION,
        created_at: SystemTime::now(),
        profile,
        sources: vec![ConfigSource {
            path: "startup-assembly".into(),
            sha256: source.into(),
        }],
    })
}

fn write(
    store: &SqliteStore,
    profile: &ConfigSnapshot,
    operation: ProfileSnapshotOperation<'_>,
    source: &str,
    fields: &[FieldChange],
) -> io::Result<(StoredProfileSnapshot, RestoredTurnQueue)> {
    let revision = profile.revision;
    let request = format!("profile-startup-{revision}");
    let digest = hash(format!("codeagent.startup-profile.v1\0{revision}\0{source}").as_bytes());
    let (commit, queue) = store
        .commit_startup_profile_snapshot(ProfileSnapshotWrite {
            expected_revision: revision,
            operation,
            profile: &profile.profile,
            source_digest: source,
            request_id: &request,
            idempotency_key: &request,
            command_digest: &digest,
            subject_id: STARTUP_ACTOR,
            device_id: None,
            fields,
        })
        .or_else(|error| {
            let commit = recover_commit(store, &request, &digest, STARTUP_ACTOR, None, error)?;
            // 同一事务已由回执确认，读取执行槽即可，重复恢复会错误挂起刚领取的 Turn。
            Ok::<_, StorageError>((commit, store.read_restored_turn_queue()?))
        })
        .map_err(io::Error::other)?;
    Ok((commit.snapshot, queue))
}
