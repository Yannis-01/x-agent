//! 兼容验收：对照 old_perf.md §9 十二条可靠性不变量的收口测试。
//!
//! 已由其余测试覆盖的不变量（追溯表）：
//! 1 enable 幂等 — state 单测 `ut_double_enable_is_idempotent`
//! 2 disable 幂等 — state 单测 `ut_disable_keeps_the_ring`
//! 3 disable 不清缓冲 — state 单测同上 + 集成 `sdv_five_routes_serve_the_legacy_contract`
//! 4 limit 截断（timeline 200 / hotspots 50）— timeline/hotspots 单测
//! 5 hotspots 仅 span 按 totalMs 降序 — hotspots 单测
//! 6 sample 的 module=process — events 单测
//! 7 采样 server 进程指标 — platform 冒烟单测
//! 11 首次采样 cpuPct=0 — sampler/state 单测
//! 12 禁用期间埋点丢弃 — state 单测 `ut_record_gate_drops_events_when_disabled`
//! 9 internal 可见性不进公开 spec — core-openapi 契约层既有导出测试保证。
//!
//! 本文件补齐未覆盖的三条：CPU 基准重置（3 号细则）、文件写入异常不影响主流程（8）、
//! 鉴权拒绝（10 的方法级映射形态：宿主中间件鉴别后处理器校验 principal）。

#[path = "support/mod.rs"]
mod support;

use axum::http::Method;
use cordis_plugin_sdk::Runtime;
use support::http::{json, mounted_app, mounted_app_with_identity, send};
use std::time::Duration;

fn config(log_path: Option<std::path::PathBuf>) -> codeagent_plugin_perf_monitor::PerfConfig {
    codeagent_plugin_perf_monitor::PerfConfig {
        sample_interval: Duration::from_secs(600),
        max_ring_events: 100,
        log_path,
        ..codeagent_plugin_perf_monitor::PerfConfig::default()
    }
}

fn with_tokio() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

/// SDV for the CPU basis reset
/// # Brief
/// Enable, wait for the first sample, disable and enable again; the first
/// sample of the second run has a zero percentage because the basis was
/// reset with the task.
#[test]
fn sdv_reenable_reports_a_zero_first_percentage() {
    with_tokio().block_on(async {
        let directory = tempfile::tempdir().expect("a temporary log directory");
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let app = mounted_app(&runtime, config(Some(directory.path().join("1.jsonl")))).await;

        let enable = |app: axum::Router| async move {
            json(send(app, Method::POST, "/api/v2/perf/enable").await).await
        };
        let sample_count = |app: axum::Router| async move {
            json(send(app, Method::GET, "/api/v2/perf/timeline").await)
                .await
                .get("events")
                .and_then(|events| events.as_array().cloned())
                .unwrap_or_default()
                .len()
        };

        enable(app.clone()).await;
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while sample_count(app.clone()).await < 1 {
            assert!(std::time::Instant::now() < deadline, "the first sample arrives");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        json(send(app.clone(), Method::POST, "/api/v2/perf/disable").await).await;
        enable(app.clone()).await;
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while sample_count(app.clone()).await < 2 {
            assert!(std::time::Instant::now() < deadline, "the second sample arrives");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let timeline = json(send(app, Method::GET, "/api/v2/perf/timeline").await).await;
        let events = timeline.get("events").unwrap().as_array().unwrap();
        let samples: Vec<&serde_json::Value> = events
            .iter()
            .filter(|event| event.get("type") == Some(&serde_json::json!("sample")))
            .collect();
        assert_eq!(2, samples.len());
        assert_eq!(
            Some(&serde_json::json!(0.0)),
            samples[1].get("cpuPct"),
            "the basis resets when the sampler task is replaced"
        );
    });
}

/// SDV for the write-failure isolation
/// # Brief
/// A log path in a missing directory makes appends fail; the ring still
/// receives the events and nothing panics.
#[test]
fn sdv_jsonl_failure_does_not_stop_recording() {
    with_tokio().block_on(async {
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let app = mounted_app(
            &runtime,
            config(Some(std::path::PathBuf::from(
                "Z:/definitely-missing-directory/perf/1.jsonl",
            ))),
        )
        .await;
        json(send(app.clone(), Method::POST, "/api/v2/perf/enable").await).await;
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let timeline = json(send(app.clone(), Method::GET, "/api/v2/perf/timeline").await).await;
            if !timeline
                .get("events")
                .and_then(|events| events.as_array())
                .unwrap_or(&Vec::new())
                .is_empty()
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the ring records despite the write failure"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let status = json(send(app, Method::GET, "/api/v2/perf/status").await).await;
        assert_eq!(Some(&serde_json::json!(0.0)), status.get("logSizeBytes"));
        assert!(status.get("logPath").unwrap().as_str().unwrap().contains("missing-directory"));
    });
}

/// SDV for the authorization boundary
/// # Brief
/// A request without the host principal is rejected with the 401 bearer envelope.
#[test]
fn sdv_unauthenticated_request_is_rejected_with_the_bearer_envelope() {
    with_tokio().block_on(async {
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let app = mounted_app_with_identity(&runtime, config(None), false).await;
        let response = send(app, Method::GET, "/api/v2/perf/status").await;
        assert_eq!(axum::http::StatusCode::UNAUTHORIZED, response.status());
        let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            Some(&serde_json::json!("unauthorized")),
            value.get("error").and_then(|error| error.get("code"))
        );
    });
}
