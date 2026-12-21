use super::*;
use model_access_contracts::inference::ModelUsage;

fn request() -> Request {
    Request {
        turn: "turn".into(),
        id: "request".into(),
        budget: Budget::default(),
        pending: None,
    }
}

fn limited(content: Vec<ContentBlock>) -> ModelReply {
    ModelReply {
        message_id: None,
        content,
        finish: StopReason::MaxTokens,
        usage: ModelUsage {
            input_tokens: 8_000,
            output_tokens: 4_000,
            ..Default::default()
        },
    }
}

#[test]
fn respects_remaining_window_model_cap_and_empty_retry_switch() {
    let mut current = request();
    let reply = limited(vec![]);
    assert!(!current.plan(&reply, false, 8192, None, false));
    assert!(current.pending.is_none());
    // 开关只针对真正的零内容，截断工具仍可要求模型重新生成。
    assert!(current.plan(&reply, true, 8192, Some(32000), false));
    assert_eq!(current.budget.output_limit, Some(8192));
    assert!(current.plan(&reply, true, 8192, Some(14000), false));
    assert_eq!(current.budget.output_limit, Some(2000));
    assert!(!request().plan(&reply, true, 8192, Some(12000), true));
}

#[test]
fn never_replays_a_completed_tool_block() {
    let reply = limited(vec![ContentBlock::ToolUse {
        id: "call".into(),
        name: "Write".into(),
        input: serde_json::json!({}),
        caller: None,
        cache_control: None,
    }]);
    assert!(!request().plan(&reply, true, 8192, None, true));
}

#[tokio::test]
async fn late_terminal_and_abandoned_attempt_cannot_signal_tool_recovery() {
    let recovery = Arc::new(OutputRecovery::default());
    let mut current = request();
    let bound = BoundRecovery {
        recovery: recovery.clone(),
        turn: current.turn.clone(),
        request: current.id.clone(),
        reduce_effort: false,
    };
    current.turn = "next".into();
    recovery.0.lock().unwrap().current = Some(current);
    let caps = ModelCapabilities::default();
    let truncated = || Chunk::Finish(Ok(limited(vec![])));
    let source = Box::pin(futures_util::stream::iter([truncated()]));
    bound.observe(&caps, source).collect::<Vec<_>>().await;
    assert!(recovery.continuation(&"next".into()).is_none());
    let current = BoundRecovery {
        recovery: recovery.clone(),
        turn: "next".into(),
        request: "request".into(),
        reduce_effort: false,
    };
    let source = Box::pin(futures_util::stream::iter([
        agent_model_inference_support::tools::truncated_tool_call(),
        Chunk::Start(model_access_contracts::inference::BlockHeader {
            attempt_id: 2,
            message_id: None,
            model_request_id: None,
            generation: None,
            resolved_model_id: "model".into(),
            resolved_model_name: None,
            logical_model_id: None,
            logical_model_name: None,
        }),
        Chunk::Finish(Ok(limited(vec![ContentBlock::Text {
            text: "partial".into(),
            citations: None,
            cache_control: None,
        }]))),
    ]));
    current.observe(&caps, source).collect::<Vec<_>>().await;
    assert_eq!(
        recovery.continuation(&"next".into()).unwrap().reason,
        "output_token_limit"
    );
}
