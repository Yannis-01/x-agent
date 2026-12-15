//! `tool_call` 模块的单测：hash、key 规范化、窗口与阈值、整链间隔否决、自愈与幂等。

use super::*;
use serde_json::json;

fn input(value: u64) -> serde_json::Value {
    json!({ "offset": value, "limit": 10 })
}

/// FNV-1a 32 位的标准测试向量。
#[test]
fn fnv1a_matches_reference_vectors() {
    assert_eq!(fnv1a_32(b""), 2_166_136_261_u32);
    assert_eq!(fnv1a_32(b"a"), 3_826_002_220_u32);
    assert_eq!(fnv1a_32(b"foobar"), 3_214_735_720_u32);
}

/// key 形如 `{name}:{JSON.stringify(input)}`。
#[test]
fn key_is_name_colon_compact_json() {
    assert_eq!(
        call_key("Read", &json!({"path": "a.txt", "limit": 10})),
        "Read:{\"path\":\"a.txt\",\"limit\":10}"
    );
}

/// 窗口内相同调用达到 10 次才命中，9 次不命中。
#[test]
fn threshold_needs_ten_identical_calls() {
    let mut detector = ToolCallDetector::new(&ToolCallLoopConfig::default());
    for index in 0_usize..9_usize {
        let result = detector.check(index as u64, "Read", &input(1_u64));
        assert!(!result.detected, "第 {index} 次不应命中");
    }
    let hit = detector.check(9_u64, "Read", &input(1_u64));
    assert!(hit.detected);
    assert_eq!(hit.r#type, Some(LoopType::ConsecutiveIdenticalToolCalls));
    assert_eq!(hit.count, 10_u32);
    assert_eq!(
        hit.detail.as_deref(),
        Some("Read:{\"offset\":1,\"limit\":10}")
    );
    // 幂等：命中后继续调用返回缓存结果。
    let again = detector.check(10_u64, "Read", &input(1_u64));
    assert_eq!(again, hit);
    assert_eq!(detector.retry_count(), 1_u32);
}

/// 参数不同就是不同 key，不累计。
#[test]
fn different_arguments_use_different_keys() {
    let mut detector = ToolCallDetector::new(&ToolCallLoopConfig::default());
    for index in 0_usize..20_usize {
        assert!(
            !detector
                .check(index as u64, "Read", &input(index as u64))
                .detected
        );
    }
}

/// 窗口只有 15 条：早期调用被淘汰后不再计入。
#[test]
fn window_evicts_old_calls() {
    let mut detector = ToolCallDetector::new(&ToolCallLoopConfig::default());
    for index in 0_usize..5_usize {
        detector.check(index as u64, "Read", &input(1_u64));
    }
    // 11 条不同调用把窗口填满，5 条相同调用被挤出去，窗口里只剩 0 条。
    for index in 0_usize..11_usize {
        detector.check(index as u64, "Grep", &input(index as u64 + 100_u64));
    }
    for index in 0_usize..4_usize {
        assert!(!detector.check(index as u64, "Read", &input(1_u64)).detected);
    }
}

/// 整链间隔否决：任一相邻间隔达到 15 分钟即整次否决。
#[test]
fn interval_veto_rejects_the_whole_chain() {
    let config = ToolCallLoopConfig::default();
    let mut vetoed = ToolCallDetector::new(&config);
    for index in 0_usize..9_usize {
        vetoed.check(index as u64, "Read", &input(1_u64));
    }
    // 第 10 次与第 9 次相隔正好 15 分钟：达到上限，整次否决。
    let last_before_veto = 8_u64;
    assert!(
        !vetoed
            .check(
                last_before_veto + config.max_interval_ms,
                "Read",
                &input(1_u64)
            )
            .detected
    );

    let mut accepted = ToolCallDetector::new(&config);
    for index in 0_usize..9_usize {
        accepted.check(index as u64, "Read", &input(1_u64));
    }
    // 相隔 15 分钟差 1 毫秒：仍然小于上限，命中。
    let hit = accepted.check(
        last_before_veto + config.max_interval_ms - 1_u64,
        "Read",
        &input(1_u64),
    );
    assert!(hit.detected, "全部相邻间隔都小于上限时命中");
    assert_eq!(hit.count, 10_u32);
}

/// 慢速轮询：次数够但间隔超限时不命中（不是分段计数）。
#[test]
fn slow_polling_is_not_flagged() {
    let config = ToolCallLoopConfig::default();
    let mut detector = ToolCallDetector::new(&config);
    for index in 0_usize..10_usize {
        // 每次调用相隔 20 分钟：超过 15 分钟上限，属于慢速轮询。
        let at = (index as u64) * 1_200_000_u64;
        assert!(!detector.check(at, "Read", &input(1_u64)).detected);
    }
}

/// 自愈纯函数：连续 15 轮非工具复读后清零重试计数。
#[test]
fn self_heal_resets_after_fifteen_quiet_turns() {
    // 未到轮数：只累加连续计数。
    assert_eq!(next_self_heal(2_u32, 4_u32, false, 15_u32), (2_u32, 5_u32));
    // 正好到轮数：重试计数与连续计数一起清零。
    assert_eq!(next_self_heal(2_u32, 14_u32, false, 15_u32), (0_u32, 0_u32));
    // 本轮是工具复读：连续计数清零，重试计数保留。
    assert_eq!(next_self_heal(2_u32, 4_u32, true, 15_u32), (2_u32, 0_u32));
}

/// 现实测器的自愈与计数清零一致。
#[test]
fn record_turn_drives_self_heal() {
    let config = ToolCallLoopConfig::default();
    let mut detector = ToolCallDetector::new(&config);
    for index in 0_usize..10_usize {
        detector.check(index as u64, "Read", &input(1_u64));
    }
    assert_eq!(detector.retry_count(), 1_u32);
    for _ in 0_usize..14_usize {
        detector.record_turn(false);
    }
    assert_eq!(detector.retry_count(), 1_u32, "14 轮还不到自愈阈值");
    assert_eq!(detector.non_tool_loop_turns(), 14_u32);
    detector.record_turn(false);
    assert_eq!(detector.retry_count(), 0_u32);
    assert_eq!(detector.non_tool_loop_turns(), 0_u32);
}

/// 放养标志短路工具复读检测。
#[test]
fn skip_detection_short_circuits_tool_loop() {
    let mut detector = ToolCallDetector::new(&ToolCallLoopConfig::default());
    detector.set_skip_detection(true);
    for index in 0_usize..20_usize {
        assert!(!detector.check(index as u64, "Read", &input(1_u64)).detected);
    }
    detector.reset();
    assert!(detector.skip_detection(), "reset 不清除放养标志");
    assert!(!detector.check(20_u64, "Read", &input(1_u64)).detected);
}

/// 总开关关闭时不入史也不检测。
#[test]
fn disabled_config_returns_none() {
    let config = ToolCallLoopConfig {
        enabled: false,
        ..ToolCallLoopConfig::default()
    };
    let mut detector = ToolCallDetector::new(&config);
    for index in 0_usize..20_usize {
        assert!(!detector.check(index as u64, "Read", &input(1_u64)).detected);
    }
    assert!(detector.window.is_empty());
}

/// 增量 hash 与"拼完整 key 再 hash"完全等价：入参再大也不改变 key 语义。
#[test]
fn incremental_key_hash_matches_full_key() {
    let cases = [
        serde_json::json!({}),
        serde_json::json!({"path": "notes.txt"}),
        serde_json::json!({"nested": {"list": [1, 2, 3], "text": "中文与 emoji 🚀"}}),
        serde_json::json!({"content": "x".repeat(200_000)}),
    ];
    for input in cases {
        let full = call_key("Write", &input);
        assert_eq!(
            call_key_hash("Write", &input),
            fnv1a_32(full.as_bytes()),
            "增量 hash 必须与整段 key 的 hash 一致"
        );
    }
    // 不同工具名不会碰撞成同一个 key。
    assert_ne!(
        call_key_hash("Read", &serde_json::json!({"path": "a"})),
        call_key_hash("Write", &serde_json::json!({"path": "a"}))
    );
}
