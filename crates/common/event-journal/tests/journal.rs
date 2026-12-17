use agent_event_journal::{EventJournal, EventView, JournalError, JournalOptions};
use core_contracts::sse_event::EventAppendInput;
use std::{fs::OpenOptions, io::Write};
use tempfile::TempDir;

fn input(text: &str) -> EventAppendInput {
    EventAppendInput::new(
        "message.part.delta",
        Some("session-without-sql-row".into()),
        serde_json::json!({"text": text}),
    )
}

fn now() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64
}

#[test]
fn standard_envelope_is_stable_across_retry_restart_and_legacy_replay() {
    let directory = TempDir::new().unwrap();
    let options = JournalOptions::new(directory.path().into());
    let journal = EventJournal::open(options.clone()).unwrap();
    journal
        .append(Some("/a".into()), "envelope".into(), now(), input("hello"))
        .unwrap();
    let record = journal
        .read(&EventView::global(None), 0, 1)
        .unwrap()
        .records
        .remove(0);
    let event = record.public_event().unwrap();
    assert_eq!(event.uuid.len(), 36);
    assert_eq!(&event.uuid[14..15], "7");
    assert_eq!(event.timestamp.len(), 24);
    assert_eq!(event.properties, serde_json::json!({"text": "hello"}));
    assert_eq!(event.session_id.as_deref(), Some("session-without-sql-row"));
    assert_eq!(event.workspace.as_deref(), Some("/a"));
    let retry = journal
        .append(Some("/a".into()), "envelope".into(), now(), input("hello"))
        .unwrap();
    assert_eq!(retry.event.id, record.event.id);
    assert_eq!(journal.position(), 1);
    drop(journal);
    let journal = EventJournal::open(options).unwrap();
    let replayed = journal
        .read(&EventView::global(None), 0, 1)
        .unwrap()
        .records
        .remove(0);
    assert_eq!(replayed.public_event().unwrap(), event);
    let mut legacy_json = serde_json::to_value(replayed).unwrap();
    legacy_json.as_object_mut().unwrap().remove("envelope");
    let legacy: agent_event_journal::JournalRecord = serde_json::from_value(legacy_json).unwrap();
    assert_eq!(
        legacy.public_event().unwrap(),
        legacy.public_event().unwrap()
    );
    assert_eq!(legacy.public_event().unwrap().properties, event.properties);
}

#[test]
fn provided_envelope_preserves_metadata_and_rejects_internal_or_spoofed_workspace() {
    use core_contracts::sse_event::{EnvelopeVisibility, PublicEventEnvelope};
    let journal = EventJournal::temporary().unwrap();
    let envelope = PublicEventEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21",
        "agent-runtime/loop.tool_call_completed",
        "2026-12-08T02:08:00.407Z",
        serde_json::json!({"tool": "read", "session_id": "s"}),
    )
    .with_visibility(EnvelopeVisibility::Public)
    .with_source("agent-runtime")
    .with_session_id("s")
    .with_workspace("/a")
    .with_tags(std::collections::BTreeMap::from([(
        "channel".into(),
        "primary".into(),
    )]));
    journal
        .append(
            Some("/a".into()),
            "provided".into(),
            now(),
            EventAppendInput::from_envelope(envelope.clone()),
        )
        .unwrap();
    let output = journal
        .read(&EventView::global(None), 0, 1)
        .unwrap()
        .records[0]
        .public_event()
        .unwrap();
    assert_eq!(output, envelope);
    let mut invalid = envelope.clone();
    invalid.visibility = EnvelopeVisibility::Internal;
    assert!(
        journal
            .append(
                Some("/a".into()),
                "internal".into(),
                now(),
                EventAppendInput::from_envelope(invalid)
            )
            .is_err()
    );
    assert!(
        journal
            .append(
                Some("/b".into()),
                "spoof".into(),
                now(),
                EventAppendInput::from_envelope(envelope)
            )
            .is_err()
    );
    assert_eq!(journal.position(), 1);
}

#[test]
fn large_properties_are_stored_once_and_restored_with_all_metadata() {
    use core_contracts::sse_event::{EnvelopeVisibility, PublicEventEnvelope};
    let directory = TempDir::new().unwrap();
    let options = JournalOptions::new(directory.path().into());
    let journal = EventJournal::open(options.clone()).unwrap();
    let envelope = PublicEventEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21",
        "agent-runtime/loop.tool_call_completed",
        "2026-12-08T02:08:00.407Z",
        serde_json::json!({"text": "x".repeat(1_050_000)}),
    )
    .with_visibility(EnvelopeVisibility::Public)
    .with_source("agent-runtime")
    .with_session_id("s")
    .with_workspace("/a")
    .with_tags(std::collections::BTreeMap::from([(
        "channel".into(),
        "primary".into(),
    )]));
    journal
        .append(
            Some("/a".into()),
            "large-envelope".into(),
            now(),
            EventAppendInput::from_envelope(envelope.clone()),
        )
        .unwrap();
    let record = journal
        .read(&EventView::global(None), 0, 1)
        .unwrap()
        .records
        .remove(0);
    let mut stored = serde_json::to_value(record).unwrap();
    assert!(stored["envelope"].get("properties").is_none());
    assert_eq!(stored["event"]["payload"], envelope.properties);
    assert!(serde_json::to_vec(&stored).unwrap().len() < 1_060_000);
    let restored: agent_event_journal::JournalRecord =
        serde_json::from_value(stored.clone()).unwrap();
    assert_eq!(restored.public_event().unwrap(), envelope);
    stored["envelope"] = serde_json::to_value(&envelope).unwrap();
    let earlier_format: agent_event_journal::JournalRecord =
        serde_json::from_value(stored).unwrap();
    assert_eq!(earlier_format.public_event().unwrap(), envelope);
    drop(journal);
    let reopened = EventJournal::open(options).unwrap();
    assert_eq!(
        reopened
            .read(&EventView::global(None), 0, 1)
            .unwrap()
            .records[0]
            .public_event()
            .unwrap(),
        envelope
    );
}

#[test]
fn accepted_delta_survives_restart_with_stable_identity_and_cursor() {
    let directory = TempDir::new().unwrap();
    let options = JournalOptions::new(directory.path().into());
    let view = EventView::workspace("/a".into());
    let journal = EventJournal::open(options.clone()).unwrap();
    let cursor = journal.cursor(&view, 0);
    let receipt = journal
        .append(
            Some("/a".into()),
            "attempt-1:delta:1".into(),
            now(),
            input("hello"),
        )
        .unwrap();
    drop(journal);
    let reopened = EventJournal::open(options).unwrap();
    let after = reopened.resolve_cursor(&view, &cursor).unwrap();
    let page = reopened.read(&view, after, 64).unwrap();
    assert_eq!(page.records.len(), 1);
    assert_eq!(page.records[0].event.id, receipt.event.id);
    assert_eq!(page.records[0].event.payload["text"], "hello");
    assert_eq!(
        reopened
            .append(
                Some("/a".into()),
                "attempt-1:delta:1".into(),
                now(),
                input("hello")
            )
            .unwrap()
            .event
            .id,
        receipt.event.id
    );
    assert_eq!(reopened.position(), 1);
}

#[test]
fn workspace_views_are_isolated_and_cursor_cannot_change_views() {
    let directory = TempDir::new().unwrap();
    let journal = EventJournal::open(JournalOptions::new(directory.path().into())).unwrap();
    for workspace in ["/a", "/b"] {
        journal
            .append(
                Some(workspace.into()),
                workspace.into(),
                now(),
                input(workspace),
            )
            .unwrap();
    }
    let instance = EventView::workspace("/a".into());
    assert_eq!(journal.read(&instance, 0, 64).unwrap().records.len(), 1);
    assert_eq!(
        journal
            .read(&EventView::global(None), 0, 64)
            .unwrap()
            .records
            .len(),
        2
    );
    assert_eq!(
        journal
            .read(&EventView::global(Some("/a".into())), 0, 64)
            .unwrap()
            .records
            .len(),
        1
    );
    let cursor = journal.cursor(&instance, 1);
    assert!(matches!(
        journal.resolve_cursor(&EventView::workspace("/b".into()), &cursor),
        Err(JournalError::CursorMismatch)
    ));
    assert!(matches!(
        journal.resolve_cursor(&EventView::global(Some("/a".into())), &cursor),
        Err(JournalError::CursorMismatch)
    ));
}

#[test]
fn publication_conflict_and_missing_origin_fail_without_appending() {
    let directory = TempDir::new().unwrap();
    let journal = EventJournal::open(JournalOptions::new(directory.path().into())).unwrap();
    journal
        .append(Some("/a".into()), "same-key".into(), now(), input("first"))
        .unwrap();
    assert!(matches!(
        journal.append(
            Some("/a".into()),
            "same-key".into(),
            now(),
            input("changed")
        ),
        Err(JournalError::PublicationConflict)
    ));
    assert!(matches!(
        journal.append(None, "unbound".into(), now(), input("missing")),
        Err(JournalError::InvalidPublication)
    ));
    assert!(matches!(
        journal.append(
            Some("/a".into()),
            "expired".into(),
            now() - 100_000_000_000_000,
            input("old")
        ),
        Err(JournalError::PublicationExpired)
    ));
    assert_eq!(journal.position(), 1);
}

#[test]
fn partial_tail_is_recovered_but_committed_corruption_is_rejected() {
    let directory = TempDir::new().unwrap();
    let options = JournalOptions::new(directory.path().into());
    let journal = EventJournal::open(options.clone()).unwrap();
    journal
        .append(Some("/a".into()), "one".into(), now(), input("one"))
        .unwrap();
    drop(journal);
    let segment = std::fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.extension()
                .is_some_and(|extension| extension == "events")
        })
        .unwrap();
    let committed = std::fs::metadata(&segment).unwrap().len();
    OpenOptions::new()
        .append(true)
        .open(&segment)
        .unwrap()
        .write_all(&[12, 0, 0])
        .unwrap();
    let recovered = EventJournal::open(options.clone()).unwrap();
    assert_eq!(recovered.position(), 1);
    assert_eq!(std::fs::metadata(&segment).unwrap().len(), committed);
    drop(recovered);
    let mut bytes = std::fs::read(&segment).unwrap();
    bytes[40] ^= 1;
    std::fs::write(&segment, bytes).unwrap();
    assert!(matches!(
        EventJournal::open(options),
        Err(JournalError::Corrupt)
    ));
}

#[test]
fn retention_expires_old_cursors_and_slow_readers_do_not_need_broadcast_payloads() {
    let directory = TempDir::new().unwrap();
    let mut options = JournalOptions::new(directory.path().into());
    options.max_bytes = 3000;
    options.segment_bytes = 1000;
    let journal = EventJournal::open(options.clone()).unwrap();
    let view = EventView::workspace("/a".into());
    let mut progress = journal.subscribe(&view);
    let old = journal.cursor(&view, 0);
    for sequence in 1..=20 {
        journal
            .append(
                Some("/a".into()),
                format!("delta-{sequence}"),
                now(),
                input(&"x".repeat(100)),
            )
            .unwrap();
    }
    assert!(progress.has_changed().unwrap());
    assert_eq!(*progress.borrow_and_update(), 20);
    assert!(matches!(
        journal.resolve_cursor(&view, &old),
        Err(JournalError::HistoryExpired)
    ));
    assert_eq!(
        journal.read(&view, 19, 64).unwrap().records[0]
            .event
            .sequence,
        20
    );
    drop(journal);
    let reopened = EventJournal::open(options).unwrap();
    assert_eq!(reopened.position(), 20);
    assert!(matches!(
        reopened.resolve_cursor(&view, &old),
        Err(JournalError::HistoryExpired)
    ));
}

#[test]
fn only_one_writer_can_open_a_journal() {
    let directory = TempDir::new().unwrap();
    let options = JournalOptions::new(directory.path().into());
    let journal = EventJournal::open(options.clone()).unwrap();
    assert!(EventJournal::open(options.clone()).is_err());
    drop(journal);
    assert!(EventJournal::open(options).is_ok());
}

#[test]
fn capacity_eviction_rejects_a_retry_even_after_restart() {
    let directory = TempDir::new().unwrap();
    let mut options = JournalOptions::new(directory.path().into());
    options.max_bytes = 2400;
    options.segment_bytes = 800;
    let journal = EventJournal::open(options.clone()).unwrap();
    let issued = now();
    journal
        .append(Some("/a".into()), "old".into(), issued, input("first"))
        .unwrap();
    for sequence in 0..12 {
        journal
            .append(
                Some("/a".into()),
                format!("new-{sequence}"),
                now(),
                input(&"x".repeat(100)),
            )
            .unwrap();
    }
    assert!(matches!(
        journal.append(Some("/a".into()), "old".into(), issued, input("first")),
        Err(JournalError::PublicationExpired)
    ));
    drop(journal);
    let reopened = EventJournal::open(options).unwrap();
    assert!(matches!(
        reopened.append(Some("/a".into()), "old".into(), issued, input("first")),
        Err(JournalError::PublicationExpired)
    ));
    assert_eq!(reopened.position(), 13);
}

#[test]
fn invalid_unfiltered_instance_view_cannot_read_global_events() {
    let journal = EventJournal::temporary().unwrap();
    assert!(matches!(
        journal.read(
            &EventView {
                global: false,
                workspace: None
            },
            0,
            64
        ),
        Err(JournalError::InvalidPublication)
    ));
}

#[test]
fn record_limit_bounds_the_index_and_expires_evicted_cursors() {
    let directory = TempDir::new().unwrap();
    let mut options = JournalOptions::new(directory.path().into());
    options.max_records = 3;
    let journal = EventJournal::open(options.clone()).unwrap();
    let view = EventView::workspace("/a".into());
    let cursor = journal.cursor(&view, 0);
    for sequence in 0..8 {
        journal
            .append(
                Some("/a".into()),
                sequence.to_string(),
                now(),
                input("delta"),
            )
            .unwrap();
    }
    assert!(matches!(
        journal.resolve_cursor(&view, &cursor),
        Err(JournalError::HistoryExpired)
    ));
    let last = journal.read(&view, 7, 64).unwrap().records[0]
        .event
        .id
        .clone();
    drop(journal);
    let reopened = EventJournal::open(options).unwrap();
    assert_eq!(reopened.position(), 8);
    assert_eq!(
        reopened.read(&view, 7, 64).unwrap().records[0].event.id,
        last
    );
}

#[test]
fn record_eviction_keeps_each_workspace_index_independent() {
    let directory = TempDir::new().unwrap();
    let mut options = JournalOptions::new(directory.path().into());
    options.max_records = 3;
    options.segment_bytes = 200;
    let journal = EventJournal::open(options.clone()).unwrap();
    let view_a = EventView::workspace("/a".into());
    let view_b = EventView::workspace("/b".into());
    let old_issued = now();
    for sequence in 0..6 {
        let workspace = if sequence % 2 == 0 { "/a" } else { "/b" };
        let issued = if sequence == 0 { old_issued } else { now() };
        journal
            .append(
                Some(workspace.into()),
                sequence.to_string(),
                issued,
                input("delta"),
            )
            .unwrap();
    }
    assert_eq!(journal.position(), 6);
    assert_eq!(journal.read(&view_a, 3, 64).unwrap().records.len(), 1);
    assert_eq!(journal.read(&view_b, 3, 64).unwrap().records.len(), 2);
    assert!(matches!(
        journal.append(Some("/a".into()), "0".into(), old_issued, input("delta")),
        Err(JournalError::PublicationExpired)
    ));
    drop(journal);
    let reopened = EventJournal::open(options).unwrap();
    assert_eq!(reopened.read(&view_a, 3, 64).unwrap().records.len(), 1);
    assert_eq!(reopened.read(&view_b, 3, 64).unwrap().records.len(), 2);
}

#[test]
fn failed_rotation_never_acknowledges_or_reuses_the_writer() {
    let directory = TempDir::new().unwrap();
    let mut options = JournalOptions::new(directory.path().into());
    options.segment_bytes = 1;
    let journal = EventJournal::open(options).unwrap();
    journal
        .append(Some("/a".into()), "first".into(), now(), input("one"))
        .unwrap();
    let obstruction = directory.path().join("00000000000000000002.events");
    std::fs::create_dir(&obstruction).unwrap();
    assert!(
        journal
            .append(Some("/a".into()), "second".into(), now(), input("two"))
            .is_err()
    );
    assert_eq!(journal.position(), 1);
    std::fs::remove_dir(obstruction).unwrap();
    assert!(
        journal
            .append(Some("/a".into()), "third".into(), now(), input("three"))
            .is_err()
    );
    assert_eq!(journal.position(), 1);
}

#[test]
fn process_crash_writer() {
    let Some(directory) = std::env::var_os("CODEAGENT_SSE_CRASH_FIXTURE") else {
        return;
    };
    let directory = std::path::PathBuf::from(directory);
    let journal = EventJournal::open(JournalOptions::new(directory.join("events"))).unwrap();
    let receipt = journal
        .append(
            Some("/a".into()),
            "crash-delta".into(),
            now(),
            input("persisted delta"),
        )
        .unwrap();
    std::fs::write(
        directory.join("accepted.json"),
        serde_json::to_vec(&receipt.event).unwrap(),
    )
    .unwrap();
    loop {
        std::thread::park();
    }
}

#[test]
fn acknowledged_delta_survives_forced_process_termination() {
    let directory = TempDir::new().unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "process_crash_writer", "--nocapture"])
        .env("CODEAGENT_SSE_CRASH_FIXTURE", directory.path())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let accepted = directory.path().join("accepted.json");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !accepted.exists() && std::time::Instant::now() < deadline {
        if child.try_wait().unwrap().is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let _ = child.kill();
    child.wait().unwrap();
    let receipt: core_contracts::sse_event::ServerEvent =
        serde_json::from_slice(&std::fs::read(accepted).unwrap()).unwrap();
    let journal = EventJournal::open(JournalOptions::new(directory.path().join("events"))).unwrap();
    let page = journal
        .read(&EventView::workspace("/a".into()), 0, 64)
        .unwrap();
    assert_eq!(page.records.len(), 1);
    assert_eq!(page.records[0].event.id, receipt.id);
    assert_eq!(page.records[0].event.sequence, receipt.sequence);
    assert_eq!(page.records[0].event.payload, receipt.payload);
}

fn batch(text: &str, key: &str) -> agent_event_journal::BatchAppend {
    agent_event_journal::BatchAppend {
        workspace: Some("/a".into()),
        publication_key: key.into(),
        issued_at: now(),
        input: input(text),
    }
}

#[test]
fn batch_append_assigns_sequential_sequences_and_advances_watermark_once() {
    let directory = TempDir::new().unwrap();
    let journal = EventJournal::open(JournalOptions::new(directory.path().into())).unwrap();
    let requests: Vec<_> = (0..5).map(|index| batch(&format!("t{index}"), &format!("k{index}"))).collect();
    let results = journal.append_batch(requests);
    for result in &results {
        if let Err(error) = result {
            panic!("batch error: {error:?}");
        }
    }
    let sequences: Vec<u64> = results
        .iter()
        .map(|result| result.as_ref().unwrap().event.sequence)
        .collect();
    assert_eq!(sequences, vec![1, 2, 3, 4, 5]);
    assert_eq!(journal.position(), 5);
    let page = journal.read(&EventView::global(None), 0, 64).unwrap();
    assert_eq!(page.records.len(), 5);
    assert_eq!(page.records[2].event.payload["text"], "t2");
}

#[test]
fn batch_append_deduplicates_repeated_keys_inside_one_batch() {
    let directory = TempDir::new().unwrap();
    let journal = EventJournal::open(JournalOptions::new(directory.path().into())).unwrap();
    let first = batch("same", "key");
    let second = batch("same", "key");
    let conflicting = batch("other", "key");
    let results = journal.append_batch(vec![first, second, conflicting]);
    assert_eq!(journal.position(), 1);
    assert!(results[0].as_ref().unwrap().event.sequence == 1);
    // 同键同摘要：与首条共命运，回执指向同一条记录。
    assert_eq!(
        results[1].as_ref().unwrap().event.id,
        results[0].as_ref().unwrap().event.id
    );
    // 同键不同摘要：冲突。
    assert!(matches!(
        results[2],
        Err(JournalError::PublicationConflict)
    ));
}

#[test]
fn batch_append_isolates_invalid_requests() {
    let directory = TempDir::new().unwrap();
    let journal = EventJournal::open(JournalOptions::new(directory.path().into())).unwrap();
    let mut broken = batch("bad", "broken");
    broken.input.payload = serde_json::Value::String("not-an-object".into());
    let valid = batch("good", "valid");
    let results = journal.append_batch(vec![broken, valid]);
    assert!(matches!(results[0], Err(JournalError::InvalidPublication)));
    assert!(results[1].is_ok());
    assert_eq!(journal.position(), 1);
    let page = journal.read(&EventView::global(None), 0, 8).unwrap();
    assert_eq!(page.records[0].event.payload["text"], "good");
}

#[test]
fn batch_retry_hits_return_existing_receipts_without_new_records() {
    let directory = TempDir::new().unwrap();
    let journal = EventJournal::open(JournalOptions::new(directory.path().into())).unwrap();
    journal
        .append_batch(vec![batch("first", "retry-key")])
        .pop()
        .unwrap()
        .unwrap();
    let results = journal.append_batch(vec![batch("first", "retry-key"), batch("next", "next-key")]);
    assert!(results[0].is_ok());
    assert_eq!(results[0].as_ref().unwrap().event.sequence, 1);
    assert_eq!(results[1].as_ref().unwrap().event.sequence, 2);
    assert_eq!(journal.position(), 2);
}

/// 全局发的信封进程记录对每个工作区视图可见；旧式进程记录保持只进全局流。
#[test]
fn envelope_process_records_are_visible_to_workspace_views() {
    let directory = TempDir::new().unwrap();
    let journal = EventJournal::open(JournalOptions::new(directory.path().into())).unwrap();
    journal
        .append(
            None,
            "legacy:process".into(),
            now(),
            EventAppendInput::new("legacy.process.event", None, serde_json::json!({"n": 1})),
        )
        .unwrap();
    let envelope = core_contracts::sse_event::PublicEventEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21",
        "global.envelope.event",
        "2026-12-17T00:00:00.000Z",
        serde_json::json!({"n": 2}),
    )
    .with_visibility(core_contracts::sse_event::EnvelopeVisibility::Public);
    journal
        .append(
            None,
            "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21".into(),
            now(),
            EventAppendInput::from_envelope(envelope),
        )
        .unwrap();
    journal
        .append(
            Some("/w".into()),
            "scoped:3".into(),
            now(),
            EventAppendInput::new("scoped.event", Some("s".into()), serde_json::json!({"n": 3})),
        )
        .unwrap();
    let workspace_records = journal
        .read(&EventView::workspace("/w".into()), 0, 64)
        .unwrap()
        .records;
    let types: Vec<&str> = workspace_records
        .iter()
        .map(|record| record.event.event_type.as_str())
        .collect();
    assert_eq!(types, vec!["global.envelope.event", "scoped.event"]);
    let global_records = journal
        .read(&EventView::global(None), 0, 64)
        .unwrap()
        .records;
    assert_eq!(global_records.len(), 3);
}
