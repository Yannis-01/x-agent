use super::config::*;
use std::{
    cell::Cell,
    collections::BTreeMap,
    env, io,
    sync::{Arc, Mutex},
};

#[path = "tests/collector.rs"]
mod collector;
#[path = "tests/export_meter.rs"]
mod export_meter;
#[path = "tests/model_api_call.rs"]
mod model_api_call;

#[test]
fn local_logging_accepts_security_and_plugin_dependency_diagnostics() {
    use std::{
        io,
        sync::{Arc, Mutex},
    };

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

    let captured = Captured::default();
    let writer = captured.clone();
    tracing::subscriber::with_default(
        super::subscriber(
            None,
            move || writer.clone(),
            std::io::sink,
            std::io::sink,
            std::io::sink,
            std::io::sink,
            std::io::sink,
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
    let lines = captured.0.lock().unwrap();
    let lines: Vec<serde_json::Value> = std::str::from_utf8(&lines)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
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
            std::io::sink,
            std::io::sink,
            std::io::sink,
            std::io::sink,
            std::io::sink,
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

/// SDV for `subscriber` 中 Agent Runtime 一族与三个输出层的关系
///
/// # Brief
/// 1. 用三个内存 writer 分别作为本机日志层、Agent Runtime 文件层和 tool-runtime 文件层的输出。
/// 2. 以协调插件（团队与装配）、Agent Runtime、工具运行时、后台任务的 target，以及宿主自己的 target 和无关 target 各发一条事件。
/// 3. 断言前四个 target 的事件同时进入运行时文件层与本机层，工具运行时事件另进 tool-runtime 文件层，
///    宿主事件只进入本机层，无关 target 三处都不进入。
#[test]
fn sdv_observability_routes_agent_runtime_family_to_the_runtime_log_and_local_diagnostics() {
    let local = Captured::default();
    let runtime_log = Captured::default();
    let tool_runtime_log = Captured::default();
    let local_writer = local.clone();
    let runtime_writer = runtime_log.clone();
    let tool_runtime_writer = tool_runtime_log.clone();
    tracing::subscriber::with_default(
        super::subscriber(
            None,
            move || local_writer.clone(),
            move || runtime_writer.clone(),
            std::io::sink,
            std::io::sink,
            move || tool_runtime_writer.clone(),
            std::io::sink,
        ),
        || {
            tracing::info!(

                target: codeagent_plugin_subagent::LOG_TARGET,
                agent_id = "agent-1",
                "fixture subagent dispatch event"

            );
            tracing::info!(
                target: crate::observability::AGENT_RUNTIME_LOG_TARGET,
                "fixture runtime event"
            );
            tracing::info!(
                target: codeagent_plugin_tool_runtime::LOG_TARGET,
                call_id = "call-1",
                "fixture tool runtime event"
            );
            tracing::info!(
                target: super::LOCAL_BACKGROUND_JOBS_TARGET,
                task_id = "task-1",
                "fixture background job event"
            );
            tracing::info!(target: super::TARGET, "fixture host event");
            tracing::info!(target: "external_dependency", "fixture external event");
        },
    );

    let runtime_lines = runtime_log.lines();
    assert_eq!(runtime_lines.len(), 4);
    assert_eq!(
        runtime_lines[0]["target"],
        codeagent_plugin_subagent::LOG_TARGET
    );
    assert_eq!(runtime_lines[0]["fields"]["team_name"], "team-1");
    assert_eq!(
        runtime_lines[0]["fields"]["message"],
        "fixture coordination event"
    );
    assert_eq!(runtime_lines[1]["target"], "codeagent_agent_runtime");
    assert_eq!(
        runtime_lines[1]["fields"]["message"],
        "fixture runtime event"
    );
    assert_eq!(runtime_lines[1]["level"], "INFO");
    assert_eq!(runtime_lines[2]["target"], "codeagent_tool_runtime");
    assert_eq!(runtime_lines[2]["fields"]["call_id"], "call-1");
    assert_eq!(runtime_lines[3]["target"], "codeagent_background_jobs");
    assert_eq!(runtime_lines[3]["fields"]["task_id"], "task-1");

    let tool_runtime_lines = tool_runtime_log.lines();
    assert_eq!(tool_runtime_lines.len(), 1);
    assert_eq!(tool_runtime_lines[0]["target"], "codeagent_tool_runtime");
    assert_eq!(tool_runtime_lines[0]["fields"]["call_id"], "call-1");

    let local_lines = local.lines();
    assert_eq!(local_lines.len(), 5);
    let local_targets: Vec<&str> = local_lines
        .iter()
        .map(|line| line["target"].as_str().unwrap())
        .collect();
    assert_eq!(
        local_targets,
        [
            "codeagent_agent_subagent",
            "codeagent_agent_runtime",
            "codeagent_tool_runtime",
            "codeagent_background_jobs",
            super::TARGET,
        ]
    );
}

/// SDV for `subscriber` 中 context-management 文件层的路由
///
/// # Brief
/// 1. 三个内存 writer 分别对应本机层、Agent Runtime 层和 context-management 文件层。
/// 2. 发一条 session target、一条 storage target、一条无关 target。
/// 3. 断言前两条只进 context-management 层（含 DEBUG 级别也要进），无关 target 三层都不进。
#[test]
fn sdv_observability_routes_context_management_events_only_to_its_own_file() {
    let local = Captured::default();
    let runtime_log = Captured::default();
    let context_management = Captured::default();
    let local_writer = local.clone();
    let runtime_writer = runtime_log.clone();
    let context_management_writer = context_management.clone();
    tracing::subscriber::with_default(
        super::subscriber(
            None,
            move || local_writer.clone(),
            move || runtime_writer.clone(),
            move || context_management_writer.clone(),
            std::io::sink,
            std::io::sink,
            std::io::sink,
        ),
        || {
            tracing::info!(target: "codeagent_session", "fixture session event");
            tracing::debug!(target: "codeagent_session", "fixture debug event");
            tracing::warn!(target: "codeagent_storage", "fixture storage event");
            tracing::warn!(target: "external_dependency", "fixture external event");
            tracing::info!(target: super::TARGET, "fixture host event");
        },
    );

    let context_management_lines = context_management.lines();
    assert_eq!(context_management_lines.len(), 3);
    assert_eq!(context_management_lines[0]["target"], "codeagent_session");
    assert_eq!(
        context_management_lines[0]["fields"]["message"],
        "fixture session event"
    );
    assert_eq!(context_management_lines[1]["target"], "codeagent_session");
    assert_eq!(context_management_lines[1]["level"], "DEBUG");
    assert_eq!(
        context_management_lines[1]["fields"]["message"],
        "fixture debug event"
    );
    assert_eq!(context_management_lines[2]["target"], "codeagent_storage");
    assert_eq!(
        context_management_lines[2]["fields"]["message"],
        "fixture storage event"
    );

    let runtime_lines = runtime_log.lines();
    assert!(runtime_lines.is_empty());

    let local_lines = local.lines();
    assert_eq!(local_lines.len(), 1);
    assert_eq!(local_lines[0]["target"], super::TARGET);
    assert_eq!(local_lines[0]["fields"]["message"], "fixture host event");
}

/// SDV for `subscriber` 中子代理模块专属文件层的路由
///
/// # Brief
/// 1. 四个内存 writer 分别对应本机层、Agent Runtime 层、context-management 层与子代理层。
/// 2. 以子代理 target 发一条 INFO 与一条 WARN，再发一条协调插件 target 与一条无关 target。
/// 3. 断言子代理事件只进子代理层（INFO 与 WARN 都进，级别不做过滤）；协调插件事件进
///    Agent Runtime 层与本机层、不进子代理层；无关 target 四层都不进。
#[test]
fn sdv_observability_routes_subagent_events_only_to_its_own_file() {
    let local = Captured::default();
    let runtime_log = Captured::default();
    let context_management = Captured::default();
    let subagent_log = Captured::default();
    let local_writer = local.clone();
    let runtime_writer = runtime_log.clone();
    let context_management_writer = context_management.clone();
    let subagent_writer = subagent_log.clone();
    tracing::subscriber::with_default(
        super::subscriber(
            None,
            move || local_writer.clone(),
            move || runtime_writer.clone(),
            move || context_management_writer.clone(),
            std::io::sink,
            std::io::sink,
            move || subagent_writer.clone(),
        ),
        || {
            tracing::info!(
                target: codeagent_plugin_subagent::LOG_TARGET,
                agent_id = "agent-1",
                "the subagent dispatch was accepted"
            );
            tracing::warn!(
                target: codeagent_plugin_subagent::LOG_TARGET,
                agent_id = "agent-1",
                code = "runtime",
                "the subagent dispatch failed"
            );
            tracing::info!(
                target: codeagent_plugin_subagent::LOG_TARGET,
                "fixture coordination event"
            );
            tracing::info!(target: "external_dependency", "fixture external event");
        },
    );

    let subagent_lines = subagent_log.lines();
    assert_eq!(subagent_lines.len(), 2);
    assert_eq!(
        subagent_lines[0]["target"],
        codeagent_plugin_subagent::LOG_TARGET
    );
    assert_eq!(subagent_lines[0]["level"], "INFO");
    assert_eq!(subagent_lines[0]["fields"]["agent_id"], "agent-1");
    assert_eq!(
        subagent_lines[0]["fields"]["message"],
        "the subagent dispatch was accepted"
    );
    assert_eq!(
        subagent_lines[1]["target"],
        codeagent_plugin_subagent::LOG_TARGET
    );
    assert_eq!(subagent_lines[1]["level"], "WARN");
    assert_eq!(subagent_lines[1]["fields"]["code"], "runtime");
    assert_eq!(
        subagent_lines[1]["fields"]["message"],
        "the subagent dispatch failed"
    );

    let runtime_lines = runtime_log.lines();
    assert_eq!(runtime_lines.len(), 1);
    assert_eq!(
        runtime_lines[0]["target"],
        codeagent_plugin_subagent::LOG_TARGET
    );

    let local_lines = local.lines();
    assert_eq!(local_lines.len(), 1);
    assert_eq!(
        local_lines[0]["target"],
        codeagent_plugin_subagent::LOG_TARGET
    );

    assert!(context_management.lines().is_empty());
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
    /// 把捕获到的内容按 JSON 行解析；非 JSON 内容会让测试 panic。
    fn lines(&self) -> Vec<serde_json::Value> {
        let bytes = self.0.lock().unwrap();
        std::str::from_utf8(&bytes)
            .unwrap()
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
async fn http_diagnostics_are_written_to_a_separate_daily_log() {
    use codeagent_plugin_http_server::{LOG_TARGET, PluginHttpRoutes};
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::layer::SubscriberExt;

    let dir = tempfile::tempdir().unwrap();
    let local = Captured::default();
    let console = local.clone();
    let (writer, guard) = super::buffered_log_writer(dir.path(), "http-server.log");
    let subscriber = super::subscriber(
        None,
        move || console.clone(),
        io::sink,
        io::sink,
        io::sink,
        io::sink,
        io::sink,
    )
    .with(super::http_log_layer(writer));

    async {
        tracing::warn!(target: super::TARGET, "unrelated host diagnostic");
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
    drop(guard);

    let local = local.lines();
    assert_eq!(local.len(), 2);
    assert_eq!(local[1]["target"], LOG_TARGET);
    let mut messages = Vec::new();
    for file in std::fs::read_dir(dir.path()).unwrap() {
        let file = file.unwrap();
        assert!(
            file.file_name()
                .to_string_lossy()
                .starts_with("http-server.log.")
        );
        let raw = std::fs::read_to_string(file.path()).unwrap();
        assert!(!raw.contains("private-marker"));
        for line in raw.lines() {
            let record: serde_json::Value = serde_json::from_str(line).unwrap();
            assert_eq!(record["target"], LOG_TARGET);
            messages.push(record["fields"]["message"].as_str().unwrap().to_owned());
        }
    }
    messages.sort();
    assert_eq!(
        messages,
        [
            "HTTP route registered",
            "HTTP route registration conflict",
            "HTTP route unregistered",
            "SDK operation lookup failed",
        ]
    );
}
