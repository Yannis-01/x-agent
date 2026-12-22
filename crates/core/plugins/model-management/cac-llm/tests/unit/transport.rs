//! HttpTransport before_send 收口单元测试：拒绝零发送、受理后进入物理发送、
//! 凭据金丝雀不入观测、每次物理发送 attempt 唯一、无收口作用域行为不变。

use crate::model_port::wire_gate::{GATE_MODEL_REQUEST_CHANGED, WireSendGate};
use crate::transport::{HttpTransport, JSON, https_client, model_request};
use agent_runtime_contracts::agent_kernel::{
    AuditBodySampling, AuditPolicy, BeforeSendObserver, BeforeSendRequest, ModelCallDescriptor,
    ObservationAccepted,
};
use core_contracts::agent_kernel::{AttemptId, Digest, DigestAlgorithm, KernelError, RunId};
use core_contracts::{CallContext, CancellationToken, TurnId};
use http::{HeaderValue, Uri};
use model_access_contracts::inference::{EncodedRequest, SendFailure, TimerSet, Transport as _};
use std::sync::{Arc, Mutex, atomic::AtomicBool};
use std::time::{Duration, Instant};

const CANARY: &str = "sdv-canary-secret-9f3e";

struct CapturingObserver {
    requests: Mutex<Vec<BeforeSendRequest>>,
    accept: bool,
}

impl BeforeSendObserver for CapturingObserver {
    fn before_send<'a>(
        &'a self,
        request: BeforeSendRequest,
    ) -> futures_util::future::BoxFuture<'a, Result<ObservationAccepted, KernelError>> {
        Box::pin(async move {
            self.requests.lock().unwrap().push(request.clone());
            if self.accept {
                Ok(ObservationAccepted {
                    model_request_id: request.descriptor.model_request_id,
                    attempt_id: request.descriptor.attempt_id,
                    request_digest: request.request_digest,
                })
            } else {
                // 模拟观测后改参：受理摘要与最终字节摘要不一致。
                Ok(ObservationAccepted {
                    model_request_id: request.descriptor.model_request_id,
                    attempt_id: request.descriptor.attempt_id,
                    request_digest: Digest::new(DigestAlgorithm::Sha256, "0".repeat(64)).unwrap(),
                })
            }
        })
    }
}

fn gate(accept: bool) -> (WireSendGate, Arc<CapturingObserver>) {
    let observer = Arc::new(CapturingObserver {
        requests: Mutex::new(Vec::new()),
        accept,
    });
    let digest = Digest::new(DigestAlgorithm::Sha256Rfc8785, "a1".repeat(32)).unwrap();
    let descriptor = ModelCallDescriptor {
        model_request_id: "mreq-t1".into(),
        attempt_id: AttemptId::new("attempt-t1"),
        request_digest: digest.clone(),
        binding_digest: digest,
        continuation: None,
    };
    let gate = WireSendGate::new(
        descriptor,
        observer.clone(),
        AuditPolicy {
            body_sampling: AuditBodySampling::Disabled,
        },
        "script-model".into(),
        TurnId::new("turn-t"),
        RunId::new("run-t"),
    );
    (gate, observer)
}

fn transport() -> HttpTransport {
    // 绑定后立即释放的本地端口：连接被快速拒绝，证明请求进入物理发送。
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    HttpTransport {
        client: https_client(),
        debug: Default::default(),
        base: None,
        endpoint: format!("https://127.0.0.1:{port}/chat/completions")
            .parse::<Uri>()
            .unwrap(),
        bearer: HeaderValue::from_str(&format!("Bearer {CANARY}")).unwrap(),
        request_options: Arc::default(),
        context: CallContext::new(
            "req".into(),
            "trace".into(),
            Instant::now() + Duration::from_secs(5),
            "owner".into(),
        ),
        active: Arc::new(|| true),
        require_current_route: false,
        has_model_content: |_| false,
        sent: AtomicBool::new(false),
        json_fallback: AtomicBool::new(false),
    }
}

fn encoded() -> EncodedRequest {
    let body = serde_json::json!({
        "model": "script-model",
        "messages": [{"role": "user", "content": "hi"}],
    });
    agent_model_inference_support::json_post(
        "chat/completions",
        bytes::Bytes::from(serde_json::to_vec(&body).unwrap()),
        false,
    )
}

fn timers() -> TimerSet {
    TimerSet {
        connect: Duration::from_secs(1),
        first_token: Duration::from_secs(2),
        stream_idle: Duration::from_secs(2),
        end_to_end: Duration::from_secs(2),
    }
}

#[tokio::test]
async fn gate_rejection_sends_nothing_and_hides_credentials() {
    let (gate, observer) = gate(false);
    let transport = transport();
    let timers = timers();
    let signal = CancellationToken::new();
    let result = gate
        .scope(transport.send(encoded(), &timers, &signal))
        .await;
    match result {
        Err(SendFailure::Normalized(failure)) => {
            assert_eq!(
                failure.terminal.error_code.as_deref(),
                Some(GATE_MODEL_REQUEST_CHANGED)
            );
            assert_eq!(
                failure.terminal.category,
                core_contracts::ErrorCategory::Conflict
            );
        }
        Err(SendFailure::Raw(_)) => panic!("gate rejection must not reach upstream"),
        Ok(_) => panic!("gate rejection must not send"),
    }
    let requests = observer.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let serialized = serde_json::to_string(&requests[0]).unwrap();
    assert!(
        !serialized.contains(CANARY),
        "credentials must never enter observation"
    );
    assert_eq!(requests[0].encoded_request.content_type, JSON);
    assert_eq!(
        requests[0].descriptor.attempt_id,
        AttemptId::new("attempt-t1")
    );
    // 凭据在观测之后才加入最终传输请求。
    let request = model_request(
        None,
        &transport.endpoint,
        &transport.bearer,
        &transport.request_options,
        encoded(),
    )
    .unwrap();
    let authorization = request
        .headers()
        .get(http::header::AUTHORIZATION)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(authorization.contains(CANARY));
}

#[tokio::test]
async fn gate_acceptance_proceeds_to_physical_send() {
    let (gate, observer) = gate(true);
    let transport = transport();
    let timers = timers();
    let signal = CancellationToken::new();
    let result = gate
        .scope(transport.send(encoded(), &timers, &signal))
        .await;
    // 本地已释放端口拒绝连接：证明受理后请求进入物理发送，而非收口拒绝。
    match result {
        Err(SendFailure::Normalized(failure)) => {
            assert_ne!(
                failure.terminal.error_code.as_deref(),
                Some(GATE_MODEL_REQUEST_CHANGED)
            );
            assert!(matches!(
                failure.terminal.category,
                core_contracts::ErrorCategory::Unavailable | core_contracts::ErrorCategory::Timeout
            ));
        }
        Err(SendFailure::Raw(_)) => {}
        Ok(_) => panic!("released local port must not accept connections"),
    }
    assert_eq!(observer.requests.lock().unwrap().len(), 1);
    let receipts = gate.dispatch_receipts();
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0].attempt_id, AttemptId::new("attempt-t1"));
}

#[tokio::test]
async fn each_physical_send_gets_unique_attempt() {
    let (gate, observer) = gate(true);
    let timers = timers();
    let signal = CancellationToken::new();
    for _ in 0..2 {
        let transport = transport();
        let _ = gate
            .scope(transport.send(encoded(), &timers, &signal))
            .await;
    }
    let requests = observer.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_ne!(
        requests[0].descriptor.attempt_id,
        requests[1].descriptor.attempt_id
    );
    assert_eq!(gate.dispatch_receipts().len(), 2);
}

#[tokio::test]
async fn without_gate_transport_behavior_unchanged() {
    let transport = transport();
    let timers = timers();
    let signal = CancellationToken::new();
    let result = transport.send(encoded(), &timers, &signal).await;
    assert!(matches!(result, Err(SendFailure::Normalized(_))));
}

#[tokio::test]
async fn model_send_omits_propagation_headers_without_changing_the_protocol_request() {
    use axum::{Router, body::Bytes, routing::post};
    use futures_util::StreamExt as _;
    use http::{HeaderMap, header};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut transport = transport();
    transport.endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap())
        .parse()
        .unwrap();
    transport.client = crate::transport::http_client();
    let mut encoded = encoded();
    let body = encoded.body.clone();
    let names = [
        "TraceParent",
        "TraceState",
        "Baggage",
        "X-CodeAgent-Journey-Id",
        "X-CodeAgent-Trace-Context",
    ];
    encoded
        .headers
        .extend(names.map(|name| (name.to_owned(), "local-only".to_owned())));
    let app = Router::new().route(
        "/chat/completions",
        post(move |headers: HeaderMap, bytes: Bytes| async move {
            for name in names {
                assert!(!headers.contains_key(name), "propagated {name}");
            }
            assert_eq!(headers[header::AUTHORIZATION], format!("Bearer {CANARY}"));
            assert_eq!(bytes.as_ref(), body.as_slice());
            ([(header::CONTENT_TYPE, JSON)], "{}")
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (mut response, attempt) = transport
        .send_frames(encoded, &timers(), &CancellationToken::new())
        .await
        .unwrap_or_else(|_| panic!("loopback response expected"));
    assert_eq!(response.status_code, Some(200));
    let frame = response
        .frames
        .next()
        .await
        .unwrap()
        .unwrap_or_else(|_| panic!("JSON frame expected"));
    assert_eq!(frame.data.as_slice(), b"{}");
    attempt.finish();
    server.abort();
}
