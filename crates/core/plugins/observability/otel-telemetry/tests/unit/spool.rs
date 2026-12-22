use super::*;
use crate::{
    Config,
    config::Source,
    trace::{Kind, Outcome, Run},
    wire::{OpenSpan, text},
};
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use rusqlite::params;
use std::{fs, path::Path, time::SystemTime};

const TRACE: Route = [1; 32];
const LOG: Route = [2; 32];
const METRIC: Route = [3; 32];
const ALL: Keys = Keys {
    traces: Some(TRACE),
    logs: Some(LOG),
    metrics: Some(METRIC),
};

fn open(dir: &Path, keys: Keys) -> Db {
    Db::open(dir.to_owned(), keys, Arc::default()).unwrap()
}

fn root() -> OpenSpan {
    OpenSpan::start(
        None,
        &Run {
            session: "s".into(),
            id: "r".into(),
        },
        Kind::Agent,
        SystemTime::now(),
    )
}

fn completed(span: OpenSpan) -> Batch {
    let mut batch = Batch::default();
    batch.open(span.checkpoint());
    batch.finish(span.finish(Outcome::Completed, SystemTime::now()));
    batch
}

fn next(db: &mut Db, route: Route) -> (i64, Vec<u8>) {
    let Head::Batch(id, body) = db.head(route).unwrap() else {
        panic!("missing batch")
    };
    (id, body)
}

fn routes(url: &str, secret: &str) -> Keys {
    let config = Config::from_lookup(|key| match key {
        "CODEAGENT_OTEL_ENABLED" => Some("true".into()),
        "CODEAGENT_OTEL_TRACES_ENDPOINT" => Some(url.into()),
        "CODEAGENT_OTEL_HEADERS" => Some(format!(r#"{{"Authorization":"Bearer {secret}"}}"#)),
        _ => None,
    })
    .unwrap()
    .unwrap();
    let Source::Explicit(target) = config.source else {
        panic!()
    };
    Keys::from(&Routes::build(vec![*target]))
}

#[test]
fn durable_copies_exclude_bodies_and_cannot_cross_receivers_or_credentials() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("private");
    let url = "https://example.invalid/tenant-private/v1/traces";
    let token = "confidential-bearer";
    let prompt = "private observation text";
    let original = routes(url, token);
    let key = original.traces.unwrap();
    let mut db = open(&dir, original);
    let mut batch = completed(root());
    for field in [
        "gen_ai.input.messages",
        "gen_ai.output.messages",
        "gen_ai.tool.call.arguments",
        "gen_ai.tool.call.result",
    ] {
        batch.finished[0][0].attributes.push(text(field, prompt));
    }
    db.commit(batch).unwrap();
    let (first, bytes) = next(&mut db, key);
    assert!(String::from_utf8_lossy(&bytes).contains(prompt));
    for file in fs::read_dir(&dir).unwrap() {
        let path = file.unwrap().path();
        if path.extension().unwrap() == "lock" {
            continue;
        }
        let bytes = fs::read(path).unwrap();
        for secret in [prompt, "tenant-private", token] {
            assert!(!String::from_utf8_lossy(&bytes).contains(secret));
        }
    }
    drop(db);
    for other in [
        routes(url, "rotated"),
        routes("https://example.invalid/other/v1/traces", token),
    ] {
        let mut db = open(&dir, other);
        assert!(matches!(
            db.head(other.traces.unwrap()).unwrap(),
            Head::Empty
        ));
        assert!(matches!(db.head(key).unwrap(), Head::Empty));
    }
    let mut db = open(&dir, original);
    let (id, bytes) = next(&mut db, key);
    assert_eq!(id, first);
    let payload = String::from_utf8_lossy(&bytes);
    assert!(payload.contains("codeagent.body.omitted"));
    assert!(!payload.contains(prompt));
    db.settle(key, id, None).unwrap();
    drop(db);
    assert!(matches!(
        open(&dir, original).head(key).unwrap(),
        Head::Empty
    ));
}

#[test]
fn a_live_writer_is_not_recovered_and_a_dead_lease_is_claimed_once() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("private");
    let mut a = open(&dir, ALL);
    let mut batch = Batch::default();
    batch.open(root().checkpoint());
    a.commit(batch).unwrap();
    a.commit(completed(root())).unwrap();
    let mut b = open(&dir, ALL);
    assert_ne!(a.lease.slot, b.lease.slot);
    assert!(!b.sweep(false).unwrap());
    assert!(matches!(b.head(TRACE).unwrap(), Head::Empty));
    assert_eq!(b.stats.recovered_spans.get(), 0);
    let (id, bytes) = next(&mut a, TRACE);
    drop(a);
    assert!(b.sweep(false).unwrap());
    assert_eq!(b.stats.recovered_spans.get(), 1);
    assert_eq!(next(&mut b, TRACE), (id, bytes));
    b.settle(TRACE, id, None).unwrap();
    let (id, _) = next(&mut b, TRACE);
    b.settle(TRACE, id, None).unwrap();
    assert!(!b.sweep(false).unwrap());
    assert!(matches!(b.head(TRACE).unwrap(), Head::Empty));
    assert!(matches!(open(&dir, ALL).head(LOG).unwrap(), Head::Empty));
}

#[test]
fn interrupted_transaction_cannot_split_signals_or_erase_open_spans() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("private");
    let mut db = open(&dir, ALL);
    let span = root();
    let mut batch = Batch::default();
    batch.open(span.checkpoint());
    db.commit(batch).unwrap();
    db.sql
        .execute_batch(
            "CREATE TEMP TRIGGER no_metrics BEFORE INSERT ON outbox
        WHEN NEW.signal=2 BEGIN SELECT RAISE(ABORT,'test'); END;",
        )
        .unwrap();
    let mut end = Batch::default();
    end.finish(span.finish(Outcome::Completed, SystemTime::now()));
    assert!(db.commit(end).is_err());
    assert!(matches!(db.head(TRACE).unwrap(), Head::Empty));
    assert!(matches!(db.head(LOG).unwrap(), Head::Empty));
    drop(db);
    let mut db = open(&dir, ALL);
    assert_eq!(db.stats.recovered_spans.get(), 1);
    let (_, bytes) = next(&mut db, TRACE);
    let trace = ExportTraceServiceRequest::decode(bytes.as_slice()).unwrap();
    assert!(
        trace.resource_spans[0].scope_spans[0].spans[0]
            .attributes
            .contains(&text("codeagent.outcome", "unknown"))
    );
    assert!(matches!(db.head(METRIC).unwrap(), Head::Empty));
}

#[test]
fn per_signal_capacity_expiry_and_retry_deadline_survive_reopening() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("private");
    let mut db = open(&dir, ALL);
    db.commit(completed(root())).unwrap();
    let (id, _) = next(&mut db, METRIC);
    db.settle(METRIC, id, Some(Duration::from_secs(300)))
        .unwrap();
    let (old, _) = next(&mut db, TRACE);
    db.sql
        .execute("UPDATE outbox SET created=0 WHERE route=?", [LOG])
        .unwrap();
    db.sql
        .execute(
            "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<8192)
        INSERT INTO outbox(owner,signal,route,created,body) SELECT ?,1,?,?,x'ff' FROM n",
            params![db.lease.slot, TRACE, crate::signals::now()],
        )
        .unwrap();
    drop(db);
    let mut db = open(&dir, ALL);
    assert_eq!(db.stats.evicted_batches.get(), 2);
    assert_ne!(next(&mut db, TRACE).0, old);
    assert!(matches!(db.head(LOG).unwrap(), Head::Empty));
    assert!(matches!(db.head(METRIC).unwrap(),Head::Wait(wait) if wait>Duration::from_secs(250)));
    let (count, size): (i64, i64) = db
        .sql
        .query_row("SELECT batches,bytes FROM usage WHERE signal=1", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!((count, size), (8192, 8192));
}

#[test]
fn a_single_large_settlement_is_split_into_bounded_otlp_requests() {
    let tmp = tempfile::tempdir().unwrap();
    let mut db = open(&tmp.path().join("private"), ALL);
    let mut batch = Batch::default();
    for _ in 0..129 {
        let span = root();
        batch.open(span.checkpoint());
        batch.finish(span.finish(Outcome::Completed, SystemTime::now()));
    }
    assert!(batch.full());
    db.commit(batch).unwrap();
    for size in [64, 64, 1] {
        let (id, bytes) = next(&mut db, TRACE);
        let trace = ExportTraceServiceRequest::decode(bytes.as_slice()).unwrap();
        assert_eq!(trace.resource_spans[0].scope_spans[0].spans.len(), size);
        db.settle(TRACE, id, None).unwrap();
    }
    assert!(matches!(db.head(TRACE).unwrap(), Head::Empty));
}

#[test]
fn recovery_reclaims_multiple_pages_and_skips_expired_checkpoints() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("private");
    let mut db = open(&dir, ALL);
    let mut batch = Batch::default();
    for _ in 0..129 {
        batch.open(root().checkpoint());
    }
    batch.open(
        OpenSpan::start(
            None,
            &Run {
                session: "expired".into(),
                id: "old".into(),
            },
            Kind::Agent,
            std::time::UNIX_EPOCH,
        )
        .checkpoint(),
    );
    db.commit(batch).unwrap();
    drop(db);
    let mut db = open(&dir, ALL);
    assert_eq!(db.stats.recovered_spans.get(), 129);
    for size in [64, 64, 1] {
        let (id, bytes) = next(&mut db, TRACE);
        let trace = ExportTraceServiceRequest::decode(bytes.as_slice()).unwrap();
        assert_eq!(trace.resource_spans[0].scope_spans[0].spans.len(), size);
        db.settle(TRACE, id, None).unwrap();
    }
    assert!(matches!(db.head(TRACE).unwrap(), Head::Empty));
    assert!(matches!(db.head(METRIC).unwrap(), Head::Empty));
    drop(db);
    let db = open(&dir, ALL);
    assert_eq!(db.stats.recovered_spans.get(), 0);
}
