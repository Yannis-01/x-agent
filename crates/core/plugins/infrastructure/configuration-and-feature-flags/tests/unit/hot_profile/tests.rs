//! 模拟 SQLite 已完成提交，运行时尚未看到当前修订。

use super::*;
use crate::hot_profile::runtime::LAUNCHER;
use crate::{ProfilePlugin, ProfileService, UpdatePolicy};
use codeagent_plugin_session_management::storage::{
    ProfileSnapshotOperation as StorageOperation, ProfileSnapshotWrite as StorageWrite,
    RestoredTurnQueue, SqliteStore, StorageError, StoredProfileSnapshot,
};
use cordis_plugin_sdk::{PreparedPlugin, Runtime};

const YAML: &str = "rate_limit: { token_bucket_capacity: 2 }";

#[derive(Clone)]
struct TestStore(SqliteStore);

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

fn storage_write(write: ProfileSnapshotWrite<'_>) -> StorageWrite<'_> {
    StorageWrite {
        expected_revision: write.expected_revision,
        operation: match write.operation {
            ProfileSnapshotOperation::Initialize => StorageOperation::Initialize,
            ProfileSnapshotOperation::Apply => StorageOperation::Apply,
            ProfileSnapshotOperation::Rollback { snapshot_id } => {
                StorageOperation::Rollback { snapshot_id }
            }
            ProfileSnapshotOperation::Rebase => StorageOperation::Rebase,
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

impl ProfileSnapshotStore for TestStore {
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

    fn commit_profile_snapshot(
        &self,
        write: ProfileSnapshotWrite<'_>,
    ) -> Result<ProfileSnapshotCommit, Self::Error> {
        self.0
            .commit_profile_snapshot(storage_write(write))
            .map(|commit| ProfileSnapshotCommit {
                snapshot: record(commit.snapshot),
                replayed: commit.replayed,
            })
    }

    fn commit_startup_profile_snapshot(
        &self,
        write: ProfileSnapshotWrite<'_>,
    ) -> Result<(ProfileSnapshotCommit, Self::Queue), Self::Error> {
        self.0
            .commit_startup_profile_snapshot(storage_write(write))
            .map(|(commit, queue)| {
                (
                    ProfileSnapshotCommit {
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

fn command(token: Option<String>) -> Command {
    Command {
        action: Action::Apply { yaml: YAML.into() },
        request_id: "startup-loss".into(),
        idempotency_key: "startup-loss".into(),
        expected_revision: 1,
        confirmation_token: token,
        device_id: Some("fixture-profile-operator".into()),
    }
}

fn open(store: SqliteStore) -> HotProfile<TestStore> {
    let prepared = StartupProfile::prepare(&TestStore(store.clone()), Profile::default()).unwrap();
    let committed = prepared
        .commit(&TestStore(store.clone()), |queue| Ok(queue))
        .unwrap();
    let (publication, manager, current, _queue) = committed.into_parts();
    HotProfile::new(publication, TestStore(store), manager, current)
}

#[tokio::test]
async fn retired_profile_service_rejects_reads_and_new_durable_updates() {
    let store = SqliteStore::open_in_memory().unwrap();
    let mut profile = open(store.clone());
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let prepared = PreparedPlugin::prepare(ProfilePlugin::new(), profile.publication()).unwrap();
    let fiber = ctx.spawn(prepared).await.unwrap();
    profile
        .bind_service(
            ctx.get::<ProfileService>()
                .unwrap()
                .trace(ctx.clone())
                .original()
                .clone(),
        )
        .unwrap();
    assert_eq!(profile.read().unwrap()["revision"], 1);
    let preview = profile.change(command(None)).unwrap();
    let confirm = command(Some(
        preview["confirmation_token"].as_str().unwrap().to_owned(),
    ));

    fiber.dispose().await.unwrap();
    assert!(matches!(profile.read(), Err(Failure::Unavailable)));
    assert!(matches!(profile.change(confirm), Err(Failure::Unavailable)));
    assert_eq!(
        store.active_profile_snapshot().unwrap().unwrap().revision,
        1
    );
}

#[test]
fn precise_confirmed_replay_reconciles_only_a_newer_active_revision() {
    let store = SqliteStore::open_in_memory().unwrap();
    let service = open(store.clone());
    let preview = service.change(command(None)).unwrap();
    let confirmed = command(Some(
        preview["confirmation_token"].as_str().unwrap().to_owned(),
    ));
    {
        let runtime = service.inner.lock().unwrap();
        let proposal = runtime
            .manager
            .prepare_apply("test", YAML, UpdatePolicy::HotUpdate)
            .unwrap();
        runtime
            .store
            .0
            .commit_profile_snapshot(StorageWrite {
                expected_revision: 1,
                operation: StorageOperation::Apply,
                profile: &proposal.snapshot().profile,
                source_digest: &hash(YAML.as_bytes()),
                command_digest: &confirmed.durable_digest(&confirmed.digest()),
                request_id: &confirmed.request_id,
                idempotency_key: &confirmed.durable_key(),
                subject_id: LAUNCHER,
                device_id: confirmed.device_id.as_deref(),
                fields: proposal.fields(),
            })
            .unwrap();
    }
    assert_eq!(service.publication().current().revision, 1);
    assert!(matches!(
        service.change(command(Some("f".repeat(64)))),
        Err(Failure::Conflict)
    ));
    assert_eq!(service.publication().current().revision, 1);
    assert_eq!(service.change(confirmed).unwrap()["revision"], 2);
    let active = service.publication().current();
    assert_eq!(active.revision, 2);
    assert_eq!(active.profile.rate_limit.token_bucket_capacity, 2);
}

#[test]
fn prepared_rebase_becomes_visible_on_the_same_handle_only_after_commit() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("profile.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    let profile = Profile::from_yaml(
        "startup",
        "runtime:\n  provider_call_deadline_seconds: 49\n",
    )
    .unwrap();
    open(store.clone());
    let previous = store.active_profile_snapshot().unwrap().unwrap();
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_rebase BEFORE INSERT ON audit_records
         WHEN NEW.action = 'profile.rebase' BEGIN SELECT RAISE(ABORT, 'fixture'); END;",
    )
    .unwrap();
    let prepared = StartupProfile::prepare(&TestStore(store.clone()), profile.clone()).unwrap();
    let observed = prepared.publication();
    assert_eq!(observed.current().revision, previous.revision);
    assert_eq!(
        observed
            .current()
            .profile
            .runtime
            .provider_call_deadline_seconds,
        49
    );
    assert_eq!(store.active_profile_snapshot().unwrap().unwrap(), previous);
    assert!(
        prepared
            .commit(&TestStore(store.clone()), |queue| Ok(queue))
            .is_err()
    );
    assert_eq!(observed.current().revision, previous.revision);
    assert_eq!(store.active_profile_snapshot().unwrap().unwrap(), previous);

    db.execute_batch("DROP TRIGGER fail_rebase").unwrap();
    let prepared = StartupProfile::prepare(&TestStore(store.clone()), profile).unwrap();
    let observed = prepared.publication();
    let committed = prepared
        .commit(&TestStore(store.clone()), |queue| Ok(queue))
        .unwrap();
    let (publication, manager, current, _queue) = committed.into_parts();
    let service = HotProfile::new(publication, TestStore(store.clone()), manager, current);
    let current = store.active_profile_snapshot().unwrap().unwrap();
    assert_eq!(current.revision, previous.revision + 1);
    assert_eq!(service.read().unwrap()["snapshot_id"], current.snapshot_id);
    assert_eq!(observed.current().revision, current.revision);
}
