//! 集成测试：五条路由经真实 HttpServerService 挂载后的请求-响应行为。
//! 期望值来自 old_perf.md §3 的逐接口规范与 §9 的不变量。

#[path = "support/mod.rs"]
mod support;

use axum::{
    body::to_bytes,
    http::{Method, StatusCode},
};
use cordis_plugin_sdk::Runtime;
use support::http::{json, mounted_app, send};

fn plugin_config(log_dir: &std::path::Path) -> codeagent_plugin_perf_monitor::PerfConfig {
    codeagent_plugin_perf_monitor::PerfConfig {
        sample_interval: std::time::Duration::from_secs(600),
        max_ring_events: 100,
        log_path: Some(log_dir.join("4321.jsonl")),
        ..codeagent_plugin_perf_monitor::PerfConfig::default()
    }
}

fn with_tokio() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

/// SDV for the five routes
/// # Brief
/// status reports the disabled monitor; enable starts sampling; timeline gains a sample;
/// disable keeps the ring queryable.
#[test]
fn sdv_five_routes_serve_the_legacy_contract() {
    with_tokio().block_on(async {
        let directory = tempfile::tempdir().expect("a temporary log directory");
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let app = mounted_app(&runtime, plugin_config(directory.path())).await;

        // 初始：未启用。
        let status = json(send(app.clone(), Method::GET, "/api/v2/perf/status").await).await;
        assert_eq!(Some(&serde_json::json!(false)), status.get("enabled"));
        assert_eq!(Some(&serde_json::json!(600_000.0)), status.get("sampleIntervalMs"));
        assert!(status.get("recentSample").unwrap().is_null());
        assert_eq!(Some(&serde_json::json!(0.0)), status.get("bufferedEvents"));
        assert!(
            status.get("logPath").unwrap().as_str().unwrap().contains("4321.jsonl"),
            "the default log path is resolved"
        );

        // v1 前缀未注册。
        assert_eq!(
            StatusCode::NOT_FOUND,
            send(app.clone(), Method::GET, "/api/v1/perf/status").await.status()
        );

        // enable：立即采样（首条 cpuPct=0）。
        let enabled = json(send(app.clone(), Method::POST, "/api/v2/perf/enable").await).await;
        assert_eq!(Some(&serde_json::json!(true)), enabled.get("enabled"));
        assert_eq!(
            Some(&serde_json::json!("Perf monitor enabled.")),
            enabled.get("message")
        );

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let timeline = json(send(app.clone(), Method::GET, "/api/v2/perf/timeline").await).await;
            if timeline.get("events").unwrap().as_array().unwrap().len() >= 1 {
                let first = &timeline.get("events").unwrap().as_array().unwrap()[0];
                assert_eq!(Some(&serde_json::json!("sample")), first.get("type"));
                assert_eq!(Some(&serde_json::json!(0.0)), first.get("cpuPct"));
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "no sample arrived after enable"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        // disable：不清缓冲，timeline 仍可查。
        let disabled = json(send(app.clone(), Method::POST, "/api/v2/perf/disable").await).await;
        assert_eq!(Some(&serde_json::json!(false)), disabled.get("enabled"));
        assert_eq!(
            Some(&serde_json::json!("Perf monitor disabled.")),
            disabled.get("message")
        );
        let timeline = json(send(app.clone(), Method::GET, "/api/v2/perf/timeline").await).await;
        assert!(
            !timeline.get("events").unwrap().as_array().unwrap().is_empty(),
            "the ring survives disable"
        );
        let status = json(send(app.clone(), Method::GET, "/api/v2/perf/status").await).await;
        assert_eq!(Some(&serde_json::json!(1.0)), status.get("bufferedEvents"));

        // 日志文件与 logSizeBytes。
        assert!(directory.path().join("4321.jsonl").exists());
        assert!(status.get("logSizeBytes").unwrap().as_f64().unwrap() > 0.0);

        // 空热点。
        let hotspots = json(send(app.clone(), Method::GET, "/api/v2/perf/hotspots").await).await;
        assert!(hotspots.get("hotspots").unwrap().as_array().unwrap().is_empty());
        assert_eq!(Some(&serde_json::json!(0.0)), hotspots.get("totalSpans"));
    });
}

/// SDV for the query validation
/// # Brief
/// A zero limit and an unknown field are rejected with 400; a malformed window returns 200.
#[test]
fn sdv_query_validation_matches_the_legacy_contract() {
    with_tokio().block_on(async {
        let directory = tempfile::tempdir().expect("a temporary log directory");
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let app = mounted_app(&runtime, plugin_config(directory.path())).await;

        for bad in ["limit=0", "limit=-1", "limit=abc", "foo=bar"] {
            let response =
                send(app.clone(), Method::GET, &format!("/api/v2/perf/timeline?{bad}")).await;
            assert_eq!(StatusCode::BAD_REQUEST, response.status(), "{bad}");
            let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
            let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(
                Some(&serde_json::json!("config.invalid_request")),
                value.get("error").unwrap().get("error_code"),
                "{bad}"
            );
        }

        let response = send(app, Method::GET, "/api/v2/perf/timeline?last=abc").await;
        assert_eq!(StatusCode::OK, response.status());
    });
}
