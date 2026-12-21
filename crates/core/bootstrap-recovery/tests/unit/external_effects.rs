use super::*;
use mcp_contracts::{McpScope, McpServerEntry, McpTransportConfig};

fn rule() -> Value {
    json!({"server":"ledger","tool":"increment","authority":"bank-v1","retry":true})
}

fn setup() -> (tempfile::TempDir, Journal, Pending) {
    let root = tempfile::tempdir().unwrap();
    let config = json!({"recovery":{"mcp_receipts":[rule()]}});
    std::fs::write(root.path().join("host.json"), config.to_string()).unwrap();
    let journal = Journal::open(root.path()).unwrap();
    journal
        .transaction(|db| {
            db.execute(
                "INSERT INTO inputs(session,submission,attempt,boot,phase,run,workspace,delivered)
            VALUES('session','sub',1,?,'running','run','ws',1)",
                [&journal.boot],
            )
            .unwrap();
            db.execute(
                "INSERT INTO evidence VALUES('session','sub',1,'run','call','started')",
                [],
            )
            .unwrap();
            Ok(())
        })
        .unwrap();
    let entry = McpServerEntry {
        name: "ledger".into(),
        scope: McpScope::Local,
        origin: None,
        transport: McpTransportConfig::Stdio {
            command: "ledger".into(),
            args: vec![],
            env: Default::default(),
        },
        tool_overrides: vec![],
        declared_enabled: None,
        call_timeout_ms: None,
        needs_auth: false,
        config_path: None,
    };
    let provider = Provider {
        entry: &entry,
        authority: "bank-v1".into(),
        tool: "increment".into(),
        schema: json!({}),
        idempotent: true,
    };
    let register = || {
        journal.prepare(
            "session",
            "run",
            "call",
            &provider,
            &json!({"value":"private"}),
        )
    };
    let op = register().unwrap().unwrap();
    assert!(register().is_err(), "duplicate dispatch minted a new key");
    let e = Pending {
        call: "call".into(),
        server: "ledger".into(),
        op,
        state: "pending".into(),
        retry: true,
        binding: binding(&provider),
    };
    (root, journal, e)
}

#[test]
fn retry_has_one_winner_across_threads_and_crashes() {
    let (root, old, mut effect) = setup();
    let j = Journal::open(root.path()).unwrap();
    assert!(!old.reserve_retry(&effect, "ws"));
    assert!(!j.reserve_retry(&effect, "other"));
    std::thread::scope(|s| {
        let workers: Vec<_> = (0..16)
            .map(|_| s.spawn(|| j.reserve_retry(&effect, "ws")))
            .collect();
        assert_eq!(
            workers
                .into_iter()
                .filter_map(|t| t.join().unwrap().then_some(()))
                .count(),
            1
        );
    });
    let new = Journal::open(root.path()).unwrap();
    assert!(!new.reserve_retry(&effect, "ws"));
    effect.state = "retrying".into();
    assert!(
        j.finish_effect(&effect, Outcome::Completed("stale".into()))
            .is_err()
    );
    new.finish_effect(&effect, Outcome::Completed("count=1".into()))
        .unwrap();
    new.finish_effect(&effect, Outcome::Unknown).unwrap();
    assert!(new.candidates().unwrap().is_empty());
    let db = new.db.lock().unwrap();
    assert_eq!(inspect(&db, "ws").unwrap()[0]["output"], "count=1");
    assert!(inspect(&db, "other").unwrap().is_empty());
    db.execute("UPDATE inputs SET phase='cancelled'", [])
        .unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM external_effects", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn unrelated_pause_does_not_veto_a_verified_retry_but_an_unresolved_write_does() {
    for unresolved in [true, false] {
        let (root, _, effect) = setup();
        let j = Journal::open(root.path()).unwrap();
        let db = j.db.lock().unwrap();
        db.execute(
            "INSERT INTO inputs(session,submission,attempt,boot,phase,run,workspace,delivered)
            VALUES('other','task',1,'old','needs_review','r','ws',1)",
            [],
        )
        .unwrap();
        if unresolved {
            db.execute(
                "INSERT INTO evidence VALUES('other','task',1,'r','write','unknown')",
                [],
            )
            .unwrap();
        }
        drop(db);
        assert_eq!(j.reserve_retry(&effect, "ws"), !unresolved);
    }
}

#[test]
fn stale_identity_expired_or_revoked_work_never_retries() {
    for sql in [
        "INSERT INTO evidence VALUES('session','sub',1,'run','other','started')",
        "UPDATE inputs SET attempt=2",
        "UPDATE external_effects SET principal='different'",
        "UPDATE inputs SET phase='needs_review'",
        "UPDATE inputs SET run='other'",
        "UPDATE inputs SET created=unixepoch()-1801",
        "UPDATE inputs SET created=unixepoch()+600",
        "UPDATE evidence SET state='unknown'",
        "UPDATE external_effects SET binding='replaced'",
        "UPDATE external_effects SET retry=0",
        "INSERT INTO device_admission VALUES('session','sub','local-user','digest')",
        "INSERT INTO local_work_items VALUES('id','session','ws','item',1,'activation','digest','boot')",
    ] {
        let (root, _, effect) = setup();
        let j = Journal::open(root.path()).unwrap();
        j.db.lock().unwrap().execute(sql, []).unwrap();
        assert!(!j.reserve_retry(&effect, "ws"), "{sql}");
    }
}

#[test]
fn duplicate_or_ambiguous_policies_are_invalid() {
    for rules in [
        json!([rule(), rule()]),
        json!([{"server":"s","tool":"t","authority":""}]),
        json!([{"server":"s","tool":"t","authority":"a","retry":"true"}]),
    ] {
        assert!(External::parse(&json!({"recovery":{"mcp_receipts":rules}})).is_err());
    }
}
