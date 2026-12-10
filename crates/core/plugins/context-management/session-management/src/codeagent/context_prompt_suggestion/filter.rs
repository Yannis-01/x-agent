//! 建议质量过滤（AR-PSG-03）：13 项检查，任一命中即丢弃候选。
//!
//! 设计稿只给出了阈值与少量正则原文（词数、长度、多句、格式、单词白名单、前缀标签），
//! 其余检查的常量与判定语义按设计稿的描述自拟，逐项标了 `TODO(design)`。为了不引入
//! `regex` 依赖，所有检查都是手写判定：词边界按 ASCII 字母数字判断，正则等价关系写在
//! 每个检查的注释里。
//!
//! 词数与多句判定对中日韩文本单独处理：词数按每两个表意文字计一个词（`count_words`），
//! 中文句末标点 `。！？` 也作为句子边界；只按空白切分时没有空白的中文整句会被算成 1 个词。

/// 建议的词数上限：超过即视为一段话而不是下一步输入（AR-PSG-03）。
pub const MAX_SUGGESTION_WORDS: usize = 12_usize;

/// 建议的字符数上限：达到即视为过长（`>=`，AR-PSG-03）。
pub const MAX_SUGGESTION_CHARS: usize = 100_usize;

/// 单词建议的白名单（AR-PSG-03）。
///
/// TODO(design): 设计稿称「ALLOWED_SINGLE_WORDS 16 词白名单」，但枚举出的清单是 17 个词；
/// 这里按清单全量实现，待设计稿对齐词数后复核。
pub const ALLOWED_SINGLE_WORDS: [&str; 17] = [
    "yes", "yeah", "yep", "yea", "yup", "sure", "ok", "okay", "push", "commit", "deploy", "stop",
    "continue", "check", "exit", "quit", "no",
];

/// 单词建议的中文白名单：与 [`ALLOWED_SINGLE_WORDS`] 同义，在同一处判定。
///
/// TODO(design): 设计稿只给了英文白名单；中文等价词按同义关系自拟，待设计稿确认。
pub const ALLOWED_SINGLE_WORDS_CJK: [&str; 14] = [
    "继续", "好的", "好", "是的", "对", "可以", "行", "提交", "推送", "部署", "停止", "退出",
    "检查", "开始",
];

/// `done` 检查的完成标记：候选只是对上一轮的收尾确认，不是下一步输入。
///
/// TODO(design): 设计稿未给正则原文，以下标记按语义自拟。
pub const DONE_MARKERS: [&str; 9] = [
    "done",
    "all done",
    "finished",
    "task complete",
    "that's it",
    "that is it",
    "nothing else",
    "no further action",
    "all set",
];

/// `meta_text` 检查的元信息文本：模型在描述建议本身，而不是给出建议。
///
/// TODO(design): 设计稿未给正则原文（只提到 `meta_text` 有 silence 变体），以下标记自拟。
pub const META_TEXT_MARKERS: [&str; 8] = [
    "here is a suggestion",
    "here's a suggestion",
    "here is the suggestion",
    "i suggest",
    "i would suggest",
    "this suggestion",
    "the suggestion is",
    "next message",
];

/// `meta_wrapped` 检查的元信息包裹前缀：整段候选被标签/代码块包起来。
///
/// TODO(design): 设计稿未给正则原文，以下包裹形式自拟。
pub const META_WRAPPED_PREFIXES: [&str; 4] = [
    "<suggestion>",
    "<next_input>",
    "```suggestion",
    "```next_input",
];

/// `meta_wrapped` 检查的元信息包裹后缀。
pub const META_WRAPPED_SUFFIXES: [&str; 2] = ["</suggestion>", "</next_input>"];

/// `error_message` 检查的错误消息标记：候选是错误文本而不是建议。
///
/// TODO(design): 设计稿未给正则原文，以下标记自拟。
pub const ERROR_MESSAGE_MARKERS: [&str; 9] = [
    "error",
    "failed",
    "failure",
    "cannot",
    "can't",
    "unable to",
    "exception",
    "traceback",
    "i'm sorry",
];

/// `evaluative` 检查的评价性短语：候选在评价上一轮输出，而不是下一步输入。
///
/// TODO(design): 设计稿未给正则原文，以下短语自拟。
pub const EVALUATIVE_MARKERS: [&str; 10] = [
    "thanks",
    "thank you",
    "that was helpful",
    "that's helpful",
    "great job",
    "good job",
    "nice work",
    "looks good",
    "perfect",
    "that worked",
];

/// `codeagent_voice` 检查的前缀：候选用助手的口吻写成，而不是用户输入。
///
/// 设计稿给出「按前缀正则（:369）」的口径，但未抄录正则原文。
///
/// TODO(design): 前缀清单自拟，待设计稿补正则原文后核对。
pub const CODEAGENT_VOICE_PREFIXES: [&str; 12] = [
    "i will",
    "i'll",
    "i can",
    "i could",
    "i have",
    "i've",
    "i am going to",
    "i'm going to",
    "i would",
    "let me",
    "we will",
    "we'll",
];

/// 命中的过滤项，`as_str` 即遥测与错误里的原因码。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FilterReason {
    /// 空结果预检：trim 后为空。
    Empty,
    /// 含完成标记。
    Done,
    /// 元信息文本。
    MetaText,
    /// 元信息包裹。
    MetaWrapped,
    /// 错误消息文本。
    ErrorMessage,
    /// 前缀标签：首个词后紧跟冒号加空白。
    PrefixedLabel,
    /// 单词建议且不在白名单。
    TooFewWords,
    /// 词数超过上限。
    TooManyWords,
    /// 字符数达到上限。
    TooLong,
    /// 多个句子。
    MultipleSentences,
    /// 含换行或 Markdown 强调。
    HasFormatting,
    /// 评价性短语。
    Evaluative,
    /// 助手口吻。
    CodeagentVoice,
}

impl FilterReason {
    /// 全部过滤项：供按原因码判定抑制类别（HTTP 端点与遥测）时枚举使用。
    pub const ALL: [Self; 13] = [
        Self::Empty,
        Self::Done,
        Self::MetaText,
        Self::MetaWrapped,
        Self::ErrorMessage,
        Self::PrefixedLabel,
        Self::TooFewWords,
        Self::TooManyWords,
        Self::TooLong,
        Self::MultipleSentences,
        Self::HasFormatting,
        Self::Evaluative,
        Self::CodeagentVoice,
    ];

    /// 原因码：遥测与 `SuggestionError` 共用。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::Done => "done",
            Self::MetaText => "meta_text",
            Self::MetaWrapped => "meta_wrapped",
            Self::ErrorMessage => "error_message",
            Self::PrefixedLabel => "prefixed_label",
            Self::TooFewWords => "too_few_words",
            Self::TooManyWords => "too_many_words",
            Self::TooLong => "too_long",
            Self::MultipleSentences => "multiple_sentences",
            Self::HasFormatting => "has_formatting",
            Self::Evaluative => "evaluative",
            Self::CodeagentVoice => "codeagent_voice",
        }
    }
}

/// 按 AR-PSG-03 的顺序逐项检查候选；返回第一个命中的过滤项。
///
/// 检查顺序与设计稿一致：空结果、done、meta_text、meta_wrapped、error_message、
/// prefixed_label、too_few_words、too_many_words、too_long、multiple_sentences、
/// has_formatting、evaluative、codeagent_voice。
pub fn should_filter_suggestion(text: &str) -> Option<FilterReason> {
    let text = text.trim();
    if text.is_empty() {
        return Some(FilterReason::Empty);
    }
    let normalized = text.to_lowercase();
    if contains_phrase(&normalized, &DONE_MARKERS) {
        return Some(FilterReason::Done);
    }
    if contains_phrase(&normalized, &META_TEXT_MARKERS) {
        return Some(FilterReason::MetaText);
    }
    if is_meta_wrapped(text) {
        return Some(FilterReason::MetaWrapped);
    }
    if contains_phrase(&normalized, &ERROR_MESSAGE_MARKERS) {
        return Some(FilterReason::ErrorMessage);
    }
    if has_prefixed_label(text) {
        return Some(FilterReason::PrefixedLabel);
    }
    let words = count_words(text);
    if words == 1
        && !is_slash_command(text)
        && !ALLOWED_SINGLE_WORDS.contains(&normalized.as_str())
        && !ALLOWED_SINGLE_WORDS_CJK.contains(&text)
    {
        return Some(FilterReason::TooFewWords);
    }
    if words > MAX_SUGGESTION_WORDS {
        return Some(FilterReason::TooManyWords);
    }
    if text.chars().count() >= MAX_SUGGESTION_CHARS {
        return Some(FilterReason::TooLong);
    }
    if has_multiple_sentences(text) {
        return Some(FilterReason::MultipleSentences);
    }
    if text.contains('\n') || text.contains('*') {
        return Some(FilterReason::HasFormatting);
    }
    if contains_phrase(&normalized, &EVALUATIVE_MARKERS) {
        return Some(FilterReason::Evaluative);
    }
    if starts_with_phrase(&normalized, &CODEAGENT_VOICE_PREFIXES) {
        return Some(FilterReason::CodeagentVoice);
    }
    None
}

/// 斜杠命令豁免：以 `/` 开头的输入是命令而不是自然语言建议。
fn is_slash_command(text: &str) -> bool {
    text.trim_start().starts_with('/')
}

/// 短语是否作为独立词出现：命中位置前后都不能是字母或数字。
fn contains_phrase(text: &str, phrases: &[&str]) -> bool {
    phrases.iter().any(|phrase| {
        let mut from = 0;
        while let Some(offset) = text[from..].find(phrase) {
            let start = from + offset;
            let end = start + phrase.len();
            let before_ok = !text[..start]
                .chars()
                .next_back()
                .is_some_and(char::is_alphanumeric);
            let after_ok = !text[end..]
                .chars()
                .next()
                .is_some_and(char::is_alphanumeric);
            if before_ok && after_ok {
                return true;
            }
            from = end;
        }
        false
    })
}

/// 文本是否以某个短语开头，且短语后是词边界。
fn starts_with_phrase(text: &str, phrases: &[&str]) -> bool {
    phrases.iter().any(|phrase| {
        text.strip_prefix(phrase)
            .is_some_and(|rest| !rest.chars().next().is_some_and(char::is_alphanumeric))
    })
}

/// 元信息包裹：整段候选以建议标签或建议代码块开头/结尾。
fn is_meta_wrapped(text: &str) -> bool {
    META_WRAPPED_PREFIXES
        .iter()
        .any(|prefix| text.starts_with(prefix))
        || META_WRAPPED_SUFFIXES
            .iter()
            .any(|suffix| text.ends_with(suffix))
}

/// 前缀标签判定，等价于 `^\w+:\s`：首个词由 ASCII 单词字符组成，其后紧跟冒号与空白。
fn has_prefixed_label(text: &str) -> bool {
    let mut end = 0;
    for (index, character) in text.char_indices() {
        if index == 0 && !is_word_char(character) {
            return false;
        }
        if is_word_char(character) {
            end = index + character.len_utf8();
            continue;
        }
        return character == ':' && text[end + 1..].starts_with(char::is_whitespace);
    }
    false
}

/// `\w` 的 ASCII 口径：字母、数字与下划线。
fn is_word_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_'
}

/// 候选的词数：按空白分段后逐段累计，见 [`words_in_segment`]。
///
/// 只按空白切分时，没有空白的中文整句会算成 1 个词并被 `too_few_words` 丢弃；这里让每个
/// 中日韩表意文字占半个词，使 12 词的上限对应约 24 个汉字，英文文本的计数与空白切分一致。
fn count_words(text: &str) -> usize {
    text.split_whitespace().map(words_in_segment).sum()
}

/// 一个空白分隔段的词数：每两个中日韩表意文字计一个词（向上取整），其中的非中日韩字母数字
/// 连续段每段计一个词；两者都没有的段（纯标点）仍计一个词。
fn words_in_segment(segment: &str) -> usize {
    let mut ideographs = 0_usize;
    let mut other_words = 0_usize;
    let mut inside_other_word = false;
    for character in segment.chars() {
        if is_cjk(character) {
            ideographs = ideographs.saturating_add(1_usize);
            inside_other_word = false;
        } else if character.is_alphanumeric() {
            if !inside_other_word {
                other_words = other_words.saturating_add(1_usize);
            }
            inside_other_word = true;
        } else {
            inside_other_word = false;
        }
    }
    let count = ideographs.div_ceil(2_usize).saturating_add(other_words);
    if count == 0_usize { 1_usize } else { count }
}

/// 是否中日韩文字：平假名与片假名、统一表意文字（含扩展与兼容区）、谚文音节。
fn is_cjk(character: char) -> bool {
    matches!(
        u32::from(character),
        0x3040..=0x30FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2FA1F
    )
}

/// 多句判定，等价于 `[.!?]\s+[A-Z]`：句末标点后跟空白再跟大写字母。
///
/// 中文句末标点 `。！？` 之后不要求空白与大写：后面紧跟任意非标点字符即算新句。
fn has_multiple_sentences(text: &str) -> bool {
    let characters = text.chars().collect::<Vec<_>>();
    let mut index = 0;
    while index < characters.len() {
        if matches!(characters[index], '。' | '！' | '？') {
            let mut next = index + 1;
            while next < characters.len() && characters[next].is_whitespace() {
                next += 1;
            }
            if next < characters.len() && characters[next].is_alphanumeric() {
                return true;
            }
        }
        if matches!(characters[index], '.' | '!' | '?') {
            let mut next = index + 1;
            let mut saw_whitespace = false;
            while next < characters.len() && characters[next].is_whitespace() {
                saw_whitespace = true;
                next += 1;
            }
            if saw_whitespace && next < characters.len() && characters[next].is_ascii_uppercase() {
                return true;
            }
        }
        index += 1;
    }
    false
}
