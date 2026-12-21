use super::config::*;
use std::{
    cell::Cell,
    collections::BTreeMap,
    env, io,
    sync::{Arc, Mutex},
};
use tracing_subscriber::filter::LevelFilter;

#[path = "tests/collector.rs"]
mod collector;
#[path = "tests/export_meter.rs"]
mod export_meter;
#[path = "tests/model_api_call.rs"]
mod model_api_call;

#[test]
fn local_logging_accepts_security_and_plugin_dependency_diagnostics() {
    let captured = Captured::default();
    let writer = captured.clone();
    tracing::subscriber::with_default(
        super::subscriber(
            None,
            move || writer.clone(),
            None::<fn() -> io::Sink>,
            LevelFilter::INFO,
        ),
        || {
            tracing::error!(target: "codeagent_security", severity = "P0", "fixture security event");
            tracing::warn!(
                target: super::LOCAL_WORKER_DEPENDENCY_TARGET,
                missing_optional_services = 1,
                "worker_optional_dependencies_degraded"
            );
            tracing::warn!(
                target: super::LOCAL_WASI_DEPENDENCY_TARGET,
                missing_optional_services = 2,
                "wasi_optional_dependencies_degraded"
            );
            tracing::warn!(
                target: codeagent_plugin_execution_plans::LOG_TARGET,
                "fixture goal event"
            );
            tracing::error!(target: "external_dependency", "fixture external event");
        },
    );
    let lines = captured.lines();
    assert_eq!(lines.len(), 4);
    assert_eq!(lines[0]["target"], "codeagent_security");
    assert_eq!(lines[0]["fields"]["severity"], "P0");
    assert_eq!(lines[1]["target"], super::LOCAL_WORKER_DEPENDENCY_TARGET);
    assert_eq!(lines[1]["fields"]["missing_optional_services"], 1);
    assert_eq!(lines[2]["target"], super::LOCAL_WASI_DEPENDENCY_TARGET);
    assert_eq!(lines[2]["fields"]["missing_optional_services"], 2);
    assert_eq!(
        lines[3]["target"],
        codeagent_plugin_execution_plans::LOG_TARGET
    );
    assert_eq!(lines[3]["fields"]["message"], "fixture goal event");
}

/// 权限、审批、工作区和沙箱插件的诊断必须进入本机诊断层。
///
/// 这四个 target 不登记时不会报错，日志会被直接丢弃；工作区插件此前就处在这一状态。
#[test]
fn local_logging_accepts_permission_approval_workspace_and_sandbox_diagnostics() {
    let captured = Captured::default();
    let writer = captured.clone();
    tracing::subscriber::with_default(
        super::subscriber(
            None,
            move || writer.clone(),
            None::<fn() -> io::Sink>,
            LevelFilter::INFO,
        ),
        || {
            tracing::info!(
                target: codeagent_plugin_permission::LOG_TARGET,
                "fixture permission event"
            );
            tracing::info!(
                target: codeagent_plugin_permission_approval::LOG_TARGET,
                "fixture approval event"
            );
            tracing::info!(
                target: codeagent_plugin_workspace_management::LOG_TARGET,
                "fixture workspace event"
            );
            tracing::info!(
                target: codeagent_plugin_sandbox_isolation::LOG_TARGET,
                "fixture sandbox event"
            );
        },
    );
    let lines = captured.lines();
    let targets: Vec<&str> = lines
        .iter()
        .map(|line| line["target"].as_str().unwrap())
        .collect();
    assert_eq!(
        targets,
        [
            "codeagent_permission",
            "codeagent_approval",
            "codeagent_workspace_management",
            "codeagent_sandbox",
        ]
    );
}

#[test]
fn application_log_keeps_each_domain_once_and_stderr_keeps_its_existing_policy() {
    for stderr_level in [None, Some(LevelFilter::INFO), Some(LevelFilter::WARN)] {
        let file = Captured::default();
        let stderr = Captured::default();
        tracing::subscriber::with_default(
            super::subscriber(
                None,
                file.writer(),
                stderr_level.map(|_| stderr.writer()),
                stderr_level.unwrap_or(LevelFilter::INFO),
            ),
            || {
                tracing::info!(target: super::TARGET, "host");
                tracing::debug!(target: super::AGENT_RUNTIME_LOG_TARGET, "runtime");
                tracing::info!(target: codeagent_plugin_tool_runtime::LOG_TARGET, "tool");
                tracing::info!(target: super::LOCAL_BACKGROUND_JOBS_TARGET, "job");
                tracing::info!(target: codeagent_plugin_agent_team::LOG_TARGET, "team");
                tracing::info!(target: codeagent_plugin_subagent::LOG_TARGET,
                    agent_id = "agent-1", "dispatch");
                tracing::warn!(target: codeagent_plugin_subagent::LOG_TARGET,
                    agent_id = "agent-1", code = "runtime", "dispatch failure");
                tracing::debug!(target: "codeagent_session", "session");
                tracing::warn!(target: "codeagent_storage", "storage");
                let untrusted = tracing::warn_span!(target: "external_dependency", "untrusted",
                    detail = "private-marker");
                untrusted.in_scope(|| {
                    tracing::warn!(target: "external_dependency", detail = "private-marker");
                    tracing::warn!(target: super::TARGET, "safe event inside untrusted span");
                });
            },
        );
        let lines = file.lines();
        assert_eq!(
            messages(&lines),
            [
                "host",
                "runtime",
                "tool",
                "job",
                "team",
                "dispatch",
                "dispatch failure",
                "session",
                "storage",
                "safe event inside untrusted span"
            ]
        );
        assert_eq!(lines[1]["level"], "DEBUG");
        assert_eq!(lines[5]["fields"]["agent_id"], "agent-1");
        assert_eq!(lines[6]["fields"]["code"], "runtime");
        assert!(!file.text().contains("private-marker"));
        assert!(!stderr.text().contains("private-marker"));
        let expected: &[&str] = match stderr_level {
            None => &[],
            Some(LevelFilter::WARN) => &["dispatch failure", "safe event inside untrusted span"],
            Some(_) => &[
                "host",
                "tool",
                "job",
                "team",
                "dispatch",
                "dispatch failure",
                "safe event inside untrusted span",
            ],
        };
        assert_eq!(messages(&stderr.lines()), expected);
    }
}

fn messages(lines: &[serde_json::Value]) -> Vec<&str> {
    lines
        .iter()
        .map(|line| line["fields"]["message"].as_str().unwrap())
        .collect()
}

/// 把写出的字节收集到共享缓冲区的 writer，供日志层测试断言输出。
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Captured {
    fn writer(&self) -> impl Fn() -> Self + Clone + use<> {
        let captured = self.clone();
        move || captured.clone()
    }

    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }

    /// 把捕获到的内容按 JSON 行解析；非 JSON 内容会让测试 panic。
    fn lines(&self) -> Vec<serde_json::Value> {
        self.text()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

fn variables(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Result<String, env::VarError> {
    let pairs: BTreeMap<_, _> = pairs
        .iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect();
    move |key| pairs.get(key).cloned().ok_or(env::VarError::NotPresent)
}

#[test]
fn only_codeagent_endpoint_enables_export_transport() {
    let calls = Cell::new(0);
    let transport = |_: Configuration| calls.set(calls.get() + 1);
    let ambient = variables(&[("OTEL_EXPORTER_OTLP_ENDPOINT", "http://127.0.0.1:4317")]);
    assert_eq!(configure(ambient, transport), Ok(None));
    assert_eq!(calls.get(), 0);
    let explicit = variables(&[(ENDPOINT, "http://127.0.0.1:4317")]);
    assert_eq!(configure(explicit, transport), Ok(Some(())));
    assert_eq!(calls.get(), 1);
}

#[test]
fn rejects_non_tls_remote_targets_and_unsafe_authorities() {
    for endpoint in [
        "",
        "http://example.com:4317",
        "https://user@example.com",
        "https://user@",
        "https://example.com/?q=secret",
        "https://example.com/path",
        "https://:443",
        "https://example.com:",
        "https://example.com:65536",
        "http://127.0.0.1:abc",
    ] {
        assert!(Configuration::read(variables(&[(ENDPOINT, endpoint)])).is_err());
    }
    assert!(Configuration::read(variables(&[(ENDPOINT, "http://[::1]:4317")])).is_ok());
    assert!(
        Configuration::read(variables(&[
            (ENDPOINT, "https://example.com:4317"),
            (SAMPLE_PERCENT, "101")
        ]))
        .is_err()
    );
    assert!(
        Configuration::read(variables(&[
            (ENDPOINT, "http://127.0.0.1:4317"),
            (BEARER, "dummy-test-token")
        ]))
        .is_err()
    );
    let config = Configuration::read(variables(&[
        (ENDPOINT, "https://example.com:4317"),
        (SAMPLE_PERCENT, "25"),
        (BEARER, "dummy-test-token"),
    ]))
    .unwrap()
    .unwrap();
    assert_eq!(config.sampling_ratio, 0.25);
    assert!(config.authorization.unwrap().is_sensitive());
}

#[tokio::test]
async fn http_diagnostics_keep_sanitized_failures_without_route_churn() {
    use codeagent_plugin_http_server::{LOG_TARGET, PluginHttpRoutes};
    use tracing::instrument::WithSubscriber;

    let file = Captured::default();
    let stderr = Captured::default();
    let subscriber = super::subscriber(
        None,
        file.writer(),
        Some(stderr.writer()),
        LevelFilter::INFO,
    );
    async {
        tracing::warn!(target: super::TARGET, "host diagnostic");
        tracing::debug!(target: LOG_TARGET, plugin = "probe", "HTTP route registered");
        let request = axum::http::Request::get("/api/v2/sdk/operations/private-marker")
            .body(axum::body::Body::empty())
            .unwrap();
        let response = PluginHttpRoutes::default().dispatch(request).await;
        assert_eq!(response.status(), axum::http::StatusCode::NOT_FOUND);
        tracing::warn!(target: LOG_TARGET, "HTTP route registration conflict");
        tracing::debug!(target: LOG_TARGET, plugin = "probe", "HTTP route unregistered");
    }
    .with_subscriber(subscriber)
    .await;

    assert!(!file.text().contains("private-marker"));
    assert_eq!(
        messages(&file.lines()),
        [
            "host diagnostic",
            "SDK operation lookup failed",
            "HTTP route registration conflict"
        ]
    );
    assert_eq!(
        messages(&stderr.lines()),
        ["host diagnostic", "HTTP route registration conflict"]
    );
}
