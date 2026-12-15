//! 容量基准使用真实回环服务、SQLite 和事件协议。模型由固定夹具控制。

use super::{LAUNCHER, SESSION, create_session, model::Model, start_service, submit, wire};
use futures_util::future::join_all;
use serde_json::{Value, json};
use std::{net::SocketAddr, time::Instant};
use tokio::sync::Barrier;
use wire::Sse;

const CONNECTIONS_PER_TRANSPORT: usize = 16;
const READ_BATCHES: usize = 8;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "容量基准由独立工作流执行并记录运行环境"]
async fn measures_local_api_and_streaming_fanout() {
    let data = tempfile::tempdir().unwrap();
    let mut model = Model::start().await;
    let cold_started = Instant::now();
    let service = start_service(data.path(), model.address).await;
    let address = service.addr;
    let service = service.serve();
    wire::get_json(address, "/api/v1/status", LAUNCHER).await;
    let cold_ms = milliseconds(cold_started);
    create_session(address, SESSION).await;

    let connect_sse = join_all(
        (0..CONNECTIONS_PER_TRANSPORT).map(|_| Sse::open(address, SESSION, LAUNCHER, None)),
    );
    let connect_ws =
        join_all((0..CONNECTIONS_PER_TRANSPORT).map(|_| wire::ws(address, SESSION, LAUNCHER, 0)));
    let (sse, sockets) = tokio::join!(connect_sse, connect_ws);

    // 本机读取在流连接保持打开时测量，模型尚未接到请求。
    let mut api = Vec::with_capacity(READ_BATCHES * CONNECTIONS_PER_TRANSPORT);
    for _ in 0..READ_BATCHES {
        api.extend(join_all((0..CONNECTIONS_PER_TRANSPORT).map(|_| measure_status(address))).await);
    }

    let submitted_at = Instant::now();
    let turn = submit(address).await;
    model.entered().await;
    let emitted_at = Instant::now();
    let all_subscribers_observed = Barrier::new(sse.len() + sockets.len() + 1);
    let send = async {
        model.token("capacity sample").await;
        // 固定夹具收到所有首片反馈再发送终止帧，避免正常的终态丢弃瞬态行为干扰取样。
        all_subscribers_observed.wait().await;
        model.finish().await;
    };
    let read_sse = join_all(sse.into_iter().map(|mut stream| {
        let turn = &turn;
        let observed = &all_subscribers_observed;
        async move {
            observe_turn(turn, observed, async || {
                let frame = stream.next_for_session().await;
                let event = if frame.kind == "message.part.delta" {
                    "Token"
                } else {
                    frame.event_type().unwrap_or_default()
                };
                (frame.turn_id().map(str::to_owned), event.to_owned())
            })
            .await
        }
    }));
    let read_ws = join_all(sockets.into_iter().map(|mut socket| {
        let turn = &turn;
        let observed = &all_subscribers_observed;
        async move {
            observe_turn(turn, observed, async || {
                let frame = wire::ws_frame(&mut socket).await;
                (
                    frame.body["turn_id"].as_str().map(str::to_owned),
                    frame.body["event_type"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                )
            })
            .await
        }
    }));
    let ((), sse, ws) = tokio::join!(send, read_sse, read_ws);
    let token_delivery_ms = |&(token, _): &(Instant, Instant)| {
        token.saturating_duration_since(emitted_at).as_secs_f64() * 1000.0
    };
    let observations = sse.iter().chain(&ws);
    let first_token_ms = observations
        .clone()
        .map(|(token, _)| token.saturating_duration_since(submitted_at).as_secs_f64() * 1000.0);
    let turn_ms = observations.map(|(_, completed)| {
        completed
            .saturating_duration_since(submitted_at)
            .as_secs_f64()
            * 1000.0
    });

    service.stop().await;
    let report = json!({
        "schema_version": 1,
        "fixture": "loopback_streaming_model_and_fanout",
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "build_profile": if cfg!(debug_assertions) { "debug" } else { "release" },
        "cold_ready_ms": cold_ms,
        "api_ready_reads_ms": summarize(api),
        "sse_token_delivery_ms": summarize(sse.iter().map(token_delivery_ms)),
        "websocket_token_delivery_ms": summarize(ws.iter().map(token_delivery_ms)),
        "first_token_from_submit_ms": summarize(first_token_ms),
        "turn_completion_from_submit_ms": summarize(turn_ms),
    });
    println!("{report}");
    if let Some(destination) = std::env::var_os("CODEAGENT_CAPACITY_EVIDENCE") {
        std::fs::write(destination, serde_json::to_vec_pretty(&report).unwrap()).unwrap();
    }
}

async fn measure_status(address: SocketAddr) -> f64 {
    let began = Instant::now();
    let status = wire::get_json(address, "/api/v1/status", LAUNCHER).await;
    assert_eq!(status["status"], "ready");
    milliseconds(began)
}

async fn observe_turn(
    turn: &str,
    observed: &Barrier,
    mut next: impl AsyncFnMut() -> (Option<String>, String),
) -> (Instant, Instant) {
    let mut first_token = None;
    loop {
        let (event_turn, event_type) = next().await;
        if event_turn.as_deref() != Some(turn) {
            continue;
        }
        match event_type.as_str() {
            "Token" => {
                assert!(first_token.replace(Instant::now()).is_none());
                observed.wait().await;
            }
            "TurnCompleted" => {
                return (first_token.expect("完成前应收到 Token"), Instant::now());
            }
            "TurnFailed" | "TurnCancelled" => panic!("容量夹具中的 Turn 未成功完成"),
            _ => {}
        }
    }
}

fn milliseconds(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1000.0
}

fn summarize(values: impl IntoIterator<Item = f64>) -> Value {
    let mut samples: Vec<_> = values.into_iter().collect();
    assert!(!samples.is_empty());
    samples.sort_by(f64::total_cmp);
    let rank = |percent: usize| (samples.len() * percent).div_ceil(100) - 1;
    json!({"count": samples.len(), "p50": samples[rank(50)], "p95": samples[rank(95)]})
}
