use super::{PendingStops, hook_output_reportable, hook_output_reportable_for_sse, hook_output_source, hook_output_text};
use hook_management_contracts::{HookBatchResult, HookOutcome, HookResult};
use hook_management_contracts::{HookDecision, HookEffects};

fn batch(stop_loop: bool, reason: Option<&str>) -> HookBatchResult {
    HookBatchResult {
        outcome: HookOutcome::Success,
        stop_loop,
        results: vec![HookResult {
            stop_loop,
            stop_reason: reason.map(str::to_owned),
            succeeded: true,
            ..Default::default()
        }],
        ..Default::default()
    }
}

#[test]
fn stop_loop_is_recorded_with_the_hook_reason() {
    let pending = PendingStops::default();
    pending.record("session-1", &batch(true, Some("stop requested by hook")));

    let stop = pending.take("session-1").expect("pending stop");
    assert_eq!(stop.reason, "stop requested by hook");
    assert!(pending.take("session-1").is_none());
}

#[test]
fn normal_completion_does_not_record_a_stop() {
    let pending = PendingStops::default();
    pending.record("session-1", &batch(false, None));
    assert!(pending.take("session-1").is_none());
}

#[test]
fn stop_without_a_reason_uses_the_compatibility_default() {
    let pending = PendingStops::default();
    pending.record("session-1", &batch(true, None));
    assert_eq!(
        pending.take("session-1").unwrap().reason,
        "Hook requested stop."
    );
}

#[test]
fn clearing_a_session_discards_a_stale_stop() {
    let pending = PendingStops::default();
    pending.record("session-1", &batch(true, Some("stale")));
    pending.clear("session-1");
    assert!(pending.take("session-1").is_none());
}

/// 空批次与静默成功不产生 `session.hook_output`，客户端不会把内部批次结构当作 hook 输出。
#[test]
fn silent_success_is_not_reported_as_hook_output() {
    let mut empty = HookBatchResult::default();
    empty
        .diagnostics
        .push("hook.field_unsupported:method".into());
    assert!(!hook_output_reportable(&empty));

    let mut succeeded = batch(false, None);
    succeeded.generation = 8;
    assert!(!hook_output_reportable(&succeeded));
}

/// 阻断、失败、系统消息、停止续推、改写输入和展示内容都是客户端需要看到的事实。
#[test]
fn blocking_and_informative_batches_are_reported() {
    let denied = HookBatchResult {
        decision: Some(HookDecision::Deny),
        ..Default::default()
    };
    assert!(hook_output_reportable(&denied));

    let blocking = HookBatchResult {
        blocking_errors: vec!["blocked".into()],
        ..Default::default()
    };
    assert!(hook_output_reportable(&blocking));

    let failed = HookBatchResult {
        outcome: HookOutcome::Failed,
        ..Default::default()
    };
    assert!(hook_output_reportable(&failed));

    let stop_loop = HookBatchResult {
        stop_loop: true,
        ..Default::default()
    };
    assert!(hook_output_reportable(&stop_loop));

    let updated_input = HookBatchResult {
        updated_input: Some(serde_json::json!({"rewritten": true})),
        ..Default::default()
    };
    assert!(hook_output_reportable(&updated_input));

    let display = HookBatchResult {
        results: vec![HookResult {
            effects: HookEffects {
                display_content: Some("display".into()),
                ..Default::default()
            },
            ..Default::default()
        }],
        ..Default::default()
    };
    assert!(hook_output_reportable(&display));

    let system = HookBatchResult {
        results: vec![HookResult {
            system_message: Some("message".into()),
            ..Default::default()
        }],
        ..Default::default()
    };
    assert!(hook_output_reportable(&system));

    let result_error = HookBatchResult {
        results: vec![HookResult {
            succeeded: false,
            ..Default::default()
        }],
        ..Default::default()
    };
    assert!(hook_output_reportable(&result_error));
}

/// 模型侧上下文不是用户可见输出：已由 host.deliver / record 投递，不再作为发布理由。
#[test]
fn model_side_context_is_not_reported_as_hook_output() {
    let context = HookBatchResult {
        additional_contexts: vec!["context".into()],
        ..Default::default()
    };
    assert!(!hook_output_reportable(&context));

    let result_context = HookBatchResult {
        results: vec![HookResult {
            succeeded: true,
            additional_context: Some("context".into()),
            ..Default::default()
        }],
        ..Default::default()
    };
    assert!(!hook_output_reportable(&result_context));

    let instructions = HookBatchResult {
        results: vec![HookResult {
            succeeded: true,
            custom_instructions: Some("instruction".into()),
            ..Default::default()
        }],
        ..Default::default()
    };
    assert!(!hook_output_reportable(&instructions));
}

/// SSE 口径：hook_output 只在 SessionStart/Setup 批次有可展示内容时发布，
/// 其余声明式事件由 hook_execution 承担输出。
#[test]
fn only_startup_events_trigger_hook_output_sse() {
    let startup = HookBatchResult {
        results: vec![HookResult {
            system_message: Some("message".into()),
            ..Default::default()
        }],
        ..Default::default()
    };
    assert!(hook_output_reportable_for_sse("SessionStart", &startup));
    assert!(hook_output_reportable_for_sse("Setup", &startup));
    // systemMessage 是面向用户的显式消息通道：任何事件都发布纯文本（修订 2.5）。
    assert!(hook_output_reportable_for_sse("PreToolUse", &startup));
    assert!(hook_output_reportable_for_sse("UserPromptSubmit", &startup));
    assert!(hook_output_reportable_for_sse("Stop", &startup));

    let silent = HookBatchResult::default();
    assert!(!hook_output_reportable_for_sse("SessionStart", &silent));

    // 阻断是用户可见事实：任何事件都发布（用户必须看到为什么被拦）。
    let blocked = HookBatchResult {
        blocking_errors: vec!["blocked".into()],
        outcome: HookOutcome::Blocked,
        ..Default::default()
    };
    assert!(hook_output_reportable_for_sse("PreToolUse", &blocked));
    assert!(hook_output_reportable_for_sse("SessionStart", &blocked));

    // 仅执行失败诊断、无用户消息：非启动事件不发布（走 debug 日志）。
    let failed = HookBatchResult {
        outcome: HookOutcome::Failed,
        ..Default::default()
    };
    assert!(!hook_output_reportable_for_sse("UserPromptSubmit", &failed));

    let display = HookBatchResult {
        results: vec![HookResult {
            effects: HookEffects {
                display_content: Some("display".into()),
                ..Default::default()
            },
            ..Default::default()
        }],
        ..Default::default()
    };
    assert!(hook_output_reportable_for_sse("PostToolUse", &display));
}

/// SSE 口径：source 用语义化来源标识，不用声明式事件名。
#[test]
fn hook_output_source_is_semantic() {
    assert_eq!(hook_output_source("SessionStart"), "startup");
    assert_eq!(hook_output_source("Setup"), "startup");
    assert_eq!(hook_output_source("PreToolUse"), "hook");
}

/// SSE 口径：output 提取人类可读文本，优先 system_message，其次 display_content，
/// 最后 blocking_errors 拼接；绝不序列化批次 JSON。
#[test]
fn hook_output_text_extracts_readable_text() {
    let system = HookBatchResult {
        results: vec![HookResult {
            system_message: Some("system message".into()),
            effects: HookEffects {
                display_content: Some("display".into()),
                ..Default::default()
            },
            ..Default::default()
        }],
        ..Default::default()
    };
    assert_eq!(
        hook_output_text(&system).as_deref(),
        Some("system message")
    );

    let display = HookBatchResult {
        results: vec![HookResult {
            effects: HookEffects {
                display_content: Some("display".into()),
                ..Default::default()
            },
            ..Default::default()
        }],
        ..Default::default()
    };
    assert_eq!(hook_output_text(&display).as_deref(), Some("display"));

    let blocked = HookBatchResult {
        blocking_errors: vec!["first".into(), "second".into()],
        ..Default::default()
    };
    assert_eq!(hook_output_text(&blocked).as_deref(), Some("first\nsecond"));

    assert_eq!(hook_output_text(&HookBatchResult::default()), None);
}
