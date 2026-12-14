//! 预览生成：截断按 UTF-16 code units 计数，优先落在换行边界。
//!
//! 设计稿 AR-TP-P02：`PREVIEW_SIZE = 2000` **字符**（UTF-16 code units，非字节），
//! `lastNewline > 0.5 × max` 时采用换行点，否则直切；`has_more` 标记是否截断。

/// 预览长度上限（UTF-16 code units）。
pub const PREVIEW_SIZE: usize = 2_000_usize;

/// 预览结果。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Preview {
    /// 预览正文。
    pub preview: String,
    /// 原始正文是否比预览长（即被截断）。
    pub has_more: bool,
}

/// 按 [`PREVIEW_SIZE`] 生成预览。
pub fn generate_preview(text: &str) -> Preview {
    generate_preview_with_limit(text, PREVIEW_SIZE)
}

/// 按给定上限生成预览。
///
/// 上限按 UTF-16 code units 计：代理对算两个单位，与消息历史的字符口径一致。
/// 截断点上最后一个换行若位于前半段之后（`last_newline > max / 2`）就按换行切，
/// 否则在恰好 `max` 个单位处直切；不切断代理对。
pub fn generate_preview_with_limit(text: &str, max_units: usize) -> Preview {
    let total = utf16_len(text);
    if total <= max_units {
        return Preview {
            preview: text.to_owned(),
            has_more: false,
        };
    }
    let cut = byte_index_at_utf16(text, max_units);
    let head = &text[..cut];
    let preview = match head.rfind('\n') {
        Some(newline_byte) => {
            let newline_units = utf16_len(&head[..newline_byte]);
            if newline_units > max_units / 2_usize {
                head[..newline_byte].to_owned()
            } else {
                head.to_owned()
            }
        }
        None => head.to_owned(),
    };
    Preview {
        preview,
        has_more: true,
    }
}

/// 字符串的 UTF-16 code units 长度（代理对算两个单位）。
pub fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// 前 `units` 个 UTF-16 code unit 对应的字节下标；不足时返回整串长度。
///
/// 只在完整字符边界停下，不会把代理对切成两半。
fn byte_index_at_utf16(text: &str, units: usize) -> usize {
    let mut used = 0_usize;
    for (byte_index, character) in text.char_indices() {
        let width = character.len_utf16();
        if used + width > units {
            return byte_index;
        }
        used += width;
    }
    text.len()
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_persist/preview.rs"]
mod tests;
