//! `context-persist` 预览生成的单元测试：2000 字符上限、换行边界与直切、`has_more`、
//! UTF-16 计数（代理对算两个单位）。

use super::*;

#[test]
fn short_text_is_returned_whole_without_more() {
    let preview = generate_preview("hello");
    assert_eq!(preview.preview, "hello");
    assert!(!preview.has_more);
}

#[test]
fn text_exactly_at_limit_is_not_truncated() {
    let text = "a".repeat(PREVIEW_SIZE);
    let preview = generate_preview(&text);
    assert_eq!(utf16_len(&preview.preview), PREVIEW_SIZE);
    assert!(!preview.has_more);
}

#[test]
fn long_text_without_newline_is_cut_at_limit() {
    let text = "b".repeat(PREVIEW_SIZE * 2_usize);
    let preview = generate_preview(&text);
    assert_eq!(utf16_len(&preview.preview), PREVIEW_SIZE);
    assert!(preview.has_more);
}

#[test]
fn preview_cuts_at_newline_when_it_is_past_the_half() {
    // 换行落在第 7 个单位（> 10 / 2），按换行边界截断。
    let text = "0123456\n89abcdefgh";
    let preview = generate_preview_with_limit(text, 10_usize);
    assert_eq!(preview.preview, "0123456");
    assert!(preview.has_more);
}

#[test]
fn preview_cuts_directly_when_newline_is_in_the_first_half() {
    // 换行落在第 4 个单位（<= 10 / 2），不用换行点，直接切满 10 个单位。
    let text = "aaaa\nbbbbbbbbbbbbbb";
    let preview = generate_preview_with_limit(text, 10_usize);
    assert_eq!(preview.preview, "aaaa\nbbbbb");
    assert!(preview.has_more);
}

#[test]
fn preview_counts_utf16_code_units_for_surrogate_pairs() {
    // 每个 emoji 在 UTF-16 里占两个单位，2000 单位只能放下 1000 个。
    let text = "😀".repeat(1_500_usize);
    let preview = generate_preview(&text);
    assert_eq!(utf16_len(&preview.preview), PREVIEW_SIZE);
    assert_eq!(preview.preview.chars().count(), 1_000_usize);
    assert!(preview.has_more);
}

#[test]
fn zero_limit_yields_empty_preview() {
    let preview = generate_preview_with_limit("abc", 0_usize);
    assert!(preview.preview.is_empty());
    assert!(preview.has_more);
}
