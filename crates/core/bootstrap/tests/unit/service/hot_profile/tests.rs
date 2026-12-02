//! 模拟 SQLite 已完成提交，运行时尚未看到当前修订。

use super::*;
use cordis_rs::{PreparedPlugin, Runtime};

const YAML: &str = "rate_limit: { token_bucket_capacity: 2 }";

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

#[tokio::test]
async fn retired_profile_service_rejects_reads_and_new_durable_updates() {
    let store = SqliteStore::open_in_memory().unwrap();
    let lock = Arc::new(tempfile::tempfile().unwrap());
    let mut profile = HotProfile::open(store.clone(), Profile::default(), lock).unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let prepared = PreparedPlugin::prepare(
        codeagent_plugin_configuration_and_feature_flags::ProfilePlugin::new(),
        profile.publication(),
    )
    .unwrap();
    let fiber = ctx.spawn(prepared).await.unwrap();
    profile.bind_service(ctx.lookup_service().unwrap()).unwrap();
    assert_eq!(profile.read().unwrap().status.revision, 1);
    let ProfileChangeResponse::Preview(preview) = profile.change(command(None)).unwrap() else {
        panic!("expected Profile change preview");
    };
    let confirm = command(Some(preview.confirmation_token));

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
    let lock = tempfile::tempfile().unwrap();
    let service = HotProfile::open(store.clone(), Profile::default(), Arc::new(lock)).unwrap();
    let ProfileChangeResponse::Preview(preview) = service.change(command(None)).unwrap() else {
        panic!("expected Profile change preview");
    };
    let confirmed = command(Some(preview.confirmation_token));
    {
        let runtime = service.inner.lock().unwrap();
        let proposal = runtime
            .manager
            .prepare_apply("test", YAML, UpdatePolicy::HotUpdate)
            .unwrap();
        store
            .commit_profile_snapshot(ProfileSnapshotWrite {
                expected_revision: 1,
                operation: ProfileSnapshotOperation::Apply,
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
    let ProfileChangeResponse::Applied(receipt) = service.change(confirmed).unwrap() else {
        panic!("expected applied Profile receipt");
    };
    assert_eq!(receipt.revision, 2);
    let active = service.publication().current();
    assert_eq!(active.revision, 2);
    assert_eq!(active.profile.rate_limit.token_bucket_capacity, 2);
}

#[test]
fn prepared_rebase_becomes_visible_on_the_same_handle_only_after_commit() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("profile.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    let lock = Arc::new(tempfile::tempfile().unwrap());
    let profile = Profile::from_yaml(
        "startup",
        "runtime:\n  provider_call_deadline_seconds: 49\n",
    )
    .unwrap();
    HotProfile::open(store.clone(), Profile::default(), lock.clone()).unwrap();
    let previous = store.active_profile_snapshot().unwrap().unwrap();
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_rebase BEFORE INSERT ON audit_records
         WHEN NEW.action = 'profile.rebase' BEGIN SELECT RAISE(ABORT, 'fixture'); END;",
    )
    .unwrap();
    let prepared = StartupProfile::prepare(store.clone(), profile.clone(), lock.clone()).unwrap();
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
    assert!(prepared.commit().is_err());
    assert_eq!(observed.current().revision, previous.revision);
    assert_eq!(store.active_profile_snapshot().unwrap().unwrap(), previous);

    db.execute_batch("DROP TRIGGER fail_rebase").unwrap();
    let prepared = StartupProfile::prepare(store.clone(), profile, lock).unwrap();
    let observed = prepared.publication();
    let (service, _) = prepared.commit().unwrap();
    let current = store.active_profile_snapshot().unwrap().unwrap();
    assert_eq!(current.revision, previous.revision + 1);
    assert_eq!(
        service.read().unwrap().status.snapshot_id,
        current.snapshot_id
    );
    assert_eq!(observed.current().revision, current.revision);
}
