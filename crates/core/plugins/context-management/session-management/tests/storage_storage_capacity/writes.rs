//! 测量事件追加和应用接纳的完整提交时间。多生产者复用同一个存储写连接。

use super::{
    fixture::{self, Admission, Fixture, Payload, Session},
    milliseconds, summarize,
};
use codeagent_plugin_session_management::storage::{AdmissionOutcome, TurnVersion};
use serde_json::{Value, json};
use std::{
    sync::Barrier,
    thread,
    time::{Duration, Instant},
};

const EVENT_TOTAL: usize = 512;
const PAYLOAD_SIZE: usize = 1024;
const ADMISSION_SESSIONS: usize = 32;
const ADMISSIONS_PER_SESSION: usize = 4;

struct Producer {
    session: Session,
    events: Vec<String>,
}

struct EventRun {
    start: Instant,
    end: Instant,
    durations: Vec<Duration>,
}

pub(super) fn event_append(producers: usize) -> Value {
    let fixture = Fixture::open();
    let payload = Payload::with_size(PAYLOAD_SIZE);
    let per_producer = EVENT_TOTAL / producers;
    let work: Vec<_> = (0..producers)
        .map(|producer| Producer {
            session: fixture.session(format!("append-{producer}")),
            events: (0..per_producer)
                .map(|event| format!("fixture:{producer}:{event}"))
                .collect(),
        })
        .collect();
    let barrier = Barrier::new(producers);
    let runs = thread::scope(|scope| {
        let tasks: Vec<_> = work
            .iter()
            .map(|worker| {
                let (fixture, payload, barrier) = (&fixture, &payload, &barrier);
                scope.spawn(move || measure_producer(fixture, worker, payload, barrier))
            })
            .collect();
        tasks
            .into_iter()
            .map(|task| task.join().unwrap())
            .collect::<Vec<_>>()
    });
    let beginning = runs.iter().map(|run| run.start).min().unwrap();
    let end = runs.iter().map(|run| run.end).max().unwrap();
    let samples: Vec<_> = runs.into_iter().flat_map(|run| run.durations).collect();
    let elapsed = end.duration_since(beginning);
    assert_eq!(samples.len(), EVENT_TOTAL);
    for worker in &work {
        assert_eq!(
            fixture.store.event_head(&worker.session.id).unwrap(),
            Some(per_producer.try_into().unwrap())
        );
    }
    json!({
        "sessions": producers,
        "producers": producers,
        "payload_bytes_per_event": payload.json.len(),
        "event_count": samples.len(),
        "elapsed_ms": milliseconds(elapsed),
        "events_per_second": samples.len() as f64 / elapsed.as_secs_f64(),
        "write_latency_ms": summarize(samples),
        "files": fixture.file_sizes(),
    })
}

fn measure_producer(
    fixture: &Fixture,
    worker: &Producer,
    payload: &Payload,
    barrier: &Barrier,
) -> EventRun {
    let mut durations = Vec::with_capacity(worker.events.len());
    barrier.wait();
    let start = Instant::now();
    for event in &worker.events {
        let began = Instant::now();
        fixture::append(fixture, &worker.session, event, payload);
        durations.push(began.elapsed());
    }
    EventRun {
        start,
        end: Instant::now(),
        durations,
    }
}

pub(super) fn turn_admission() -> Value {
    let fixture = Fixture::open();
    let input = Payload::with_size(PAYLOAD_SIZE);
    let sessions: Vec<_> = (0..ADMISSION_SESSIONS)
        .map(|index| fixture.session(format!("admission-{index}")))
        .collect();
    let mut samples = Vec::with_capacity(ADMISSION_SESSIONS * ADMISSIONS_PER_SESSION);
    for turn_index in 0..ADMISSIONS_PER_SESSION {
        for session in &sessions {
            let admission = Admission::new(session, turn_index);
            let command = admission.command(&input, &fixture.now);
            let state = match turn_index {
                0 => TurnVersion {
                    state: "Running",
                    version: 2,
                },
                _ => TurnVersion {
                    state: "Admitted",
                    version: 1,
                },
            };
            let began = Instant::now();
            let outcome = fixture
                .store
                .admit_local_turn(command, state, "{}", None)
                .unwrap();
            samples.push(began.elapsed());
            assert_eq!(
                outcome,
                AdmissionOutcome::Committed((turn_index + 1).try_into().unwrap())
            );
        }
    }
    let observation = fixture
        .store
        .status_observation(true)
        .unwrap()
        .activity
        .unwrap();
    assert_eq!(observation.active_turns, ADMISSION_SESSIONS as u64);
    assert_eq!(
        observation.queued_turns,
        (ADMISSION_SESSIONS * (ADMISSIONS_PER_SESSION - 1)) as u64
    );
    json!({
        "sessions": sessions.len(),
        "admissions_per_session": ADMISSIONS_PER_SESSION,
        "message_payload_bytes": input.json.len(),
        "active_turns": observation.active_turns,
        "queued_turns": observation.queued_turns,
        "write_latency_ms": summarize(samples),
        "files": fixture.file_sizes(),
    })
}
