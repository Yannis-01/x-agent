use super::*;
use agent_observation::{current_context, enrich, incoming};
use axum::{Router, body::to_bytes, routing::post};
use core_runtime_services::http_server::RequestPrincipal;
use tower::ServiceExt;

const PARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
const JOURNEY: &str = "1234567890abcdef1234567890abcdef";

fn request() -> Request {
    let mut request = axum::http::Request::post("/submit")
        .header(headers::TRACEPARENT, PARENT)
        .header(headers::TRACESTATE, "vendor=private")
        .header(headers::TRACESTATE, "second=ok")
        .header(headers::JOURNEY_ID, JOURNEY)
        .header(headers::SSE_TRACE_CONTEXT, "1")
        .body(Body::empty())
        .unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(LocalPeer(true)));
    request
}

#[tokio::test]
async fn authenticated_dispatch_scopes_server_and_deferred_parent_across_task_handoff() {
    let route = Router::new().route(
        "/submit",
        post(|| async {
            let server = current_context().unwrap();
            assert_eq!(server.trace_id(), &PARENT[3..35]);
            assert_eq!(server.parent_span_id(), Some(&PARENT[36..52]));
            assert_eq!(server.tracestate(), Some("vendor=private,second=ok"));
            assert!(SSE_TRACE_NEGOTIATED.with(|v| *v));
            let mut fields = serde_json::Map::new();
            enrich(&mut fields);
            assert_eq!(fields["journey_id"], JOURNEY);
            agent_observation::begin_run_with_parent("session", "write", incoming());
            let run = agent_observation::run_root("session", "write").unwrap();
            assert_eq!(run.parent_span_id(), Some(server.span_id()));
            agent_observation::finish_run("session", "write", "completed");
            "accepted"
        }),
    );
    let app = crate::middleware::apply(
        route,
        None,
        |mut request, next| async move {
            assert!(current_context().is_none());
            request.extensions_mut().insert(TrustedTraceClient);
            tokio::spawn(next.run(request)).await.unwrap()
        },
        |_, _| {},
    );
    let response = app.oneshot(request()).await.unwrap();
    assert_eq!(
        to_bytes(response.into_body(), 64).await.unwrap(),
        "accepted"
    );
    assert!(current_context().is_none() && incoming().is_none());
    assert!(SSE_TRACE_NEGOTIATED.try_with(|_| ()).is_err());
}

#[tokio::test]
async fn spoofed_or_duplicate_fields_never_control_sampling_or_subscription() {
    let route = Router::new().route(
        "/submit",
        post(|| async {
            let server = current_context().unwrap();
            assert_ne!(server.trace_id(), &PARENT[3..35]);
            assert_eq!(server.parent_span_id(), None);
            assert_eq!(server.tracestate(), None);
            assert!(!SSE_TRACE_NEGOTIATED.with(|v| *v));
            let mut fields = serde_json::Map::new();
            enrich(&mut fields);
            assert!(!fields.contains_key("journey_id"));
            StatusCode::NO_CONTENT
        }),
    );
    let app = crate::middleware::apply(route, None, |r, n| n.run(r), |_, _| {});
    for case in [
        "anonymous",
        "remote",
        "origin",
        "sec-fetch-mode",
        "forwarded",
        "duplicate",
    ] {
        let mut r = request();
        r.extensions_mut().insert(RequestPrincipal::Launcher);
        r.headers_mut()
            .insert(header::AUTHORIZATION, "Bearer forged".parse().unwrap());
        if case != "anonymous" {
            r.extensions_mut().insert(NativeResidentClient);
        }
        match case {
            "anonymous" => (),
            "remote" => {
                r.extensions_mut().insert(ConnectInfo(LocalPeer(false)));
            }
            "duplicate" => {
                for name in [
                    headers::TRACEPARENT,
                    headers::JOURNEY_ID,
                    headers::SSE_TRACE_CONTEXT,
                ] {
                    r.headers_mut().append(name, "1".parse().unwrap());
                }
            }
            name => {
                r.headers_mut().insert(name, "opaque".parse().unwrap());
            }
        }
        assert_eq!(
            app.clone().oneshot(r).await.unwrap().status(),
            StatusCode::NO_CONTENT,
            "{case}"
        );
    }
}
