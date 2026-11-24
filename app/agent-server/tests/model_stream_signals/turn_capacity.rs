//! 用相同数量的真实 Turn 对照单会话排队与跨会话并行。

use super::{DEADLINE, LAUNCHER, create_session, start_service, wire};
use futures_util::future::join_all;
use serde_json::{Value, json};
use std::{collections::HashMap, net::SocketAddr, time::Instant};
use tokio::time::timeout;
use wire::Sse;

#[path = "turn_capacity/model.rs"]
mod model;

const TURNS: usize = 4;

struct Submission {
    index: usize,
    id: String,
    submitted_at: Instant,
}

struct Observation {
    submission: Submission,
    first_token_at: Instant,
    completed_at: Instant,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "容量基准由独立工作流采集真实耗时"]
async fn measures_serial_and_parallel_turns() {
    let serial = measure(&["single-capacity-session"]).await;
    let parallel = measure(&["parallel-a", "parallel-b", "parallel-c", "parallel-d"]).await;
    let evidence = json!({
        "schema_version": 1,
        "fixture": "loopback_models_single_and_multi_session",
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "build_profile": if cfg!(debug_assertions) { "debug" } else { "release" },
        "model_first_token_delay_ms": model::FIRST_TOKEN_DELAY.as_millis(),
        "model_tail_delay_ms": model::TAIL_DELAY.as_millis(),
        "serial": serial,
        "parallel": parallel,
    });
    println!("{evidence}");
    if let Some(path) = std::env::var_os("CODEAGENT_TURN_CAPACITY_EVIDENCE") {
        std::fs::write(path, serde_json::to_vec_pretty(&evidence).unwrap()).unwrap();
    }
}

async fn measure(sessions: &[&str]) -> Value {
    let data = tempfile::tempdir().unwrap();
    let mut model = model::SyntheticModel::start().await;
    let service = start_service(data.path(), model.address).await;
    let address = service.addr;
    let service = service.serve();
    let mut work = Vec::with_capacity(sessions.len());
    for session in sessions {
        create_session(address, session).await;
        let sse = Sse::open(address, session, LAUNCHER, 0, None).await;
        work.push((sse, Vec::new()));
    }

    // 首批请求先都进入模型，保留在途窗口，避免用耗时推断并发。
    for index in 0..TURNS {
        let session_index = index % sessions.len();
        let submission = submit(address, sessions[session_index], index).await;
        work[session_index].1.push(submission);
    }
    model.wait_for_initial_requests(sessions.len()).await;
    let initial_active_model_requests = model.summary().active_requests;
    assert_eq!(initial_active_model_requests, sessions.len());
    model.allow_responses();
    let mut samples: Vec<_> = timeout(
        DEADLINE,
        join_all(work.into_iter().map(|(sse, turns)| observe(sse, turns))),
    )
    .await
    .expect("容量波次未完成")
    .into_iter()
    .flatten()
    .collect();
    samples.sort_unstable_by_key(|sample| sample.submission.index);

    let summary = model.summary();
    assert_eq!(samples.len(), TURNS);
    assert_eq!(summary.total_requests, TURNS);
    assert_eq!(summary.active_requests, 0);
    assert_eq!(summary.max_active_requests, sessions.len());
    let first_submitted_at = samples.first().unwrap().submission.submitted_at;
    let final_completion = samples
        .iter()
        .map(|sample| sample.completed_at)
        .max()
        .unwrap();
    let timings: Vec<_> = samples.into_iter().map(|sample| {
        json!({
            "submission_index": sample.submission.index,
            "first_token_from_submit_ms": milliseconds(sample.submission.submitted_at, sample.first_token_at),
            "completion_from_submit_ms": milliseconds(sample.submission.submitted_at, sample.completed_at),
        })
    }).collect();
    service.stop().await;
    json!({
        "sessions": sessions.len(),
        "turns": TURNS,
        "model_requests": summary.total_requests,
        "initial_active_model_requests": initial_active_model_requests,
        "max_active_model_requests": summary.max_active_requests,
        "last_completion_from_first_submit_ms": milliseconds(first_submitted_at, final_completion),
        "per_turn": timings,
    })
}

async fn submit(address: SocketAddr, session: &str, index: usize) -> Submission {
    let key = format!("capacity-turn-{index}");
    let submitted_at = Instant::now();
    let accepted = wire::post(
        address,
        &format!("/api/v1/sessions/{session}/turns"),
        LAUNCHER,
        json!({"request_id":key,"idempotency_key":key,"input":"capacity turn","client_capabilities":[]}),
        202,
    )
    .await;
    Submission {
        index,
        submitted_at,
        id: accepted["turn_id"].as_str().unwrap().to_owned(),
    }
}

async fn observe(mut sse: Sse, submissions: Vec<Submission>) -> Vec<Observation> {
    let mut samples = Vec::with_capacity(submissions.len());
    let mut first_tokens = HashMap::new();
    for submission in submissions {
        loop {
            let frame = sse.next().await;
            match frame.body["event_type"].as_str() {
                Some("Token") => {
                    // 实时与持久流独立送达，下一 Turn 的 Token 可能先于上一 Turn 的完成事实到客户端。
                    let turn = frame.body["turn_id"].as_str().unwrap();
                    assert_eq!(frame.body["payload"]["text"], model::SAMPLE);
                    assert!(
                        first_tokens
                            .insert(turn.to_owned(), Instant::now())
                            .is_none()
                    );
                }
                Some("TurnCompleted") => {
                    assert_eq!(frame.body["turn_id"], submission.id);
                    let first_token_at = first_tokens
                        .remove(&submission.id)
                        .expect("完成前应收到当前 Turn 的首 Token");
                    samples.push(Observation {
                        submission,
                        first_token_at,
                        completed_at: Instant::now(),
                    });
                    break;
                }
                Some("TurnFailed" | "TurnCancelled") => panic!("容量夹具中的 Turn 未成功完成"),
                _ => {}
            }
        }
    }
    assert!(first_tokens.is_empty(), "收到未关联到基准提交的 Token");
    samples
}

fn milliseconds(start: Instant, end: Instant) -> f64 {
    end.duration_since(start).as_secs_f64() * 1000.0
}
