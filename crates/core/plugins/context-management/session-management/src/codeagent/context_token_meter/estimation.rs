//! 本地粗估链：隐式采样 + 字符分类加权。
//!
//! 本模块是估算链的最后一级：模型侧 count API 不可用、且本地 tokenizer 未承载该模型词表时，
//! 才由这里兜底。口径为「字符分类加权」而非固定 `len/4`——中文、空白、JSON 结构字符的
//! 每字符 token 密度相差一个数量级，固定比率对 CJK 会低估 2~4 倍，对 JSON 又系统性偏低。
//!
//! 口径来源：设计 `详细设计-内核-上下文-上下文管理.md` 的 AR-ECOM-L01～L05（采样分类加权）
//! 与 AR-EIMG-01/02（图片/文档保守常量）。本次修订按用户裁决弃用固定 bytes-per-token 比率，
//! 见 `estimation` 模块头部说明与提交说明。

use serde_json::Value;

/// image / document 块的保守常量：禁止按 base64 长度折算（AR-EIMG-01/02）。
pub const OPAQUE_MEDIA_TOKENS: u64 = 2_000;
/// 采样点上限：长文本跨步取样最多取这么多字符点（AR-ECOM-L02）。
pub const SAMPLE_POINTS: usize = 65_536;

/// ASCII 字母数字 ≈ 4 字符/token（AR-ECOM-L03）。
const ASCII_ALNUM_TOKENS_PER_CHAR: f64 = 0.25;
/// CJK ≈ 1 token/字符：仅 0x4E00-0x9FFF 统一表意范围，假名/韩文落入“其他”。
const CJK_TOKENS_PER_CHAR: f64 = 1.0;
/// 空白 ≈ 8 字符/token。
const WHITESPACE_TOKENS_PER_CHAR: f64 = 0.125;
/// 标点 ≈ 1 token/字符：仅下方七字符白名单，其余 ASCII 符号落入“其他”。
const PUNCTUATION_TOKENS_PER_CHAR: f64 = 1.0;
/// 其余字符 ≈ 2 字符/token。
const OTHER_TOKENS_PER_CHAR: f64 = 0.5;

/// 标点白名单（AR-ECOM-L02）：只有这七个字符按标点计权。
/// JSON 的结构字符正好落在白名单里，密集 JSON 因此自然得到更高密度，不再需要固定 2 比率。
const PUNCTUATION: [char; 7] = ['{', '}', '[', ']', ':', ',', '"'];

/// 文本 token 本地估算：跨步采样后按字符分类加权折算，全程本地 O(n) 单遍、无网络调用。
///
/// 短文本（不足 [`SAMPLE_POINTS`]）等价于全量分类，不做长度分段，避免短内容口径与长内容不一致。
/// `file_extension` 为调用方传入的内容类型提示（设计签名保留）：固定比率折算已废弃，
/// 结构密集内容由标点白名单自然计权，因此当前不参与折算，留作后续按类型做校准先验的挂接点。
pub fn estimate_token_count_local(content: &str, file_extension: Option<&str>) -> u64 {
    let _ = file_extension;
    let chars = content.chars().count();
    if chars == 0 {
        return 0;
    }
    let step = (chars / SAMPLE_POINTS).max(1);
    let mut weighted = 0.0_f64;
    let mut sampled = 0_u64;
    for character in content.chars().step_by(step) {
        weighted += character_weight(character);
        sampled += 1;
    }
    if sampled == 0 {
        return 0;
    }
    let tokens_per_char = weighted / sampled as f64;
    (chars as f64 * tokens_per_char).ceil() as u64
}

/// 单字符的加权 token 密度。
fn character_weight(character: char) -> f64 {
    if character.is_ascii_alphanumeric() {
        ASCII_ALNUM_TOKENS_PER_CHAR
    } else if ('\u{4E00}'..='\u{9FFF}').contains(&character) {
        CJK_TOKENS_PER_CHAR
    } else if character.is_whitespace() {
        WHITESPACE_TOKENS_PER_CHAR
    } else if PUNCTUATION.contains(&character) {
        PUNCTUATION_TOKENS_PER_CHAR
    } else {
        OTHER_TOKENS_PER_CHAR
    }
}

/// JSON 负载的通用兜底：字符串按文本折算，其余序列化后折算；
/// null / 数字 / 布尔不是内容，防御性返回 0（AR-ECOM-R03 的块级防御）。
///
/// `count_text` 是文本计数函数：本地 tokenizer 可用时由它精确计数，否则走采样加权。
pub fn json_value_tokens(value: &Value, count_text: &dyn Fn(&str) -> u64) -> u64 {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => 0,
        Value::String(text) => count_text(text),
        other => count_text(&other.to_string()),
    }
}

/// tool_result 负载折算：字符串直估，数组逐块折算，其余序列化兜底（AR-ECOM-R02）。
pub fn tool_result_tokens(content: &Value, count_text: &dyn Fn(&str) -> u64) -> u64 {
    match content {
        Value::Array(blocks) => blocks
            .iter()
            .map(|block| block_value_tokens(block, count_text))
            .sum(),
        other => json_value_tokens(other, count_text),
    }
}

/// 块数组里的单个块：文本取 `text`，image / document 走保守常量，其余序列化兜底。
fn block_value_tokens(value: &Value, count_text: &dyn Fn(&str) -> u64) -> u64 {
    let Some(object) = value.as_object() else {
        return json_value_tokens(value, count_text);
    };
    match object.get("type").and_then(Value::as_str) {
        Some("text") => object
            .get("text")
            .and_then(Value::as_str)
            .map_or(0, count_text),
        Some("image" | "document") => OPAQUE_MEDIA_TOKENS,
        _ => json_value_tokens(value, count_text),
    }
}

/// 消息里的附件块（`{"type": ..., "content": ...}`）走 common 通用粗估链：
/// image / document 走保守常量，字符串负载按文本折算，其余序列化兜底。
/// 专属预估器由注册表优先接管，本函数只承担兜底（AR-ECOM-R02 的附件归一化口径）。
pub fn attachment_value_tokens(value: &Value, count_text: &dyn Fn(&str) -> u64) -> u64 {
    if matches!(
        value.get("type").and_then(Value::as_str),
        Some("image" | "document")
    ) {
        return OPAQUE_MEDIA_TOKENS;
    }
    match value.get("content") {
        Some(Value::String(text)) => count_text(text),
        Some(other) => json_value_tokens(other, count_text),
        None => json_value_tokens(value, count_text),
    }
}
