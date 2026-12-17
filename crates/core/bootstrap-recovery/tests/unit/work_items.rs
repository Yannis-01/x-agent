use super::*;
use crate::journal::Journal;
use core_runtime_services::recovery::{WorkItemTurn, with_work_item_turn};

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let waker = std::task::Waker::noop();
    let mut context = std::task::Context::from_waker(waker);
    loop {
        match future.as_mut().poll(&mut context) {
            std::task::Poll::Ready(value) => return value,
            std::task::Poll::Pending => std::thread::yield_now(),
        }
    }
}

fn guard(journal: &Journal) {
    journal.set_work_item_guard(|session, workspace, digest| {
        session == "dedicated"
            && workspace == "ws"
            && matches!(digest, "deviceA" | "deviceB")
    });
}

#[test]
fn init_creates_tables_and_reports_existing_items() {
    let db = Connection::open_in_memory().unwrap();
    let items = init(&db).unwrap();
    assert!(!items.enabled.load(Ordering::Acquire));
    db.execute_batch(
        "INSERT INTO local_work_items
         VALUES('id','session','ws','title',1,'activation','digest','boot');
         INSERT INTO local_work_requests VALUES('session','key','activation','body','sub');
         INSERT INTO local_work_effects VALUES('session','activation','run','call','digest');",
    )
    .unwrap();
    let items = init(&db).unwrap();
    assert!(items.enabled.load(Ordering::Acquire));
    let tables: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table'
             AND name IN ('local_work_items','local_work_requests','local_work_effects')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(tables, 3);
}

#[test]
fn grant_reads_the_stored_binding() {
    let db = Connection::open_in_memory().unwrap();
    init(&db).unwrap();
    assert!(grant(&db, "missing").unwrap().is_none());
    db.execute(
        "INSERT INTO local_work_items
         VALUES('id','session','ws','title',3,'activation','digest','boot')",
        [],
    )
    .unwrap();
    let item = grant(&db, "session").unwrap().unwrap();
    assert_eq!(item.id, "id");
    assert_eq!(item.workspace, "ws");
    assert_eq!(item.revision, 3);
    assert_eq!(item.activation, "activation");
    assert_eq!(item.digest, "digest");
    assert_eq!(item.boot, "boot");
}

#[test]
fn register_sets_the_first_revision_and_marks_the_session_managed() {
    let dir = tempfile::tempdir().unwrap();
    let journal = Journal::open(dir.path()).unwrap();
    assert!(!journal.requires_activation("dedicated").unwrap());
    guard(&journal);
    let view = journal
        .register_work_item("dedicated", "ws", "paired task", "deviceA")
        .unwrap();
    assert_eq!(view["session_id"], "dedicated");
    assert_eq!(view["title"], "paired task");
    assert_eq!(view["revision"], 1);
    assert!(view["activation"].is_string());
    assert!(journal.requires_activation("dedicated").unwrap());
    assert!(!journal.requires_activation("unrelated").unwrap());
}

#[test]
fn transfer_rechecks_the_actor_revision_and_activation() {
    let dir = tempfile::tempdir().unwrap();
    let journal = Journal::open(dir.path()).unwrap();
    guard(&journal);
    let first = journal
        .register_work_item("dedicated", "ws", "paired task", "deviceA")
        .unwrap();
    let id = first["id"].as_str().unwrap().to_owned();
    let activation = first["activation"].as_str().unwrap().to_owned();
    let wrong_actor = journal.transfer_work_item(&id, "dedicated", 1, "unpaired");
    assert!(wrong_actor.is_err());
    let wrong_id = journal.transfer_work_item("wrong", "dedicated", 1, "deviceB");
    assert!(wrong_id.is_err());
    let wrong_revision = journal.transfer_work_item(&id, "dedicated", 2, "deviceB");
    assert!(wrong_revision.is_err());
    let second = journal
        .transfer_work_item(&id, "dedicated", 1, "deviceB")
        .unwrap();
    assert_eq!(second["revision"], 2);
    let current = second["activation"].as_str().unwrap();
    assert_ne!(current, activation);
    let stale = journal.resolve_work_item("dedicated", &activation, "deviceA");
    assert!(stale.is_err());
    journal
        .resolve_work_item("dedicated", current, "deviceB")
        .unwrap();
}

#[test]
fn check_actor_requires_an_installed_guard() {
    let dir = tempfile::tempdir().unwrap();
    let journal = Journal::open(dir.path()).unwrap();
    let missing = journal.check_actor("dedicated", "ws", "deviceA");
    assert!(matches!(missing, Err(Error::Unavailable)));
    journal.set_work_item_guard(|_, _, digest| digest == "deviceA");
    journal.check_actor("dedicated", "ws", "deviceA").unwrap();
    let rejected = journal.check_actor("dedicated", "ws", "deviceB");
    assert!(matches!(rejected, Err(Error::UnsafeResume)));
}

#[test]
fn report_execution_binds_the_turn_and_gates_effects() {
    let dir = tempfile::tempdir().unwrap();
    let journal = Journal::open(dir.path()).unwrap();
    guard(&journal);
    let view = journal
        .register_work_item("dedicated", "ws", "paired task", "deviceA")
        .unwrap();
    let activation = view["activation"].as_str().unwrap().to_owned();
    let db = Connection::open(dir.path().join("execution-recovery.db")).unwrap();
    db.execute(
        "INSERT INTO inputs(session,submission,attempt,boot,phase,run,workspace,payload,delivered)
         VALUES('dedicated','sub',1,(SELECT boot FROM execution_owner WHERE slot=1),
                'running','run','ws',NULL,1)",
        [],
    )
    .unwrap();
    let turn = WorkItemTurn {
        session: "dedicated".into(),
        activation: activation.clone(),
        credential_digest: "deviceA".into(),
        request_id: "k1".into(),
        body_digest: "body".into(),
    };
    block_on(with_work_item_turn(Some(turn), async {
        journal
            .report_execution(&db, "dedicated", "sub", false)
            .unwrap();
    }));
    journal
        .check_work_item_execution(&db, "dedicated", "sub")
        .unwrap();
    let missing = journal.check_work_item_execution(&db, "dedicated", "missing");
    assert!(missing.is_err());
    let prior = journal
        .work_item_request("dedicated", &activation, "deviceA", "k1")
        .unwrap()
        .unwrap();
    assert_eq!(prior["submission"], "sub");
    let stale = journal.work_item_request("dedicated", "stale", "deviceA", "k1");
    assert!(stale.is_err());
    assert!(journal.admit_effect(
        "dedicated",
        "run",
        "call",
        "read",
        &json!({"file":"a"})
    ));
    let replay = journal.admit_effect(
        "dedicated",
        "run",
        "call",
        "read",
        &json!({"file":"b"}),
    );
    assert!(!replay);
}

#[test]
fn mutation_lease_blocks_transfer_until_every_clone_drops() {
    let dir = tempfile::tempdir().unwrap();
    let journal = Journal::open(dir.path()).unwrap();
    guard(&journal);
    let view = journal
        .register_work_item("dedicated", "ws", "paired task", "deviceA")
        .unwrap();
    let id = view["id"].as_str().unwrap().to_owned();
    let activation = view["activation"].as_str().unwrap().to_owned();
    let first = journal
        .acquire_mutation_lease("dedicated", &activation, "deviceA")
        .unwrap();
    let second = journal
        .acquire_mutation_lease("dedicated", &activation, "deviceA")
        .unwrap();
    let blocked = journal.transfer_work_item(&id, "dedicated", 1, "deviceA");
    assert!(blocked.is_err());
    drop(first);
    let still_blocked = journal.transfer_work_item(&id, "dedicated", 1, "deviceA");
    assert!(still_blocked.is_err());
    drop(second);
    journal
        .transfer_work_item(&id, "dedicated", 1, "deviceA")
        .unwrap();
}

#[test]
fn snapshots_lookup_by_id_or_session_without_exposing_activation() {
    let dir = tempfile::tempdir().unwrap();
    let journal = Journal::open(dir.path()).unwrap();
    guard(&journal);
    let view = journal
        .register_work_item("dedicated", "ws", "paired task", "deviceA")
        .unwrap();
    let id = view["id"].as_str().unwrap();
    let by_id = journal.work_item_by_id(id).unwrap().unwrap();
    let by_session = journal
        .work_item_snapshot("dedicated")
        .unwrap()
        .unwrap();
    assert_eq!(by_id, by_session);
    assert_eq!(by_id["session_id"], "dedicated");
    assert!(by_id.get("activation").is_none());
    assert!(journal.work_item_by_id("missing").unwrap().is_none());
    assert!(journal.work_item_snapshot("missing").unwrap().is_none());
    assert!(journal.work_item("dedicated").unwrap().is_some());
    assert!(journal.work_item("missing").unwrap().is_none());
}
