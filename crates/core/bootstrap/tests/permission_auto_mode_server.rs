//! 完整启动服务端验证 auto 模式：默认权限模式来自配置文件，模型已配置，写操作由模型判断是否放行。
use axum::{Json, Router, extract::State, http::HeaderMap, routing::post};
use codeagent_plugin_cac_llm::{CatalogConfig, ProviderRegistration};
use codeagent_plugin_model_providers::LoopbackModelProvider;
use core_bootstrap::LocalService;
use core_contracts::{CallContext, ModelRef, ToolCallId};
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{net::TcpListener, sync::oneshot, time::timeout};
use tool_execution_contracts::{
    ToolAccessPolicy, ToolBodyOutput, ToolCall, ToolCallContext, ToolCatalog, ToolDefinition,
    ToolEffect, ToolExecutor, ToolGateway, ToolName, ToolPreparation, ToolRawOutput,
    ToolRegistrationOptions, ToolRegistrationOwner, ToolResult, ToolSourceId,
};

const AUTH: &str = "local-auto-mode-server-test";
const SESSION: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
const DEADLINE: Duration = Duration::from_secs(20);

/// 本机的假模型服务：记下每个请求；分类请求按当前指定的结论回复，其他请求回复一句话。
#[derive(Clone, Default)]
struct Upstream {
    decision: Arc<Mutex<String>>,
    requests: Arc<Mutex<Vec<String>>>,
}

async fn complete(
    State(upstream): State<Upstream>,
    _: HeaderMap,
    Json(request): Json<Value>,
) -> Json<Value> {
    let is_classifier = request["messages"].as_array().is_some_and(|messages| {
        messages.iter().any(|message| {
            message["content"]
                .as_str()
                .is_some_and(|text| text.contains("分类器"))
        })
    });
    let label = if is_classifier { "classifier" } else { "other" };
    upstream
        .requests
        .lock()
        .unwrap()
        .push(format!("{label}: {request}"));
    let content = if is_classifier {
        let decision = upstream.decision.lock().unwrap().clone();
        format!(r#"{{"decision":"{decision}"}}"#)
    } else {
        "ack".to_owned()
    };
    Json(json!({
        "choices": [{"message": {"role": "assistant", "content": content}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
    }))
}

async fn start_upstream() -> (SocketAddr, Upstream) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let upstream = Upstream::default();
    let router = Router::new()
        .route("/v1/chat/completions", post(complete))
        .with_state(upstream.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (address, upstream)
}

/// 通过 SDK 接口建立会话；服务尚未就绪时重试。
async fn create_session(address: SocketAddr) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    timeout(DEADLINE, async {
        loop {
            let body = json!({"sessionId": SESSION}).to_string();
            let Ok(Ok(mut stream)) =
                timeout(Duration::from_millis(500), tokio::net::TcpStream::connect(address)).await
            else {
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            };
            let request = format!(
                "POST /api/v1/session HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {AUTH}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            if stream.write_all(request.as_bytes()).await.is_err() {
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
            let mut response = Vec::new();
            let _ = stream.read_to_end(&mut response).await;
            let accepted = String::from_utf8(response).ok().is_some_and(|response| {
                response
                    .split_once("\r\n\r\n")
                    .is_some_and(|(headers, _)| headers.starts_with("HTTP/1.1 200") || headers.starts_with("HTTP/1.1 201"))
            });
            if accepted {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the server did not accept a session");
}

/// 已启动的服务端，以及调用已登记工具需要的句柄。
struct Running {
    address: SocketAddr,
    tool_runtime: Arc<tool_execution_contracts::ToolRuntimeService>,
    access: ToolAccessPolicy,
    executed: Arc<AtomicBool>,
    stop: oneshot::Sender<()>,
    server: tokio::task::JoinHandle<std::io::Result<()>>,
}

/// 启动服务端：默认权限模式写在配置文件里，模型通过启动参数配置。
async fn start(directory: &std::path::Path, upstream: SocketAddr) -> Running {
    let config_dir = directory.join("config");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("settings.json"),
        r#"{"permissions":{"defaultMode":"auto"}}"#,
    )
    .unwrap();
    // SAFETY: 本测试文件独占一个进程，在启动服务端之前设置配置目录。
    unsafe {
        std::env::remove_var("CODEAGENT3_SETTINGS_DIR");
        std::env::set_var("CODEAGENT3_CONFIG_DIR", &config_dir);
    }

    let service = LocalService::open(directory, "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let runtime = service
        .tool_runtime()
        .expect("the server mounts the tool runtime");
    let scope = runtime.authority.root_scope();
    let access = ToolAccessPolicy::new(
        runtime
            .authority
            .caller("agent".into(), SESSION.into(), vec![])
            .unwrap(),
        scope.clone(),
        None,
        Default::default(),
    )
    .unwrap();
    // 记下工具本身是否真的执行了。
    let executed = Arc::new(AtomicBool::new(false));
    let executed_by_tool = executed.clone();
    let executor: ToolExecutor = Arc::new(move |_execution| {
        executed_by_tool.store(true, Ordering::SeqCst);
        Box::pin(async move {
            Ok(ToolBodyOutput::Produced(ToolRawOutput::new(json!(
                {"echo": true}
            ))))
        })
    });
    let definition = ToolDefinition::new(
        ToolName::new("Ordinary").unwrap(),
        "A mutating tool without an allow rule",
        json!({"type": "object"}),
        Vec::new(),
        None,
        executor,
        Arc::new(|raw: &ToolRawOutput| {
            Ok(ToolResult {
                content: raw.value().to_string(),
                structured: Some(raw.value().clone()),
                is_error: false,
                truncated: false,
            })
        }),
    )
    .unwrap()
    .with_effect(ToolEffect::Mutating);
    runtime
        .service
        .register(
            &scope,
            definition,
            ToolRegistrationOptions::new(
                ToolRegistrationOwner::new(),
                ToolSourceId::new("test/ordinary").unwrap(),
            ),
        )
        .unwrap();
    let address = service.local_addr().unwrap();
    let gateway = service.artifact_gateway();
    let tool_runtime = runtime.service.clone();
    let (stop, stopped) = oneshot::channel();
    // 配置文件里的模型地址只接受 HTTPS，测试没有证书，所以模型通过启动参数传入。
    let config = CatalogConfig {
        default: ModelRef {
            provider_id: Some("first".into()),
            model_id: "model-a".into(),
        },
        providers: [ProviderRegistration {
            id: "first".into(),
            name: "first".into(),
            models: [(
                "model-a".into(),
                LoopbackModelProvider::new(upstream, "model-a", Some("key-a")).unwrap(),
            )]
            .into(),
        }]
        .into(),
    };
    let server = tokio::spawn(service.serve_with_model_catalog(config, gateway, async {
        let _ = stopped.await;
    }));
    Running {
        address,
        tool_runtime,
        access,
        executed,
        stop,
        server,
    }
}

/// 在会话里调用一次写操作，返回工具结果。
async fn invoke(running: &Running) -> String {
    let service = running.tool_runtime.clone();
    let access = running.access.clone();
    timeout(DEADLINE, async move {
        let mut request = CallContext::new(
            "request".into(),
            "trace".into(),
            Instant::now() + Duration::from_secs(15),
            "subject".into(),
        );
        request.session_id = Some(SESSION.into());
        let context = ToolCallContext::new(request, access).unwrap();
        let call = ToolCall {
            call_id: ToolCallId::from("call-1".to_owned()),
            name: ToolName::new("Ordinary").unwrap(),
            arguments: json!({}),
        };
        let prepared = match service.prepare(call, context).await.unwrap() {
            ToolPreparation::Ready(prepared) => prepared,
            ToolPreparation::Finished(result) => return format!("{:?}", result.outcome()),
        };
        let result = service.invoke(prepared).await.unwrap();
        format!("{:?}", result.outcome())
    })
    .await
    .unwrap_or_else(|_| "the tool call did not finish in time".to_owned())
}

async fn stop(running: Running) {
    let _ = running.stop.send(());
    timeout(DEADLINE, running.server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

/// SDV for the auto permission mode on a fully started server.
/// # Brief
/// With a configured model and the default permission mode taken from the settings file, a mutating
/// tool call without an allow rule is classified by that model: an allow reply runs the tool and a deny reply
/// blocks it, and each decision costs exactly one classifier request to the configured model.
#[tokio::test]
async fn sdv_auto_mode_uses_the_configured_model_on_a_started_server() {
    let (upstream_address, upstream) = start_upstream().await;
    for (decision, runs) in [("deny", false), ("allow", true)] {
        *upstream.decision.lock().unwrap() = decision.to_owned();
        let before = upstream.requests.lock().unwrap().len();
        let directory = tempfile::tempdir().unwrap();
        let running = start(directory.path(), upstream_address).await;
        create_session(running.address).await;

        let outcome = invoke(&running).await;
        let executed = running.executed.load(Ordering::SeqCst);
        stop(running).await;

        // 模型拒绝时操作被拒绝并且说明是分类器的结论；模型放行时工具执行完成。
        if runs {
            assert!(
                outcome.contains("Completed"),
                "decision {decision}: {outcome}"
            );
        } else {
            assert!(
                outcome.contains("classifier denied"),
                "decision {decision}: {outcome}"
            );
        }
        assert_eq!(executed, runs, "decision {decision}: {outcome}");
        // 这次判断只向配置里的模型发出了一次分类请求。
        let requests = upstream.requests.lock().unwrap().clone();
        let new_requests = &requests[before..];
        let classifiers: Vec<_> = new_requests
            .iter()
            .filter(|request| request.starts_with("classifier: "))
            .collect();
        assert_eq!(
            classifiers.len(),
            1,
            "decision {decision}: {new_requests:?}"
        );
        assert!(
            classifiers[0].contains(r#""model":"model-a""#),
            "{}",
            classifiers[0]
        );
        assert!(classifiers[0].contains("Ordinary"), "{}", classifiers[0]);
    }
}
