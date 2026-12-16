//! 使用相互独立的 Session 测量默认计数阈值和字节阈值的快照生成。

use super::{
    fixture::{self, Admission, Fixture, Payload, Session},
    summarize,
};
use codeagent_plugin_configuration_and_feature_flags::Profile;
use codeagent_plugin_session_management::storage::{
    AdmissionOutcome, SnapshotTrigger, TurnVersion,
};
use serde_json::{Value, json};
use std::time::Instant;

const SNAPSHOT_SCHEMA: &str = "v1";
const SAMPLES: usize = 6;
const PAST_MESSAGES: usize = 64;
const ACTIVE_TURNS: usize = 4;
const COUNT_PAYLOAD_BYTES: usize = 128;
const BYTES_CASE_FACTS: usize = 8;

pub(super) fn measure() -> Value {
    let policy = Profile::default().storage;
    let fact_threshold: usize = policy.snapshot_fact_threshold.try_into().unwrap();
    let byte_threshold: usize = policy.snapshot_size_threshold_bytes.try_into().unwrap();
    let count_bytes = fact_threshold.checked_mul(COUNT_PAYLOAD_BYTES).unwrap();
    assert!(count_bytes < byte_threshold);
    assert!(BYTES_CASE_FACTS < fact_threshold);
    let bytes_per_fact = byte_threshold / BYTES_CASE_FACTS;
    let final_fact_bytes = byte_threshold - (BYTES_CASE_FACTS - 1) * bytes_per_fact;
    json!({
        "configured_fact_threshold": fact_threshold,
        "configured_payload_byte_threshold": byte_threshold,
        "fact_count": sample(fact_threshold, COUNT_PAYLOAD_BYTES, COUNT_PAYLOAD_BYTES),
        "payload_bytes": sample(BYTES_CASE_FACTS, bytes_per_fact, final_fact_bytes),
    })
}

fn sample(facts: usize, body_bytes: usize, last_bytes: usize) -> Value {
    let fixture = Fixture::open();
    let body = Payload::with_size(body_bytes);
    let last = Payload::with_size(last_bytes);
    let input = Payload::with_size(1024);
    let mut durations = Vec::with_capacity(SAMPLES);
    let mut artifact_sizes = Vec::with_capacity(SAMPLES);
    for sample in 0..SAMPLES {
        let session = fixture.session(format!("snapshot-{sample}"));
        seed_projection(&fixture, &session, &input);
        // 起始快照覆盖夹具中的历史事实。新增事实单独计算默认阈值。
        let initial = fixture
            .store
            .capture_snapshot(
                &session.id,
                &format!("{}:base", session.id),
                SNAPSHOT_SCHEMA,
                SnapshotTrigger::Backup,
                &fixture.now,
            )
            .unwrap()
            .unwrap();
        for index in 1..facts {
            fixture::append(
                &fixture,
                &session,
                &format!("{}:fact:{index}", session.id),
                &body,
            );
        }
        let target = format!("{}:new", session.id);
        assert!(
            fixture
                .store
                .capture_snapshot(
                    &session.id,
                    &target,
                    SNAPSHOT_SCHEMA,
                    SnapshotTrigger::Threshold,
                    &fixture.now
                )
                .unwrap()
                .is_none()
        );
        let final_event = format!("{}:fact:{facts}", session.id);
        fixture::append(&fixture, &session, &final_event, &last);

        // 只计量阈值达到后的生产路径，排除之前的消息、事件写入和最终校验读取。
        let began = Instant::now();
        let snapshot = fixture
            .store
            .capture_snapshot(
                &session.id,
                &target,
                SNAPSHOT_SCHEMA,
                SnapshotTrigger::Threshold,
                &fixture.now,
            )
            .unwrap()
            .unwrap();
        durations.push(began.elapsed());
        artifact_sizes.push(snapshot.snapshot_json.len());
        assert_eq!(
            snapshot.last_sequence,
            initial.last_sequence + i64::try_from(facts).unwrap()
        );
        let verified = fixture
            .store
            .latest_compatible_snapshot(&session.id, SNAPSHOT_SCHEMA)
            .unwrap()
            .unwrap();
        assert_eq!(verified.snapshot_id, target);
        assert_eq!(verified.snapshot_digest, snapshot.snapshot_digest);
        let projection: Value = serde_json::from_str(&verified.snapshot_json).unwrap();
        assert_eq!(projection["last_event_id"], final_event);
        assert_eq!(
            projection["messages"].as_array().unwrap().len(),
            PAST_MESSAGES + ACTIVE_TURNS
        );
        assert_eq!(
            projection["active_turns"].as_array().unwrap().len(),
            ACTIVE_TURNS
        );
    }
    json!({
        "trigger_fact_count": facts,
        "trigger_payload_bytes": (facts - 1) * body.json.len() + last.json.len(),
        "projected_messages": PAST_MESSAGES + ACTIVE_TURNS,
        "projected_active_turns": ACTIVE_TURNS,
        "capture_ms": summarize(durations),
        "snapshot_json_bytes": artifact_sizes,
        "files": fixture.file_sizes(),
    })
}

fn seed_projection(fixture: &Fixture, session: &Session, input: &Payload) {
    for sample in 0..PAST_MESSAGES {
        fixture
            .store
            .create_message(
                &format!("{}:history:{sample}", session.id),
                &session.id,
                &session.branch,
                None,
                "assistant",
                Some(&input.json),
                &input.digest,
                &fixture.now,
            )
            .unwrap();
    }
    for index in 0..ACTIVE_TURNS {
        let command = Admission::new(session, index);
        let state = if index == 0 {
            TurnVersion {
                state: "Running",
                version: 2,
            }
        } else {
            TurnVersion {
                state: "Admitted",
                version: 1,
            }
        };
        let outcome = fixture
            .store
            .admit_local_turn(command.command(input, &fixture.now), state, "{}", None)
            .unwrap();
        assert!(matches!(outcome, AdmissionOutcome::Committed(_)));
    }
}
