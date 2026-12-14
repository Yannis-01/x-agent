//! 检测器整体的单测：默认参数、会话隔离、总开关、放养、反馈文案、信号升级与状态生命周期。

use super::*;
use context_management_contracts::context::context_loopdetect::{
    FalsePositiveFilterConfig, LoopDetectionResult, LoopDetectorConfig, SamLayerConfig,
};
use serde_json::json;

const SENTENCE: &str = "The quick brown fox jumps over the lazy dog.";

fn repeat(sentence: &str, times: usize) -> String {
    (0_usize..times).map(|_| sentence).collect()
}

/// 小规模配置：把三层阈值按比例缩小，保持与生产相同的判定结构。
fn small_config() -> LoopDetectorConfig {
    LoopDetectorConfig {
        min_normalized_chars: 100_usize,
        dense_trigger_chars: 100_usize,
        timer_trigger_ms: 1_000_000_u64,
        sparse_trigger_chars: 1_000_000_usize,
        filter: FalsePositiveFilterConfig {
            min_display_width: 1_usize,
            max_display_width: 100_000_usize,
            omit: Vec::new(),
        },
        dense: SamLayerConfig {
            min_len: 44_usize,
            min_occ: 5_usize,
            window_chars: Some(5_000_usize),
            min_score: 100_u64,
            max_gap: 0_usize,
            skip_filters: false,
        },
        ..LoopDetectorConfig::default()
    }
}

fn detector() -> ContextLoopdetect {
    ContextLoopdetect::new(small_config(), ToolCallLoopConfig::default())
}

fn feed(detector: &ContextLoopdetect, session: &SessionId, text: &str) -> LoopDetectionResult {
    let mut result = LoopDetectionResult::none();
    let chars: Vec<char> = text.chars().collect();
    for chunk in chars.chunks(100_usize) {
        let piece: String = chunk.iter().collect();
        result = detector.check_content_at(0_u64, session, "msg-1", ContentDeltaKind::Text, &piece);
        if result.detected {
            return result;
        }
    }
    result
}

fn session() -> SessionId {
    SessionId::from("session-loopdetect-unit")
}

/// 默认参数与设计的常量一致。
#[test]
fn defaults_match_design_constants() {
    let config = ContextLoopdetect::default().config();
    assert!(config.enabled);
    assert_eq!(config.stream_history_max_chars, 50_000_usize);
    assert_eq!(config.timer_trigger_ms, 1_000_u64);
    assert_eq!(config.dense_trigger_chars, 500_usize);
    assert_eq!(config.sparse_trigger_chars, 5_000_usize);
    assert_eq!(config.min_normalized_chars, 1_000_usize);
    assert_eq!(config.dense.min_len, 40_usize);
    assert_eq!(config.dense.min_occ, 20_usize);
    assert_eq!(config.dense.min_score, 3_000_u64);
    assert_eq!(config.dense.max_gap, 40_usize);
    assert!(!config.dense.skip_filters);
    assert_eq!(config.sparse.min_len, 1_000_usize);
    assert_eq!(config.sparse.min_occ, 12_usize);
    assert_eq!(config.sparse.min_score, 10_000_u64);
    assert_eq!(config.sparse.max_gap, 500_usize);
    assert!(config.sparse.skip_filters);
}

/// 会话之间状态隔离。
#[test]
fn sessions_are_isolated() {
    let detector = detector();
    let first = session();
    let second = SessionId::from("session-loopdetect-other");
    let hit = feed(&detector, &first, &repeat(SENTENCE, 20_usize));
    assert!(hit.detected);
    assert!(detector.session_state(&first).content_detected);
    assert_eq!(detector.session_state(&first).content_retry_count, 1_u32);
    let other = detector.session_state(&second);
    assert!(!other.content_detected);
    assert_eq!(other.content_retry_count, 0_u32);
    // 另一个会话独立检测，互不影响。
    assert!(feed(&detector, &second, &repeat(SENTENCE, 20_usize)).detected);
    assert_eq!(detector.session_state(&first).content_retry_count, 1_u32);
}

/// 总开关关闭时两个入口都直接返回未检测。
#[test]
fn disabled_detector_returns_none() {
    let config = LoopDetectorConfig {
        enabled: false,
        ..small_config()
    };
    let tool_config = ToolCallLoopConfig {
        enabled: false,
        ..ToolCallLoopConfig::default()
    };
    let detector = ContextLoopdetect::new(config, tool_config);
    let session = session();
    assert!(!feed(&detector, &session, &repeat(SENTENCE, 20_usize)).detected);
    for index in 0_usize..20_usize {
        assert!(
            !detector
                .check_tool_call_at(index as u64, &session, "Read", &json!({"p": 1}))
                .detected
        );
    }
    assert_eq!(
        detector.session_state(&session),
        SessionLoopState::default()
    );
}

/// 放养标志置位后两个检测器都短路，`reset` 不清除它。
#[test]
fn skip_detection_applies_to_both_detectors() {
    let detector = detector();
    let session = session();
    detector.set_skip_detection(&session, true);
    assert!(!feed(&detector, &session, &repeat(SENTENCE, 20_usize)).detected);
    for index in 0_usize..20_usize {
        assert!(
            !detector
                .check_tool_call_at(index as u64, &session, "Read", &json!({"p": 1}))
                .detected
        );
    }
    detector.reset(&session);
    assert!(detector.session_state(&session).skip_detection);
    assert!(!feed(&detector, &session, &repeat(SENTENCE, 20_usize)).detected);
}

/// 四条反馈文案与两条展示文案按级别/类型区分。
#[test]
fn feedback_texts_match_design() {
    let detector = detector();
    let content_l1 = detector.feedback_text(
        LoopLevel::Warning,
        LoopType::ChantingIdenticalSentences,
        Some("ignored"),
    );
    assert!(content_l1.starts_with("<system-reminder>"));
    assert!(content_l1.contains("Repetition detected in your previous output."));
    assert!(!content_l1.contains("ignored"), "L1 不注入复读对象");
    assert!(content_l1.ends_with("</system-reminder>"));

    let content_l2 = detector.feedback_text(
        LoopLevel::Error,
        LoopType::ChantingIdenticalSentences,
        Some("repeated text"),
    );
    assert!(content_l2.contains("CRITICAL: Repetition loop persists."));
    assert!(content_l2.contains("'repeated text'"));

    let tool_l1 = detector.feedback_text(
        LoopLevel::Warning,
        LoopType::ConsecutiveIdenticalToolCalls,
        None,
    );
    assert!(tool_l1.contains("Tool-call repetition detected"));
    assert!(!tool_l1.contains("'{detail}'"));

    let tool_l2 = detector.feedback_text(
        LoopLevel::Error,
        LoopType::ConsecutiveIdenticalToolCalls,
        Some("Read:{}"),
    );
    assert!(tool_l2.contains("CRITICAL: Tool-call repetition loop persists."));
    assert!(tool_l2.contains("'Read:{}'"));

    assert_eq!(
        detector.loop_detected_message(false),
        "[Output detected loop, regenerating...]"
    );
    assert_eq!(
        detector.loop_detected_message(true),
        "[Output detected loop again, applying stricter measures...]"
    );
}

/// 首次命中是 warning 且不带 detail，再次命中升级为 error 并带 detail。
#[test]
fn signal_escalates_from_warning_to_error() {
    let detector = detector();
    let session = session();
    let first = feed(&detector, &session, &repeat(SENTENCE, 20_usize));
    let signal = detector
        .loop_detected_signal(&session, &first)
        .expect("命中的结果必须能构造信号");
    assert_eq!(signal.level, LoopLevel::Warning);
    assert_eq!(signal.retry_count, 1_u32);
    assert!(signal.detail.is_none());
    assert_eq!(signal.count, first.count);
    assert_eq!(signal.message, detector.loop_detected_message(false));

    detector.reset(&session);
    let second = feed(&detector, &session, &repeat(SENTENCE, 20_usize));
    assert!(second.detected);
    let signal = detector
        .loop_detected_signal(&session, &second)
        .expect("再次命中同样能构造信号");
    assert_eq!(signal.level, LoopLevel::Error);
    assert_eq!(signal.retry_count, 2_u32);
    assert_eq!(signal.detail, second.detail);
    assert_eq!(signal.message, detector.loop_detected_message(true));
}

/// 没有命中时不构造信号。
#[test]
fn signal_requires_detection() {
    let detector = detector();
    assert!(
        detector
            .loop_detected_signal(&session(), &LoopDetectionResult::none())
            .is_none()
    );
}

/// 工具复读经 API 端到端命中，并与内容检测状态独立。
#[test]
fn tool_loop_is_detected_through_api() {
    let detector = detector();
    let session = session();
    let mut result = LoopDetectionResult::none();
    for index in 0_usize..10_usize {
        result = detector.check_tool_call_at(index as u64, &session, "Read", &json!({"p": 1}));
    }
    assert!(result.detected);
    assert_eq!(result.r#type, Some(LoopType::ConsecutiveIdenticalToolCalls));
    let state = detector.session_state(&session);
    assert!(state.tool_detected);
    assert_eq!(state.tool_retry_count, 1_u32);
    assert_eq!(state.content_retry_count, 0_u32, "内容检测状态不受影响");
    assert!(!state.content_detected);
}

/// 自愈重置经 API 生效：连续 15 轮非工具复读后清零重试计数。
#[test]
fn record_turn_resets_retry_counts() {
    let detector = detector();
    let session = session();
    for index in 0_usize..10_usize {
        detector.check_tool_call_at(index as u64, &session, "Read", &json!({"p": 1}));
    }
    assert_eq!(detector.session_state(&session).tool_retry_count, 1_u32);
    for _ in 0_usize..15_usize {
        detector.record_turn(&session, false, false);
    }
    let state = detector.session_state(&session);
    assert_eq!(state.tool_retry_count, 0_u32);
    assert_eq!(state.non_tool_loop_turns, 0_u32);
}

/// `reset` 清掉本轮的命中缓存与历史，但保留重试计数与放养标志。
#[test]
fn reset_clears_per_turn_state_only() {
    let detector = detector();
    let session = session();
    assert!(feed(&detector, &session, &repeat(SENTENCE, 20_usize)).detected);
    assert!(detector.session_state(&session).content_detected);
    detector.reset(&session);
    let state = detector.session_state(&session);
    assert!(!state.content_detected);
    assert_eq!(state.content_retry_count, 1_u32);
    assert!(!state.skip_detection);
}

/// 会话关闭后状态被释放。
#[test]
fn session_close_releases_state() {
    let detector = detector();
    let session = session();
    assert!(feed(&detector, &session, &repeat(SENTENCE, 20_usize)).detected);
    assert_ne!(
        detector.session_state(&session),
        SessionLoopState::default()
    );
    detector.on_session_closed(&session);
    assert_eq!(
        detector.session_state(&session),
        SessionLoopState::default()
    );
}

/// 命中后恢复决策从 L1 升到 L2，L2 之后进入放养。
#[test]
fn recovery_escalates_and_parks_after_l2() {
    let detector = detector();
    let session = session();
    let first = feed(&detector, &session, &repeat(SENTENCE, 20_usize));
    assert!(first.detected);
    assert_eq!(
        detector.recover(&session, &first),
        LoopRecoveryAction::Abort {
            level: LoopLevel::Warning,
            loop_type: LoopType::ChantingIdenticalSentences,
        }
    );
    // 同一轮的后续命中不再重复中止（检测缓存会持续返回同一命中）。
    assert_eq!(
        detector.recover(&session, &first),
        LoopRecoveryAction::Continue
    );
    let outcome = detector.on_turn_end(&session);
    assert!(outcome.retried);
    assert_eq!(outcome.content_retry_count, 1_u32);
    assert!(!outcome.skip_detection);

    // 重试轮再次命中：升到 L2 并置放养。
    detector.reset(&session);
    let second = feed(&detector, &session, &repeat(SENTENCE, 20_usize));
    assert!(second.detected);
    assert_eq!(
        detector.recover(&session, &second),
        LoopRecoveryAction::Abort {
            level: LoopLevel::Error,
            loop_type: LoopType::ChantingIdenticalSentences,
        }
    );
    let state = detector.session_state(&session);
    assert_eq!(state.content_retry_count, 2_u32);
    // L2 之后放养：本用户轮次内不再检测复读。
    assert!(state.skip_detection);
    detector.reset(&session);
    assert!(
        !state.skip_detection || !feed(&detector, &session, &repeat(SENTENCE, 20_usize)).detected,
        "同一用户轮次内 L2 之后不再命中"
    );
    // 新的用户输入重新武装检测。
    detector.on_loop_start(&session);
    assert!(!detector.session_state(&session).skip_detection);
    assert!(feed(&detector, &session, &repeat(SENTENCE, 20_usize)).detected);
}

/// 未命中时恢复决策是继续；轮末消费登记后自愈清零。
#[test]
fn turn_end_consumes_pending_and_self_heals() {
    let detector = detector();
    let session = session();
    assert_eq!(
        detector.recover(&session, &LoopDetectionResult::none()),
        LoopRecoveryAction::Continue
    );
    let first = feed(&detector, &session, &repeat(SENTENCE, 20_usize));
    assert_eq!(
        detector.recover(&session, &first),
        LoopRecoveryAction::Abort {
            level: LoopLevel::Warning,
            loop_type: LoopType::ChantingIdenticalSentences,
        }
    );
    // 中止轮记一次复读：不清零。
    let retried = detector.on_turn_end(&session);
    assert!(retried.retried);
    assert!(!retried.self_healed);
    assert_eq!(retried.content_retry_count, 1_u32);
    // 干净轮：内容重试计数清零（自愈）。
    detector.reset(&session);
    let clean = detector.on_turn_end(&session);
    assert!(!clean.retried);
    assert!(clean.self_healed);
    assert_eq!(clean.content_retry_count, 0_u32);
}

/// 新一轮用户输入清理本轮中间态，保留重试计数与放养标志。
#[test]
fn loop_start_clears_per_turn_state_only() {
    let detector = detector();
    let session = session();
    let first = feed(&detector, &session, &repeat(SENTENCE, 20_usize));
    assert!(first.detected);
    let _ = detector.recover(&session, &first);
    detector.on_loop_start(&session);
    let state = detector.session_state(&session);
    assert!(!state.content_detected);
    assert_eq!(state.content_retry_count, 1_u32);
    assert!(!state.skip_detection);
}

/// 工具复读命中时同样给出中止决策与工具类型。
#[test]
fn tool_recovery_aborts_with_tool_loop_type() {
    let config = ToolCallLoopConfig {
        window_size: 4_usize,
        repeat_threshold: 2_usize,
        ..ToolCallLoopConfig::default()
    };
    let detector = ContextLoopdetect::new(LoopDetectorConfig::default(), config);
    let session = session();
    let input = json!({"path": "notes.txt"});
    let mut result = detector.check_tool_call_at(0_u64, &session, "Read", &input);
    for _ in 0_usize..3_usize {
        if result.detected {
            break;
        }
        result = detector.check_tool_call_at(1_u64, &session, "Read", &input);
    }
    assert!(result.detected);
    assert_eq!(
        detector.recover(&session, &result),
        LoopRecoveryAction::Abort {
            level: LoopLevel::Warning,
            loop_type: LoopType::ConsecutiveIdenticalToolCalls,
        }
    );
    let outcome = detector.on_turn_end(&session);
    assert!(outcome.retried);
    assert_eq!(outcome.tool_retry_count, 1_u32);
}

/// 模型输出信号按 Agent 归因到会话：已登记的 Agent 命中即中止并暂存反馈。
#[test]
fn model_output_routes_by_agent_and_stashes_feedback() {
    use context_management_contracts::context::context_loopdetect::ModelOutputSignal;

    let detector = detector();
    let session = session();
    // 未登记的 Agent 不参与检测。
    assert_eq!(
        detector
            .on_model_output(
                None,
                Some("unknown-agent"),
                &ModelOutputSignal::Content {
                    kind: ContentDeltaKind::Text,
                    message_key: "unknown-agent:1".to_owned(),
                    delta: repeat(SENTENCE, 20_usize),
                },
            )
            .action,
        LoopRecoveryAction::Continue
    );
    detector.bind_agent("agent-1", &session);
    let outcome = detector.on_model_output(
        None,
        Some("agent-1"),
        &ModelOutputSignal::Content {
            kind: ContentDeltaKind::Text,
            message_key: "agent-1:1".to_owned(),
            delta: repeat(SENTENCE, 20_usize),
        },
    );
    assert!(outcome.signal.is_some(), "命中后要发布 loop.detected 信号");
    assert_eq!(
        outcome.action,
        LoopRecoveryAction::Abort {
            level: LoopLevel::Warning,
            loop_type: LoopType::ChantingIdenticalSentences,
        }
    );
    // 命中后反馈已暂存，由下一轮注入；重试计数按命中累加。
    assert!(detector.take_feedback(&session).is_some());
    assert_eq!(detector.session_state(&session).content_retry_count, 1_u32);
}

/// 会话关闭同时清掉它的 Agent 归属：同一 Agent 之后不再归到该会话。
#[test]
fn session_close_releases_agent_bindings() {
    let detector = detector();
    let session = session();
    detector.bind_agent("agent-2", &session);
    assert_eq!(detector.session_of_agent("agent-2"), Some(session.clone()));
    detector.on_session_closed(&session);
    assert_eq!(detector.session_of_agent("agent-2"), None);
}

/// 中止后登记重试许可；重试轮开始清除，终止恢复后不再重试。
#[test]
fn retry_permission_follows_abort_and_retry_turn() {
    use context_management_contracts::context::context_loopdetect::ModelOutputSignal;

    let detector = detector();
    let session = session();
    detector.bind_agent("agent-r", &session);
    let content = |key: &str| ModelOutputSignal::Content {
        kind: ContentDeltaKind::Text,
        message_key: key.to_owned(),
        delta: repeat(SENTENCE, 20_usize),
    };
    assert!(!detector.should_retry(&session));
    let first = detector.on_model_output(None, Some("agent-r"), &content("agent-r:1"));
    assert!(first.action.is_abort());
    assert!(detector.should_retry(&session), "中止后应允许重试本轮");
    detector.clear_retry(&session);
    assert!(!detector.should_retry(&session));

    // 轮末消费中止登记后再次命中：重试许可重新登记，随后被终止恢复清除。
    detector.on_turn_end(&session);
    let second = detector.on_model_output(None, Some("agent-r"), &content("agent-r:2"));
    assert!(second.action.is_abort());
    assert!(detector.should_retry(&session));
    detector.terminate_recovery(&session);
    assert!(!detector.should_retry(&session));
    assert!(detector.session_state(&session).skip_detection);
}

/// 未执行工具调用补齐合成 tool_result：已有结果的不再补。
#[test]
fn pending_tool_results_fills_missing_results() {
    use context_management_contracts::ToolCallId;
    use context_management_contracts::session::{ConversationMessageExt, Message, MessageBlock};

    let detector = detector();
    let session = session();
    let assistant = Message::Assistant(ConversationMessageExt::new(vec![
        MessageBlock::ToolUse {
            id: ToolCallId::new("call-1".to_owned()),
            name: "Read".to_owned(),
            input: serde_json::json!({}),
        },
        MessageBlock::ToolUse {
            id: ToolCallId::new("call-2".to_owned()),
            name: "Read".to_owned(),
            input: serde_json::json!({}),
        },
    ]));
    let answered = Message::Tool(ConversationMessageExt::new(vec![
        MessageBlock::ToolResult {
            tool_use_id: ToolCallId::new("call-1".to_owned()),
            content: serde_json::Value::String("done".to_owned()),
            is_error: false,
        },
    ]));
    let messages = vec![assistant, answered];
    let filled = detector.pending_tool_results(&session, &messages);
    assert_eq!(filled.len(), 1_usize, "只补未执行的那一个工具调用");
    let text = filled[0]
        .blocks()
        .iter()
        .find_map(|block| match block {
            MessageBlock::ToolResult {
                tool_use_id,
                content,
                ..
            } => {
                assert_eq!(tool_use_id, &ToolCallId::new("call-2".to_owned()));
                content.as_str().map(str::to_owned)
            }
            _ => None,
        })
        .expect("synthetic tool result");
    assert!(text.contains("tool execution skipped"));
}

/// compact 请求来源命中：直接终止，不暂存反馈、不登记重试。
#[test]
fn compact_source_terminates_without_recovery() {
    use context_management_contracts::context::context_loopdetect::ModelOutputSignal;

    let detector = detector();
    let session = session();
    detector.bind_agent("agent-c", &session);
    detector.bind_request_source("agent-c", "compact");
    let outcome = detector.on_model_output(
        None,
        Some("agent-c"),
        &ModelOutputSignal::Content {
            kind: ContentDeltaKind::Text,
            message_key: "agent-c:1".to_owned(),
            delta: repeat(SENTENCE, 20_usize),
        },
    );
    assert!(outcome.action.is_abort());
    assert!(!detector.should_retry(&session));
    assert!(detector.session_state(&session).skip_detection);
}

/// 重试次数由本插件自己判断：命中累计超过 L1/L2 两次后不再要求重试。
#[test]
fn retry_cap_is_owned_by_the_plugin() {
    let detector = detector();
    let session = session();
    detector.bind_agent("agent-cap", &session);
    let content = |key: &str| {
        context_management_contracts::context::context_loopdetect::ModelOutputSignal::Content {
            kind: ContentDeltaKind::Text,
            message_key: key.to_owned(),
            delta: repeat(SENTENCE, 20_usize),
        }
    };
    // 三次命中共用同一会话：每次轮末消费登记、新输入重新武装检测。
    for round in 0_usize..3_usize {
        let outcome = detector.on_model_output(
            None,
            Some("agent-cap"),
            &content(&format!("agent-cap:{round}")),
        );
        assert!(
            outcome.action.is_abort(),
            "第 {} 次命中都中止",
            round + 1_usize
        );
        let state = detector.session_state(&session);
        assert_eq!(state.content_retry_count as usize, round + 1_usize);
        // L1 / L2 允许重试，第三次不再要求重试。
        assert_eq!(
            detector.should_retry(&session),
            round < 2_usize,
            "第 {} 次命中后的重试决策",
            round + 1_usize
        );
        detector.on_turn_end(&session);
        detector.on_loop_start(&session);
    }
}

/// 会话关闭同时释放以会话为路由键的请求来源，避免来源表按会话累积。
#[test]
fn session_close_releases_route_sources() {
    let detector = detector();
    let session = session();
    detector.bind_agent("agent-route", &session);
    detector.bind_request_source(session.as_str(), "compact");
    detector.bind_request_source("agent-route", "primary");
    assert_eq!(
        detector.request_source(session.as_str()).as_deref(),
        Some("compact")
    );
    detector.on_session_closed(&session);
    assert_eq!(detector.request_source(session.as_str()), None);
    assert_eq!(detector.request_source("agent-route"), None);
    assert_eq!(detector.session_of_agent("agent-route"), None);
}

/// 每次模型请求都是新的检测边界：换请求键后重新检测，命中缓存不跨请求复用。
#[test]
fn each_model_request_starts_a_fresh_detection_segment() {
    use context_management_contracts::context::context_loopdetect::ModelOutputSignal;

    let detector = detector();
    let session = session();
    detector.bind_agent("agent-seg", &session);
    let text = repeat(SENTENCE, 20_usize);

    // 第一次请求：命中 L1。
    let first_key = detector.begin_request(session.as_str());
    let first = detector.on_model_output(
        None,
        Some("agent-seg"),
        &ModelOutputSignal::Content {
            kind: ContentDeltaKind::Text,
            message_key: first_key.clone(),
            delta: text.clone(),
        },
    );
    assert!(first.action.is_abort());
    detector.reset_after_abort(&session);
    detector.on_turn_end(&session);

    // 第二次请求：同样的复读内容必须重新命中（而不是返回陈旧缓存），升级到 L2。
    let second_key = detector.begin_request(session.as_str());
    assert_ne!(first_key, second_key, "每次请求的键必须不同");
    let second = detector.on_model_output(
        None,
        Some("agent-seg"),
        &ModelOutputSignal::Content {
            kind: ContentDeltaKind::Text,
            message_key: second_key,
            delta: text,
        },
    );
    assert_eq!(
        second.action,
        LoopRecoveryAction::Abort {
            level: LoopLevel::Error,
            loop_type: LoopType::ChantingIdenticalSentences,
        }
    );
}
