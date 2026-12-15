//! `sam` 模块的单测：重复子串命中 / 未命中、链间隔否决、重叠不计与候选稳定性。

use super::*;
use context_management_contracts::context::context_loopdetect::SamLayerConfig;

/// 固定窗口的层参数，测试里用远小于生产阈值的数字缩短文本。
fn layer(min_len: usize, min_occ: usize, min_score: u64, max_gap: usize) -> SamLayerConfig {
    SamLayerConfig {
        min_len,
        min_occ,
        window_chars: None,
        min_score,
        max_gap,
        skip_filters: true,
    }
}

fn repeat(sentence: &str, times: usize) -> String {
    (0_usize..times).map(|_| sentence).collect()
}

/// 重复出现的句子被识别为同一子串，出现次数即链长。
#[test]
fn repeated_sentence_is_detected() {
    let sentence = "The quick brown fox jumps over the lazy dog.";
    let len = sentence.chars().count();
    let text = repeat(sentence, 25_usize);
    let chars: Vec<char> = text.chars().collect();
    let found = find_repeat(
        &chars,
        &layer(len, 20_usize, (len * 20_usize) as u64, 0_usize),
        None,
    )
    .expect("25 次重复必须命中");
    assert_eq!(found.text, sentence);
    assert_eq!(found.len, len);
    assert_eq!(found.count, 25_u32);
    assert_eq!(found.score, (len * 25_usize) as u64);
}

/// 没有重复到阈值的文本不命中。
#[test]
fn unique_text_is_not_detected() {
    let text: String = (0_usize..40_usize)
        .map(|index| format!("Sentence {index} is unique and unrelated. "))
        .collect();
    let chars: Vec<char> = text.chars().collect();
    assert!(find_repeat(&chars, &layer(40_usize, 20_usize, 300_u64, 40_usize), None).is_none());
}

/// 链间隔超限时整条链断开，低于出现次数阈值就不命中。
#[test]
fn gap_breaks_the_chain() {
    let sentence = "repeated-fragment-";
    let len = sentence.chars().count();
    // 每段填充互不相同，避免「句 + 填充」这个整体本身构成更长的重复。
    let text: String = (0_usize..5_usize)
        .map(|index| format!("{sentence}{index}-{}", "0123456789abcdef".repeat(7_usize)))
        .collect();
    let chars: Vec<char> = text.chars().collect();
    assert!(
        find_repeat(&chars, &layer(len, 5_usize, 1_u64, 5_usize), None).is_none(),
        "间隔 100 远大于 max_gap 5，必须断链"
    );
    // 放宽间隔后同样的文本可以命中，说明否决来自断链而不是候选缺失。
    assert!(find_repeat(&chars, &layer(len, 5_usize, 1_u64, 200_usize), None).is_some());
}

/// 重叠出现不计：`aaa` 在 `aaaaaa` 里只有 2 次非重叠出现。
#[test]
fn overlapping_occurrences_are_not_counted() {
    let chars: Vec<char> = "aaaaaa".chars().collect();
    assert!(find_repeat(&chars, &layer(3_usize, 3_usize, 1_u64, 0_usize), None).is_none());
    let found = find_repeat(&chars, &layer(3_usize, 2_usize, 1_u64, 0_usize), None)
        .expect("2 次非重叠出现应命中");
    assert_eq!(found.count, 2_u32);
}

/// 过滤链拒绝候选时继续看下一个候选，而不是把整层判定作废。
#[test]
fn filtered_candidate_falls_through() {
    use super::super::filters::FalsePositiveFilter;
    use context_management_contracts::context::context_loopdetect::FalsePositiveFilterConfig;

    let sentence = "The quick brown fox jumps over the lazy dog.";
    let len = sentence.chars().count();
    let text = repeat(sentence, 25_usize);
    let chars: Vec<char> = text.chars().collect();
    let filter = FalsePositiveFilter::new(&FalsePositiveFilterConfig {
        min_display_width: 10_000_usize,
        max_display_width: 20_000_usize,
        omit: Vec::new(),
    });
    assert!(
        find_repeat(
            &chars,
            &layer(len, 20_usize, 100_u64, 0_usize),
            Some(&filter)
        )
        .is_none(),
        "所有候选都太短，必须全部被过滤"
    );
}
