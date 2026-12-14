//! 配置候选用于私有启动装配，所有启动必需步骤成功后才提交修订。

use super::*;

const STARTUP_ACTOR: &str = "local-service";

pub struct StartupProfile {
    publication: PublishedProfile,
    plan: Plan,
}

enum Plan {
    Existing(ProfileSnapshotRecord, ConfigManager),
    Write {
        previous: Option<Box<ConfigSnapshot>>,
        source: String,
        fields: Vec<FieldChange>,
    },
}

impl StartupProfile {
    pub fn prepare<S: ProfileSnapshotStore>(store: &S, startup: Profile) -> io::Result<Self> {
        startup
            .validate_startup("startup profile")
            .map_err(io::Error::other)?;
        let source = hash(&serde_json::to_vec(&startup).map_err(io::Error::other)?);
        let current = store.active_profile_snapshot().map_err(io::Error::other)?;
        let (plan, profile) = if let Some(current) = current {
            let previous = manager(store, &current)?;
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
                let previous = Box::new(decode_snapshot(&current)?);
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
            publication: PublishedProfile::new(profile),
            plan,
        })
    }

    pub fn publication(&self) -> PublishedProfile {
        self.publication.clone()
    }

    /// 持久提交后先执行宿主恢复步骤，成功后才发布新修订。
    pub fn commit<S, R, F>(self, store: &S, finish: F) -> io::Result<StartupCommit<R>>
    where
        S: ProfileSnapshotStore,
        F: FnOnce(S::Queue) -> io::Result<R>,
    {
        let (current, manager, queue) = match self.plan {
            Plan::Existing(current, manager) => (
                current,
                manager,
                store.restore_turn_queue().map_err(io::Error::other)?,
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
                let (current, queue) = write(store, &profile, operation, &source, &fields)?;
                let manager = ConfigManager::restore(
                    decode_snapshot(&current)?,
                    previous.map(|previous| *previous),
                )
                .map_err(io::Error::other)?;
                (current, manager, queue)
            }
        };
        let queue = finish(queue)?;
        self.publication.publish(manager.current());
        Ok(StartupCommit {
            publication: self.publication,
            manager,
            current,
            queue,
        })
    }
}

/// 已完成持久提交的启动选版。队列交由宿主恢复应用协调器。
pub struct StartupCommit<Q> {
    publication: PublishedProfile,
    manager: ConfigManager,
    current: ProfileSnapshotRecord,
    queue: Q,
}

impl<Q> StartupCommit<Q> {
    pub fn into_parts(self) -> (PublishedProfile, ConfigManager, ProfileSnapshotRecord, Q) {
        (self.publication, self.manager, self.current, self.queue)
    }
}

fn assembly_snapshot(profile: Profile, source: &str, base_revision: u64) -> Arc<ConfigSnapshot> {
    // 运行部件可以读取候选值。此句柄仍是私有的，修订仅在持久提交后推进。
    Arc::new(ConfigSnapshot {
        revision: base_revision,
        schema_version: SCHEMA_VERSION,
        created_at: SystemTime::now(),
        profile,
        sources: vec![ConfigSource {
            path: "startup-assembly".into(),
            sha256: source.into(),
        }],
    })
}

fn write<S: ProfileSnapshotStore>(
    store: &S,
    profile: &ConfigSnapshot,
    operation: ProfileSnapshotOperation<'_>,
    source: &str,
    fields: &[FieldChange],
) -> io::Result<(ProfileSnapshotRecord, S::Queue)> {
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
            Ok::<_, S::Error>((commit, store.read_restored_turn_queue()?))
        })
        .map_err(io::Error::other)?;
    Ok((commit.snapshot, queue))
}
