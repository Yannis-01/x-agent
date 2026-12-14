//! `filters` 模块的单测：四层误报过滤与显示宽度。

use super::*;
use context_management_contracts::context::context_loopdetect::FalsePositiveFilterConfig;

fn config(min_display_width: usize, max_display_width: usize) -> FalsePositiveFilterConfig {
    FalsePositiveFilterConfig {
        min_display_width,
        max_display_width,
        omit: Vec::new(),
    }
}

/// ASCII 每字符 1 列。
#[test]
fn ascii_width_counts_one_per_char() {
    assert_eq!(display_width("abc"), 3_usize);
}

/// CJK 每字符 2 列：长度过滤按显示宽度而不是字符数。
#[test]
fn cjk_width_counts_two_per_char() {
    assert_eq!(display_width("中文"), 4_usize);
    assert_eq!(display_width("a中"), 3_usize);
}

/// 含 `://` 的候选视为 URL 误报。
#[test]
fn url_is_false_positive() {
    let filter = FalsePositiveFilter::new(&config(1_usize, 10_000_usize));
    assert!(filter.is_false_positive("see https://example.com/docs/reference/context-loopdetect"));
}

/// 斜杠至少两个且无代码符号时视为路径误报。
#[test]
fn path_is_false_positive() {
    let filter = FalsePositiveFilter::new(&config(1_usize, 10_000_usize));
    assert!(filter.is_false_positive("src/main/resources/templates/index.html"));
}

/// 代码符号占比达到 5% 的候选视为代码片段。
#[test]
fn code_symbol_ratio_is_false_positive() {
    let filter = FalsePositiveFilter::new(&config(1_usize, 10_000_usize));
    assert!(filter.is_false_positive("fn main() { let x = 1; }"));
}

/// 免检清单里的样板文本视为误报。
#[test]
fn omit_list_is_false_positive() {
    let filter = FalsePositiveFilter::new(&FalsePositiveFilterConfig {
        min_display_width: 1_usize,
        max_display_width: 10_000_usize,
        omit: vec!["All rights reserved.".to_owned()],
    });
    assert!(filter.is_false_positive("Copyright 2026. All rights reserved."));
}

/// 正常自然语言句子不误报。
#[test]
fn plain_sentence_is_not_false_positive() {
    let filter = FalsePositiveFilter::new(&config(40_usize, 5_000_usize));
    assert!(!filter.is_false_positive("The quick brown fox jumps over the lazy dog."));
}

/// 显示宽度不足或超长的候选择视为误报。
#[test]
fn width_bounds_filter_candidates() {
    let filter = FalsePositiveFilter::new(&config(40_usize, 60_usize));
    assert!(filter.is_false_positive("short text"));
    let filter = FalsePositiveFilter::new(&config(40_usize, 60_usize));
    assert!(!filter.is_false_positive("The quick brown fox jumps over the lazy dog."));
    // 30 个 CJK 字符的显示宽度是 60，刚好处在上界。
    let cjk: String = "上下文复读检测识别模型输出反复出现相同句子触发纠偏流程并重新生成"
        .chars()
        .take(30_usize)
        .collect();
    assert_eq!(display_width(&cjk), 60_usize);
    let filter = FalsePositiveFilter::new(&config(40_usize, 60_usize));
    assert!(!filter.is_false_positive(&cjk));
}
