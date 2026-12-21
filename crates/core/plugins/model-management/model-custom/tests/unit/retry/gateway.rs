use super::*;
use axum::{Json, Router, http::StatusCode, response::IntoResponse, routing::post};
use codeagent_plugin_cac_llm::{HttpsCodecRegistry, HttpsModelGateway};
use core_contracts::structured_model::{
    AdapterMessage, CallBudget, CallPurpose, MessageContent, Role,
};
use serde_json::json;
use tokio::net::TcpListener;

struct Gateway {
    adapter: Arc<dyn ModelAdapter>,
    count: Arc<AtomicUsize>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Gateway {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Gateway {
    async fn new(retries: Option<u32>, failures: usize, status: u16, delay: &'static str) -> Self {
        let count = Arc::new(AtomicUsize::new(0));
        let received = count.clone();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let handler = move || {
            let attempt = received.fetch_add(1, Ordering::SeqCst);
            async move {
                if attempt < failures && status == 200 {
                    // 响应已交付正文，但连接在终态前关闭。
                    return ([("content-type", "text/event-stream")],
                        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"partial\"}}]}\n\n"
                    ).into_response();
                }
                if attempt < failures {
                    return (
                        StatusCode::from_u16(status).unwrap(),
                        [("retry-after", delay)],
                        Json(json!({"error":{"message":"failed"}})),
                    )
                        .into_response();
                }
                ([("content-type", "text/event-stream")], concat!(
                    "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"ok\"},\"finish_reason\":\"stop\"}],",
                    "\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":1,\"total_tokens\":6}}\n\n",
                    "data: [DONE]\n\n"
                )).into_response()
            }
        };
        let router = Router::new().route("/v1/chat/completions", post(handler));
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let provider = HttpsModelGateway::with_profile(
            &format!("http://{address}/v1"),
            "fixture",
            "openai-chat",
            HttpsCodecRegistry::builtins(),
        )
        .unwrap()
        .model("fixture".into())
        .unwrap();
        let adapter = RetryAdapter::configured(
            Arc::new(provider),
            retries,
            Default::default(),
            vec![],
            None,
        );
        Self {
            adapter,
            count,
            server,
        }
    }

    async fn send(
        &self,
        context: CallContext,
        purpose: CallPurpose,
        limit: u32,
    ) -> Result<(), ErrorCategory> {
        let call = AdapterCall {
            messages: vec![AdapterMessage {
                role: Role::User,
                content: MessageContent::Text("hello".into()),
            }],
            system: vec![],
            tools: vec![],
            metadata: Default::default(),
            purpose,
            budget: NonZeroU32::new(limit).map(|max_attempts| CallBudget {
                max_attempts,
                deadline: context.deadline,
            }),
            task_budget: None,
            signal: context.cancellation_token.clone(),
        };
        let chunks: Vec<_> = self
            .adapter
            .stream_structured(call, context, 64)
            .unwrap()
            .collect()
            .await;
        assert_eq!(
            chunks
                .iter()
                .filter(|chunk| matches!(chunk, Chunk::Finish(_)))
                .count(),
            1
        );
        match chunks.last().unwrap() {
            Chunk::Finish(Ok(_)) => Ok(()),
            Chunk::Finish(Err(error)) => {
                if !matches!(error.category, ErrorCategory::Cancelled)
                    && error.status_code.is_some()
                {
                    assert_eq!(
                        error
                            .diagnostics()
                            .and_then(|d| d.attempt)
                            .map(|n| n.get() as usize),
                        Some(self.received())
                    );
                }
                Err(error.category)
            }
            _ => panic!("missing terminal"),
        }
    }

    fn received(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }
}

async fn physical_attempts_include_initial_send_and_obey_the_smallest_limit() {
    for (retries, failures, caller_limit, host_limit, expected) in [
        (None, 10, 0, 0, 11),
        (None, 11, 0, 0, 11),
        (Some(0), 1, 0, 0, 1),
        (Some(2), 3, 0, 0, 3),
        (None, 5, 2, 4, 2),
        (None, 5, 4, 2, 2),
    ] {
        let gateway = Gateway::new(retries, failures, 429, "0").await;
        let mut context = context();
        context.deadline = Instant::now() + Duration::from_secs(10);
        if let Some(limit) = NonZeroU32::new(host_limit) {
            context.set_model_max_attempts(limit);
        }
        let result = gateway
            .send(context, CallPurpose::Primary, caller_limit)
            .await;
        assert_eq!(gateway.received(), expected, "{result:?}");
        assert_eq!(
            result,
            if failures < expected {
                Ok(())
            } else {
                Err(ErrorCategory::RateLimited)
            }
        );
    }
}

async fn transient_http_errors_retry_but_auth_validation_and_missing_routes_do_not() {
    for status in [
        200, 400, 401, 403, 404, 409, 422, 408, 429, 500, 502, 503, 504,
    ] {
        let gateway = Gateway::new(None, 1, status, "0").await;
        let result = gateway.send(context(), CallPurpose::Primary, 0).await;
        let retry = matches!(status, 408 | 429 | 500 | 502 | 503 | 504);
        assert_eq!(
            gateway.received(),
            if retry { 2 } else { 1 },
            "status={status} result={result:?}"
        );
        assert_eq!(result.is_ok(), retry, "status={status} result={result:?}");
    }
}

async fn auxiliary_calls_and_retry_after_beyond_deadline_send_once() {
    for (purpose, delay) in [
        (CallPurpose::Auxiliary, "0"),
        (CallPurpose::Compaction, "0"),
        (CallPurpose::Title, "0"),
        (CallPurpose::Probe, "0"),
        (CallPurpose::AutoClassifier, "0"),
        (CallPurpose::Primary, "60"),
    ] {
        let gateway = Gateway::new(None, 1, 429, delay).await;
        let result = gateway.send(context(), purpose, 0).await;
        assert_eq!(result, Err(ErrorCategory::RateLimited));
        assert_eq!(gateway.received(), 1);
    }
}

async fn cancellation_and_route_retirement_during_retry_after_prevent_another_send() {
    for cancel in [true, false] {
        let gateway = Gateway::new(None, 1, 429, "1").await;
        let mut context = context();
        let token = context.cancellation_token.clone();
        let active = Arc::new(AtomicBool::new(true));
        let lease = active.clone();
        context.set_model_route_check(move || lease.load(Ordering::SeqCst));
        let result = cac_llm_contracts::request_log::with_attempt_observer(
            Arc::new(move |event| {
                if let AttemptEvent::RetryScheduled(decision) = event {
                    assert_eq!(decision.delay, Duration::from_secs(1));
                    if cancel {
                        token.cancel();
                    } else {
                        active.store(false, Ordering::SeqCst);
                    }
                }
            }),
            gateway.send(context, CallPurpose::Primary, 0),
        )
        .await;
        assert_eq!(
            result,
            Err(if cancel {
                ErrorCategory::Cancelled
            } else {
                ErrorCategory::Unavailable
            })
        );
        assert_eq!(gateway.received(), 1);
    }
}

#[tokio::test]
async fn custom_gateway_retry_boundaries() {
    // 只允许隔离的测试子进程访问显式 HTTP 地址。
    if std::env::var("CODEAGENT_ALLOW_INSECURE_MODEL_HTTP").as_deref() != Ok("1") {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "retry::tests::gateway::custom_gateway_retry_boundaries",
                "--nocapture",
            ])
            .env("CODEAGENT_ALLOW_INSECURE_MODEL_HTTP", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    codeagent_plugin_environment_management::ensure_test_environment();
    for (retries, expected) in [(None, 1), (Some(0), 1), (Some(2), 3)] {
        let gateway = Gateway::new(retries, 5, 429, "0").await;
        let result = core_runtime_services::llm::with_model_call_subagent(
            Some("child".to_owned()),
            gateway.send(context(), CallPurpose::Primary, 0),
        )
        .await;
        assert_eq!(result, Err(ErrorCategory::RateLimited));
        assert_eq!(gateway.received(), expected);
    }
    physical_attempts_include_initial_send_and_obey_the_smallest_limit().await;
    transient_http_errors_retry_but_auth_validation_and_missing_routes_do_not().await;
    auxiliary_calls_and_retry_after_beyond_deadline_send_once().await;
    cancellation_and_route_retirement_during_retry_after_prevent_another_send().await;
}
