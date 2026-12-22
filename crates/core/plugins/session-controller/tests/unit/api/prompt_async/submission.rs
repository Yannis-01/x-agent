use super::*;
use agent_observation::{begin_run_with_parent, enrich, finish_run, incoming, run_root};

#[tokio::test]
async fn queued_run_inherits_submission_after_http_scope_ends() {
    let journey = "1234567890abcdef1234567890abcdef";
    let http = Context::server("agent-core", "POST prompt_async", None, None, Some(journey));
    let expected = RunAgentReceipt {
        submission_id: "submission-1".into(),
        instance_id: "instance-1".into(),
        disposition: RunDisposition::Queued { position: 1 },
    };
    let mut saved = None;
    in_turn(Some(http.clone()), async {
        let receipt = observe(|| async {
            tokio::task::yield_now().await;
            let submit = current_context().unwrap();
            assert_eq!(submit.parent_span_id(), Some(http.span_id()));
            saved = Some((submit.span_id().to_owned(), incoming().unwrap()));
            Ok(expected.clone())
        })
        .await
        .unwrap();
        assert_eq!(receipt, expected);
        assert_eq!(current_context().unwrap().span_id(), http.span_id());
        assert!(incoming().is_none());
    })
    .await;
    http.finish_http(202);
    let (parent, queued) = saved.unwrap();
    begin_run_with_parent("queued-session", "queued-run", Some(queued));
    let run = run_root("queued-session", "queued-run").unwrap();
    assert_eq!(run.trace_id(), http.trace_id());
    assert_eq!(run.parent_span_id(), Some(parent.as_str()));
    in_turn(Some(run), async {
        let mut fields = serde_json::Map::new();
        enrich(&mut fields);
        assert_eq!(fields["journey_id"], journey);
    })
    .await;
    finish_run("queued-session", "queued-run", "completed");
}

#[tokio::test]
async fn rejection_without_an_active_request_does_not_invent_a_trace() {
    let result = observe(|| async {
        assert!(current_context().is_none());
        assert!(incoming().is_none());
        Err(AgentError::SessionUnavailable)
    })
    .await;
    assert!(matches!(result, Err(AgentError::SessionUnavailable)));
}

#[tokio::test]
async fn dropping_pending_submission_restores_the_request_context() {
    let http = Context::root("agent-core", "request");
    in_turn(Some(http.clone()), async {
        let mut pending = Box::pin(observe(|| async {
            assert!(incoming().is_some());
            assert_ne!(current_context().unwrap().span_id(), http.span_id());
            std::future::pending().await
        }));
        assert!(futures_util::poll!(&mut pending).is_pending());
        drop(pending);
        assert_eq!(current_context().unwrap().span_id(), http.span_id());
        assert!(incoming().is_none());
    })
    .await;
    http.complete("completed");
}
