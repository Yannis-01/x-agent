//! 误报过滤链：内容复读候选在命中前依次过四层过滤。
//!
//! 过滤链口径取自设计 AR-LD-C07：
//!
//! 1. URL：候选里出现 `://` 直接视为误报（重复的接口地址不是复读吟唱）；
//! 2. 路径片段：斜杠至少 2 个且不含代码符号时视为路径，不是复读；
//! 3. 代码符号占比：符号字符数 / 候选长度达到 5% 视为代码片段；
//! 4. 免检清单：命中清单的候选是正常重复的样板文本。
//!
//! 最后按**显示宽度**（CJK 计 2）过滤长度：`min_display_width` / `max_display_width`。
//! 稀疏层对这些过滤整体跳过（`SamLayerConfig::skip_filters`），由调用方传 `None` 实现。

use context_management_contracts::context::context_loopdetect::FalsePositiveFilterConfig;

/// 代码符号占比阈值：达到它就判定为代码片段而不是自然语言复读。
const CODE_SYMBOL_RATIO: f64 = 0.05_f64;
/// 视为「代码符号」的字符集合（第一层路径判定用的子集见 [`PATH_CODE_SYMBOLS`]）。
const CODE_SYMBOLS: [char; 24] = [
    '(', ')', '{', '}', '[', ']', '=', ';', '<', '>', '+', '-', '*', '/', '_', '"', '\'', '`', '|',
    '&', '#', '$', '\\', '~',
];
/// 路径判定：候选里只要出现其中任一字符，就不当路径处理（`/[()={};]/`）。
const PATH_CODE_SYMBOLS: [char; 6] = ['(', ')', '=', '{', '}', ';'];

/// 误报过滤器。
pub(super) struct FalsePositiveFilter {
    config: FalsePositiveFilterConfig,
}

impl FalsePositiveFilter {
    /// 用配置构造过滤器。
    pub(super) fn new(config: &FalsePositiveFilterConfig) -> Self {
        Self {
            config: config.clone(),
        }
    }

    /// 候选是否应被判定为误报。
    pub(super) fn is_false_positive(&self, candidate: &str) -> bool {
        let width = display_width(candidate);
        if width < self.config.min_display_width || width > self.config.max_display_width {
            return true;
        }
        if candidate.contains("://") {
            return true;
        }
        if is_path_like(candidate) {
            return true;
        }
        if code_symbol_ratio_reached(candidate) {
            return true;
        }
        self.config
            .omit
            .iter()
            .any(|entry| !entry.is_empty() && candidate.contains(entry.as_str()))
    }
}

/// 文本的显示宽度：CJK、全角与常见 emoji 计 2，其余计 1。
///
/// 长度过滤按显示宽度而不是字符数，与设计一致（AR-LD-C07「minLen/maxLen 按显示宽度过滤」）。
pub(super) fn display_width(text: &str) -> usize {
    text.chars()
        .map(|ch| if is_wide(ch) { 2_usize } else { 1_usize })
        .sum()
}

/// 是否宽字符（占两列）。
fn is_wide(ch: char) -> bool {
    let code = ch as u32;
    matches!(
        code,
        0x1100..=0x115F
            | 0x2E80..=0x303E
            | 0x3041..=0x33FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xA000..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F300..=0x1F64F
            | 0x1F900..=0x1F9FF
            | 0x20000..=0x3FFFD
    )
}

/// 路径片段判定：斜杠至少 2 个且完全没有代码符号。
fn is_path_like(candidate: &str) -> bool {
    let slashes = candidate.chars().filter(|ch| *ch == '/').count();
    if slashes < 2_usize {
        return false;
    }
    !candidate.chars().any(|ch| PATH_CODE_SYMBOLS.contains(&ch))
}

/// 代码符号占比是否达到阈值。
fn code_symbol_ratio_reached(candidate: &str) -> bool {
    let mut total = 0_usize;
    let mut symbols = 0_usize;
    for ch in candidate.chars() {
        total += 1_usize;
        if CODE_SYMBOLS.contains(&ch) {
            symbols += 1_usize;
        }
    }
    if total == 0_usize {
        return false;
    }
    (symbols as f64) / (total as f64) >= CODE_SYMBOL_RATIO
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_loopdetect/filters.rs"]
mod tests;
