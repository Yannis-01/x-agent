//! `content` 模块的单测：检测前守卫、触发节流、历史截断、误报过滤、幂等与放养。

use super::*;
use context_management_contracts::context::context_loopdetect::{
    ContentDeltaKind, FalsePositiveFilterConfig, LoopDetectorConfig, SamLayerConfig,
};

/// 宽松过滤：去掉长度下限与免检清单，避免小文本被默认过滤链挡掉。
fn permissive() -> FalsePositiveFilterConfig {
    FalsePositiveFilterConfig {
        min_display_width: 1_usize,
        max_display_width: 100_000_usize,
        omit: Vec::new(),
    }
}

fn layer(min_len: usize, min_occ: usize, min_score: u64, max_gap: usize) -> SamLayerConfig {
    SamLayerConfig {
        min_len,
        min_occ,
        window_chars: Some(5_000_usize),
        min_score,
        max_gap,
        skip_filters: true,
    }
}

/// 小规模配置：保持与生产相同的判定结构，只把阈值按比例缩小。
fn base_config() -> LoopDetectorConfig {
    LoopDetectorConfig {
        min_normalized_chars: 100_usize,
        dense_trigger_chars: 100_usize,
        timer_trigger_ms: 1_000_000_u64,
        sparse_trigger_chars: 1_000_000_usize,
        filter: permissive(),
        dense: layer(44_usize, 5_usize, 100_u64, 0_usize),
        ..LoopDetectorConfig::default()
    }
}

fn repeat(sentence: &str, times: usize) -> String {
    (0_usize..times).map(|_| sentence).collect()
}

/// 默认使用同一条助手消息：流式历史按消息累积，测试不跨消息。
const MESSAGE: &str = "msg-1";

/// 按字符切成固定大小的增量。
fn chunks(text: &str, size: usize) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    chars
        .chunks(size)
        .map(|chunk| chunk.iter().collect())
        .collect()
}

/// 逐块喂到命中为止，返回命中的累计字符数与结果。
fn feed_until_detected(
    detector: &mut ContentDetector,
    text: &str,
    size: usize,
    now_ms: u64,
) -> (usize, LoopDetectionResult) {
    feed_message(detector, MESSAGE, text, size, now_ms)
}

/// 指定消息标识的喂入版本。
fn feed_message(
    detector: &mut ContentDetector,
    message: &str,
    text: &str,
    size: usize,
    now_ms: u64,
) -> (usize, LoopDetectionResult) {
    let mut consumed = 0_usize;
    for piece in chunks(text, size) {
        consumed += piece.chars().count();
        let result = detector.check(now_ms, message, ContentDeltaKind::Text, &piece);
        if result.detected {
            return (consumed, result);
        }
    }
    (consumed, LoopDetectionResult::none())
}

/// 闭合的代码围栏连同内容一起被剥离。
#[test]
fn strip_code_fences_removes_closed_blocks() {
    assert_eq!(strip_code_fences("a```code```b"), "ab");
    assert_eq!(strip_code_fences("```only code```"), "");
    assert_eq!(
        strip_code_fences("keep```one```keep```two```keep"),
        "keepkeepkeep"
    );
}

/// 未闭合的围栏删到文本结尾。
#[test]
fn strip_code_fences_removes_unclosed_tail() {
    assert_eq!(strip_code_fences("text```unclosed"), "text");
    assert_eq!(strip_code_fences("no fence"), "no fence");
}

/// 连续重复字符的游程压到最多两个。
#[test]
fn deduplicate_consecutive_collapses_runs() {
    assert_eq!(deduplicate_consecutive("aaabbbcc"), "aabbcc");
    assert_eq!(deduplicate_consecutive("aaaaa"), "aa");
    assert_eq!(deduplicate_consecutive("normal text"), "normal text");
    assert_eq!(deduplicate_consecutive("a  b"), "a  b");
    assert_eq!(
        deduplicate_consecutive("see https://example.com"),
        "see https://example.com"
    );
}

/// 归一化 = 剥离围栏 + 去重。
#[test]
fn normalize_applies_both_guards() {
    assert_eq!(normalize("aa```x```bb"), "aabb");
    assert_eq!(normalize("aaaa```x```bbb"), "aabb");
}

/// 归一化后长度不足时不建 SAM，直接返回未检测。
#[test]
fn short_history_is_not_detected() {
    let config = LoopDetectorConfig {
        min_normalized_chars: 1_000_usize,
        ..base_config()
    };
    let mut detector = ContentDetector::new(&config, 0_u64);
    let text = repeat("The quick brown fox jumps over the lazy dog.", 14_usize);
    let (consumed, result) = feed_until_detected(&mut detector, &text, 100_usize, 0_u64);
    assert_eq!(consumed, 616_usize);
    assert!(!result.detected);
}

/// 默认配置下累计 500 字符触发密集检测，命中要等到得分达到 3000。
#[test]
fn default_dense_trigger_uses_accumulated_chars() {
    let sentence = "The quick brown fox jumps over the lazy dog.";
    let text = repeat(sentence, 100_usize);
    let mut detector = ContentDetector::new(&LoopDetectorConfig::default(), 0_u64);
    let (consumed, result) = feed_until_detected(&mut detector, &text, 100_usize, 0_u64);
    assert!(result.detected, "默认配置必须能命中重复句");
    assert_eq!(result.r#type, Some(LoopType::ChantingIdenticalSentences));
    assert_eq!(consumed % 500_usize, 0_usize, "只在 500 字符触发点检测");
    assert!(
        consumed >= 3_000_usize,
        "得分阈值 3000 要求足量重复，实际 {consumed}"
    );
}

/// 字符触发被抬高后，定时器条件单独成立也能触发检测。
#[test]
fn timer_trigger_runs_detection() {
    let sentence = "The quick brown fox jumps over the lazy dog.";
    let config = LoopDetectorConfig {
        dense_trigger_chars: 1_000_000_usize,
        timer_trigger_ms: 1_000_u64,
        dense: layer(44_usize, 20_usize, 100_u64, 0_usize),
        ..base_config()
    };
    let mut detector = ContentDetector::new(&config, 0_u64);
    let pieces = chunks(&repeat(sentence, 25_usize), 100_usize);
    // 前 9 块共 900 字符：字符触发被抬起、定时器未到，都不检测。
    for (index, piece) in pieces.iter().take(9_usize).enumerate() {
        let now = (index as u64) * 100_u64;
        assert!(
            !detector
                .check(now, MESSAGE, ContentDeltaKind::Thinking, piece)
                .detected
        );
    }
    // 距首次检测满 1000ms：下一个增量触发定时器条件。
    let result = detector.check(
        1_000_u64,
        MESSAGE,
        ContentDeltaKind::Thinking,
        &pieces[9_usize],
    );
    assert!(result.detected, "定时器条件必须独立触发检测");
}

/// 稀疏层由累计 5000 字符（此处按比例缩小）单独触发。
#[test]
fn sparse_trigger_uses_own_threshold() {
    let config = LoopDetectorConfig {
        dense_trigger_chars: 1_000_000_usize,
        timer_trigger_ms: 1_000_000_u64,
        sparse_trigger_chars: 100_usize,
        sparse: layer(20_usize, 12_usize, 100_u64, 2_usize),
        ..base_config()
    };
    let mut detector = ContentDetector::new(&config, 0_u64);
    let (consumed, result) = feed_until_detected(
        &mut detector,
        &repeat("abcdefghijklmnopqrst", 20_usize),
        100_usize,
        0_u64,
    );
    assert!(result.detected);
    assert_eq!(consumed, 300_usize, "15 次重复时首次满足稀疏层阈值");
}

/// 稀疏层跳过误报过滤：同样的 URL 形态候选在密集层被过滤，在稀疏层能命中。
#[test]
fn sparse_layer_skips_false_positive_filters() {
    let candidate = "ab://cd://ef://gh://ij://kl";
    let len = candidate.chars().count();
    let config = LoopDetectorConfig {
        dense_trigger_chars: 100_usize,
        timer_trigger_ms: 1_000_000_u64,
        sparse_trigger_chars: 100_usize,
        dense: SamLayerConfig {
            skip_filters: false,
            ..layer(len, 12_usize, 100_u64, 2_usize)
        },
        sparse: SamLayerConfig {
            skip_filters: true,
            ..layer(len, 12_usize, 100_u64, 2_usize)
        },
        ..base_config()
    };
    let mut detector = ContentDetector::new(&config, 0_u64);
    let (consumed, result) = feed_until_detected(
        &mut detector,
        &repeat(candidate, 20_usize),
        100_usize,
        0_u64,
    );
    assert!(result.detected, "稀疏层必须跳过误报过滤");
    assert_eq!(consumed, 400_usize);
}

/// 长度过滤按显示宽度：同样 30 字符，CJK 通过、ASCII 被过滤。
#[test]
fn display_width_filters_candidates() {
    let ascii = "abcdefghijklmnopqrstuvwxyzabcd";
    let cjk: String = "上下文复读检测识别模型输出反复出现相同句子触发纠偏流程并重新生成"
        .chars()
        .take(30_usize)
        .collect();
    assert_eq!(ascii.chars().count(), 30_usize);
    assert_eq!(cjk.chars().count(), 30_usize);

    let config_with = |min_display_width: usize| LoopDetectorConfig {
        filter: FalsePositiveFilterConfig {
            min_display_width,
            max_display_width: 5_000_usize,
            omit: Vec::new(),
        },
        // 出现次数阈值设为 10：10 次重复里只有 30 字符那个候选能达标，更长候选的次数不够，
        // 判定结果只取决于 30 字符候选的显示宽度；这里必须打开误报过滤。
        dense: SamLayerConfig {
            skip_filters: false,
            ..layer(30_usize, 10_usize, 100_u64, 2_usize)
        },
        ..base_config()
    };

    let mut ascii_detector = ContentDetector::new(&config_with(50_usize), 0_u64);
    let (_, ascii_result) = feed_until_detected(
        &mut ascii_detector,
        &repeat(ascii, 10_usize),
        100_usize,
        0_u64,
    );
    assert!(!ascii_result.detected, "显示宽度 30 < 50，必须被过滤");

    let mut cjk_detector = ContentDetector::new(&config_with(50_usize), 0_u64);
    let (_, cjk_result) =
        feed_until_detected(&mut cjk_detector, &repeat(&cjk, 10_usize), 100_usize, 0_u64);
    assert!(cjk_result.detected, "显示宽度 60 >= 50，必须命中");
}

/// 流式历史尾部上限按字符截断，只保留最近的内容。
#[test]
fn stream_history_is_capped_at_tail() {
    let config = LoopDetectorConfig {
        stream_history_max_chars: 1_000_usize,
        dense_trigger_chars: 1_000_000_usize,
        sparse_trigger_chars: 1_000_000_usize,
        ..base_config()
    };
    let mut detector = ContentDetector::new(&config, 0_u64);
    for index in 0_usize..10_usize {
        let piece = format!("{index}").repeat(500_usize);
        detector.check(0_u64, MESSAGE, ContentDeltaKind::Text, &piece);
    }
    assert_eq!(detector.history_chars, 1_000_usize);
    assert_eq!(detector.history.chars().count(), 1_000_usize);
    assert!(
        detector.history.ends_with(&"9".repeat(500_usize)),
        "保留的是尾部"
    );
}

/// 命中后幂等返回缓存结果，重试计数只累加一次。
#[test]
fn detection_is_idempotent_after_hit() {
    let mut detector = ContentDetector::new(&base_config(), 0_u64);
    let (_, first) = feed_until_detected(
        &mut detector,
        &repeat("The quick brown fox jumps over the lazy dog.", 20_usize),
        100_usize,
        0_u64,
    );
    assert!(first.detected);
    assert_eq!(detector.retry_count(), 1_u32);
    let again = detector.check(
        1_000_000_u64,
        MESSAGE,
        ContentDeltaKind::Text,
        &repeat("The quick brown fox jumps over the lazy dog.", 50_usize),
    );
    assert_eq!(again, first, "命中后返回同一份缓存结果");
    assert_eq!(detector.retry_count(), 1_u32, "幂等检查不累加计数");
}

/// 放养标志短路检测，且 `reset` 不清除它。
#[test]
fn skip_detection_short_circuits_and_survives_reset() {
    let mut detector = ContentDetector::new(&base_config(), 0_u64);
    detector.set_skip_detection(true);
    let (_, result) = feed_until_detected(
        &mut detector,
        &repeat("The quick brown fox jumps over the lazy dog.", 20_usize),
        100_usize,
        0_u64,
    );
    assert!(!result.detected, "放养后不检测");
    assert!(detector.history.is_empty(), "放养后不累积历史");
    detector.reset(0_u64);
    assert!(detector.skip_detection(), "reset 不清除放养标志");
    let (_, after) = feed_until_detected(
        &mut detector,
        &repeat("The quick brown fox jumps over the lazy dog.", 20_usize),
        100_usize,
        0_u64,
    );
    assert!(!after.detected);
}

/// 总开关关闭时直接返回未检测。
#[test]
fn disabled_config_returns_none() {
    let config = LoopDetectorConfig {
        enabled: false,
        ..base_config()
    };
    let mut detector = ContentDetector::new(&config, 0_u64);
    let result = detector.check(
        0_u64,
        MESSAGE,
        ContentDeltaKind::Text,
        &repeat("The quick brown fox jumps over the lazy dog.", 20_usize),
    );
    assert!(!result.detected);
}

/// 换助手消息时清空该段流式历史与命中缓存，重试计数保留。
#[test]
fn message_boundary_clears_stream_state() {
    let mut detector = ContentDetector::new(&base_config(), 0_u64);
    let (_, first) = feed_until_detected(
        &mut detector,
        &repeat("The quick brown fox jumps over the lazy dog.", 20_usize),
        100_usize,
        0_u64,
    );
    assert!(first.detected);
    assert_eq!(detector.retry_count(), 1_u32);
    let result = detector.check(0_u64, "msg-2", ContentDeltaKind::Text, "short");
    assert!(!result.detected, "新消息的历史从零开始，不可能立即命中");
    assert_eq!(detector.history, "short");
    assert_eq!(detector.retry_count(), 1_u32, "换消息不清重试计数");
    // 新消息里继续喂循环文本仍可再次命中，并升级重试计数。
    let (_, second) = feed_message(
        &mut detector,
        "msg-2",
        &repeat("The quick brown fox jumps over the lazy dog.", 20_usize),
        100_usize,
        0_u64,
    );
    assert!(second.detected);
    assert_eq!(detector.retry_count(), 2_u32);
}

/// 一段输出结束后流式历史容量被收缩：空闲会话不占着峰值内存。
#[test]
fn history_capacity_is_released_after_a_message() {
    let config = LoopDetectorConfig {
        dense_trigger_chars: 100_000_usize,
        sparse_trigger_chars: 100_000_usize,
        timer_trigger_ms: 10_000_000_u64,
        ..LoopDetectorConfig::default()
    };
    let mut detector = ContentDetector::new(&config, 0_u64);
    detector.check(0_u64, "message-1", ContentDeltaKind::Text, "重复内容");
    // 直接灌到接近上限，确认峰值容量远大于保留值。
    let big = "a".repeat(40_000_usize);
    detector.check(1_u64, "message-1", ContentDeltaKind::Text, &big);
    let peak = detector.history.capacity();
    assert!(peak >= 40_000_usize, "峰值容量应随历史增长，实际 {peak}");
    detector.reset(2_u64);
    assert!(detector.history.is_empty());
    assert!(
        detector.history.capacity() <= 8 * 1024_usize,
        "空闲会话只保留少量容量，实际 {}",
        detector.history.capacity()
    );
}
