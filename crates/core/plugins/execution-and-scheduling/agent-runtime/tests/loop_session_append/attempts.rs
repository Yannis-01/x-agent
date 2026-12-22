//! 同一次真实 Loop 调用同时检查回复事件、单块写入与结算，不能由三份不同的模型流替代。
use super::*;
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use model_access_contracts::inference::{ModelReply, ModelUsage, StopReason as ModelStop};

#[derive(Clone, Copy, Debug)]
enum End {
    Limit,
    Failure,
    Eof,
}

fn stream(end: End) -> Vec<Chunk> {
    let Chunk::Start(mut fallback) = start("second", 2) else {
        unreachable!()
    };
    fallback.resolved_model_id = "fallback".into();
    let thought = ContentBlock::Thinking {
        thinking: "检查".into(),
        signature: None,
    };
    let usage = ModelUsage {
        input_tokens: 19,
        cached_input_tokens: 5,
        output_tokens: 7,
        ..Default::default()
    };
    let mut chunks = vec![
        start("first", 1),
        Chunk::BlockCompleted {
            block_index: 0,
            block: replied_text("旧尝试"),
        },
        Chunk::Start(fallback),
        Chunk::BlockCompleted {
            block_index: 0,
            block: thought.clone(),
        },
        Chunk::TextDelta {
            block_index: 1,
            text: "回答".into(),
        },
        Chunk::BlockCompleted {
            block_index: 1,
            block: replied_text("回答"),
        },
        Chunk::Usage(usage),
    ];
    match end {
        End::Limit => chunks.push(Chunk::Finish(Ok(ModelReply {
            message_id: None,
            content: vec![thought, replied_text("回答")],
            finish: ModelStop::MaxTokens,
            usage,
        }))),
        End::Failure => chunks.push(Chunk::Finish(Err(core_contracts::ModelFailure::from(
            core_contracts::ErrorCategory::Internal,
        )
        .with_usage(Some(usage))
        .into()))),
        End::Eof => {}
    }
    chunks
}

/// 对同一条时间线断言；若分开比较开始和结束列表，就无法发现旧尝试在新流头之后才结束。
fn observe(ctx: &PluginRunContext) -> std::sync::mpsc::Receiver<(String, String)> {
    let (tx, rx) = std::sync::mpsc::channel();
    macro_rules! record {
        ($event:ty, $p:ident, $value:expr) => {{
            let tx = tx.clone();
            ctx.on(Listener::<$event>::sync(move |_, envelope| {
                let $p = envelope.properties;
                tx.send($value).unwrap();
                Ok(())
            }))
            .unwrap();
        }};
    }
    record!(
        ev::LlmReplyStartedEvent,
        p,
        (p.message_id, format!("start:{}", p.model_id))
    );
    record!(
        ev::LlmBlockReceivedEvent,
        p,
        (p.block.message_id, format!("block:{}", p.block.part_id))
    );
    record!(
        ev::LlmChunkReceivedEvent,
        p,
        (p.message_id, format!("delta:{}:{}", p.part_id, p.chunk))
    );
    record!(ev::LlmReplyCompletedEvent, p, {
        let outcome = match p.outcome {
            ev::LlmReplyOutcome::Completed => "completed",
            ev::LlmReplyOutcome::Abandoned { .. } => "abandoned",
            ev::LlmReplyOutcome::Failed { .. } => "failed",
        };
        (p.message_id, format!("{outcome}:{}", p.model_id))
    });
    rx
}

#[tokio::test]
async fn retry_closes_before_fallback_and_only_the_last_block_carries_the_outcome() {
    for end in [End::Limit, End::Failure, End::Eof] {
        let model = TestModel(move |_| {
            Ok(prepared(move |_| {
                futures_util::stream::iter(stream(end)).boxed()
            }))
        });
        let (ctx, sessions) = loop_with_sessions(model).await;
        let observed = observe(&ctx);
        let report = LoopEngine::new()
            .with_plugin_ctx(ctx)
            .create(input())
            .unwrap()
            .run()
            .await;
        let success = matches!(end, End::Limit);
        assert_eq!(
            report.outcome,
            if success {
                LoopOutcome::Completed
            } else {
                LoopOutcome::Failed
            }
        );
        assert_eq!(report.turns.len(), 1);
        assert_eq!(report.usage, report.turns[0].usage);
        assert_eq!(report.usage.model_requests, 1);
        assert_eq!(
            (report.usage.prompt_tokens, report.usage.completion_tokens),
            (19, 7)
        );
        let events: Vec<_> = observed.try_iter().collect();
        assert_eq!(
            events
                .iter()
                .map(|(id, fact)| (id.as_str(), fact.as_str()))
                .collect::<Vec<_>>(),
            [
                ("first", "start:model"),
                ("first", "block:prt_0"),
                ("first", "abandoned:model"),
                ("second", "start:fallback"),
                ("second", "block:prt_0"),
                ("second", "delta:prt_1:回答"),
                ("second", "block:prt_1"),
                (
                    "second",
                    if success {
                        "completed:fallback"
                    } else {
                        "failed:fallback"
                    }
                ),
            ],
            "{end:?}"
        );
        let messages = sessions.appended();
        assert_eq!(
            messages.iter().map(outline).collect::<Vec<_>>(),
            [
                "User:text",
                "Assistant:text",
                "Assistant:thinking",
                "Assistant:text"
            ]
        );
        for (i, message) in messages[1..].iter().enumerate() {
            let body = message.conversation().unwrap();
            assert_eq!(body.head.id.0, if i == 0 { "first" } else { "second" });
            assert_eq!(
                body.head.meta["modelId"],
                if i == 0 { "model" } else { "fallback" }
            );
            assert_eq!(
                body.stop_reason.as_deref(),
                match (i, success) {
                    (0, _) => Some("abandoned"),
                    (2, true) => Some("max_tokens"),
                    (2, false) => Some(match end {
                        End::Failure => "error:Internal",
                        End::Eof => "truncated",
                        End::Limit => unreachable!(),
                    }),
                    _ => None,
                }
            );
            if i == 2 {
                let usage = body.usage.unwrap();
                assert_eq!(
                    (
                        usage.input_tokens,
                        usage.cache_read_input_tokens,
                        usage.output_tokens
                    ),
                    (14, 5, 7)
                );
            } else {
                assert!(body.usage.is_none());
            }
        }
    }
}

#[tokio::test]
async fn truncated_preview_keeps_run_usage_without_inventing_a_stored_block() {
    let model = TestModel(|_| {
        Ok(prepared(|_| {
            futures_util::stream::iter([
                Chunk::TextDelta {
                    block_index: 0,
                    text: "预览".into(),
                },
                Chunk::Usage(ModelUsage {
                    input_tokens: 6,
                    output_tokens: 2,
                    ..Default::default()
                }),
            ])
            .boxed()
        }))
    });
    let (ctx, sessions) = loop_with_sessions(model).await;
    let observed = observe(&ctx);
    let report = LoopEngine::new()
        .with_plugin_ctx(ctx)
        .create(input())
        .unwrap()
        .run()
        .await;
    assert_eq!(report.outcome, LoopOutcome::Failed);
    assert_eq!(
        (report.usage.prompt_tokens, report.usage.completion_tokens),
        (6, 2)
    );
    let events: Vec<_> = observed.try_iter().collect();
    assert_eq!(events.len(), 3);
    let id = &events[0].0;
    assert!(!id.is_empty());
    assert!(events.iter().all(|(message, _)| message == id));
    assert_eq!(
        events
            .iter()
            .map(|(_, event)| event.as_str())
            .collect::<Vec<_>>(),
        ["start:", "delta:prt_0:预览", "failed:"]
    );
    assert_eq!(
        sessions.appended().iter().map(outline).collect::<Vec<_>>(),
        ["User:text"]
    );
}

/// 只拒绝最后一块：前缀已确认，失败要归回本次尝试，不能发布成功或回填前缀。
#[tokio::test]
async fn rejected_final_append_preserves_the_prefix_and_fails_the_current_attempt() {
    let mut accounting = Vec::new();
    for end in [End::Limit, End::Failure, End::Eof] {
        let model = TestModel(move |_| {
            Ok(prepared(move |_| {
                futures_util::stream::iter(stream(end)).boxed()
            }))
        });
        let (ctx, sessions) = loop_with_sessions(model).await;
        sessions.refuse_appends_after(3);
        let observed = observe(&ctx);
        let report = LoopEngine::new()
            .with_plugin_ctx(ctx)
            .create(input())
            .unwrap()
            .run()
            .await;
        assert_eq!(report.outcome, LoopOutcome::Failed, "{end:?}");
        assert_eq!(report.errors[0].phase, ErrorPhase::ModelRequest);
        assert_eq!(report.turns.len(), 1);
        let messages = sessions.appended();
        assert_eq!(
            messages.iter().map(outline).collect::<Vec<_>>(),
            ["User:text", "Assistant:text", "Assistant:thinking"]
        );
        for (message, id) in messages[1..].iter().zip(["first", "second"]) {
            let body = message.conversation().unwrap();
            assert_eq!(body.head.id.0, id);
            // 第一次尝试在被替代时已按 abandoned 落盘；第二次尝试的末块追加被拒绝，没有终态写入。
            assert!(body.usage.is_none());
            assert_eq!(
                body.stop_reason.as_deref(),
                (id == "first").then_some("abandoned")
            );
        }
        let events: Vec<_> = observed.try_iter().collect();
        assert_eq!(
            events
                .iter()
                .map(|(id, event)| (id.as_str(), event.as_str()))
                .collect::<Vec<_>>(),
            [
                ("first", "start:model"),
                ("first", "block:prt_0"),
                ("first", "abandoned:model"),
                ("second", "start:fallback"),
                ("second", "block:prt_0"),
                ("second", "delta:prt_1:回答"),
                ("second", "block:prt_1"),
                ("second", "failed:fallback"),
            ],
            "{end:?}"
        );
        let turn = &report.turns[0];
        assert_eq!(turn.usage, report.usage);
        accounting.push((
            turn.model_submitted,
            report.usage.model_requests,
            report.usage.prompt_tokens,
            report.usage.completion_tokens,
        ));
    }
    assert_eq!(
        accounting,
        [(true, 1, 19, 7); 3],
        "依次为正常终帧、失败终帧、无终帧"
    );
}

/// 非末块也可能拒写。终帧包含缺失工具块时，用终帧计量，不提前交付工具。
#[tokio::test]
async fn rejected_prefix_counts_only_observed_usage_and_never_dispatches_tools() {
    for (stop, tokens) in [("block", 5), ("retry", 5), ("tail", 11), ("failure", 17)] {
        let model = TestModel(move |_| {
            Ok(prepared(move |_| {
                let first = replied_text("prefix");
                let tool = tool_block("pending", "not dispatched");
                let mut chunks = vec![
                    start("first", 1),
                    Chunk::BlockCompleted {
                        block_index: 0,
                        block: first.clone(),
                    },
                    Chunk::Usage(ModelUsage {
                        input_tokens: 5,
                        ..Default::default()
                    }),
                ];
                chunks.push(match stop {
                    "block" => Chunk::BlockCompleted {
                        block_index: 1,
                        block: tool,
                    },
                    "retry" => start("second", 2),
                    "tail" => reply(vec![first, tool], 11),
                    "failure" => Chunk::Finish(Err(core_contracts::ModelFailure::from(
                        core_contracts::ErrorCategory::Internal,
                    )
                    .with_usage(Some(ModelUsage {
                        input_tokens: 17,
                        ..Default::default()
                    }))
                    .into())),
                    _ => unreachable!(),
                });
                futures_util::stream::iter(chunks).boxed()
            }))
        });
        let (ctx, sessions) = loop_with_sessions(model).await;
        sessions.refuse_appends_after(1);
        let report = LoopEngine::new()
            .with_plugin_ctx(ctx)
            .create(input())
            .unwrap()
            .run()
            .await;
        assert_eq!(report.outcome, LoopOutcome::Failed, "{stop}");
        assert_eq!(report.turns.len(), 1);
        assert!(report.turns[0].model_submitted);
        assert_eq!(report.turns[0].usage, report.usage);
        assert_eq!(
            (
                report.usage.model_requests,
                report.usage.prompt_tokens,
                report.usage.tool_calls
            ),
            (1, tokens, 0),
            "{stop}"
        );
        assert_eq!(report.turns[0].phases[2].result, PhaseResult::NotExecuted);
        assert_eq!(
            sessions.appended().iter().map(outline).collect::<Vec<_>>(),
            ["User:text"]
        );
    }
}
