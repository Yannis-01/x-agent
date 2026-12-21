//! Experience prefetch gating, error signature extraction and attachment shaping.

use context_management_contracts::memory::RetrievalResult;
use context_management_contracts::session::{
    AttachmentMessage, AttachmentMessageExt, Message, MessageBlock, MessageExt,
};

use crate::memory_experience::retrieval::render_injection;

/// Attachment subtype for experience injection.
pub const ATTACHMENT_RELEVANT_EXPERIENCES: &str = "relevant_experiences";

const GREETING_PATTERNS: &[&str] = &[
    "你好",
    "您好",
    "嗨",
    "哈喽",
    "hi",
    "hello",
    "hey",
    "早上好",
    "下午好",
    "晚上好",
    "早",
    "晚安",
    "好的",
    "嗯",
    "哦",
    "ok",
    "okay",
    "行",
    "可以",
    "收到",
    "明白",
    "了解",
    "知道了",
    "懂了",
    "对",
    "是的",
    "没有",
    "不用",
    "谢了",
    "谢谢",
    "感谢",
    "多谢",
    "thx",
    "thanks",
    "thank you",
    "yo",
    "sup",
    "howdy",
    "sure",
    "yes",
    "no",
    "cool",
    "got it",
    "understood",
    "great",
    "nice",
    "awesome",
    "帮帮我",
    "救命",
    "在吗",
    "有人吗",
    "看看",
    "试试",
    "好的吧",
    "行吧",
];

const TECH_KEYWORDS: &[&str] = &[
    "代码",
    "bug",
    "错误",
    "报错",
    "异常",
    "崩溃",
    "测试",
    "单测",
    "构建",
    "编译",
    "打包",
    "部署",
    "调试",
    "排障",
    "排错",
    "诊断",
    "架构",
    "性能",
    "优化",
    "接口",
    "api",
    "配置",
    "环境",
    "依赖",
    "插件",
    "hook",
    "会话",
    "索引",
    "关键词",
    "文档",
    "重构",
    "实现",
    "模式",
    "设计",
    "流程",
    "方法论",
    "自动化",
    "运维",
    "error",
    "exception",
    "crash",
    "stack",
    "trace",
    "debug",
    "test",
    "unit",
    "integration",
    "mock",
    "coverage",
    "build",
    "maven",
    "gradle",
    "webpack",
    "npm",
    "pip",
    "compile",
    "conda",
    "venv",
    "deploy",
    "pipeline",
    "architecture",
    "microservice",
    "monolith",
    "refactor",
    "design",
    "pattern",
    "agent",
    "automation",
    "plugin",
    "config",
    "optimize",
    "optimise",
    "perform",
];

fn is_cjk(character: char) -> bool {
    matches!(
        character as u32,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2FA1F
    )
}

fn cjk_count(text: &str) -> usize {
    text.chars().filter(|character| is_cjk(*character)).count()
}

/// Parse the `MEMORY_RECALL_V2` flag value.
pub fn parse_recall_v2_flag(value: Option<&str>) -> bool {
    value.is_some_and(|raw| {
        matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "on" | "1" | "true"
        )
    })
}

/// Main-thread / SDK query source check (forked/subagent/compact sources rejected).
pub fn is_main_query_source(query_source: &str) -> bool {
    matches!(
        query_source.trim().to_ascii_lowercase().as_str(),
        "main" | "repl_main_thread" | "sdk"
    )
}

fn normalize_greeting(text: &str) -> String {
    let trimmed = text
        .trim()
        .trim_end_matches(|character: char| {
            matches!(character, '！' | '!' | '。' | '.' | '？' | '?' | ' ' | '\t')
        })
        .to_ascii_lowercase();
    trimmed.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether the query matches a greeting/acknowledgement pattern.
pub fn is_greeting_query(query: &str) -> bool {
    let normalized = normalize_greeting(query);
    if normalized.is_empty() {
        return false;
    }
    let compact: String = normalized
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect();
    GREETING_PATTERNS.iter().any(|pattern| {
        let pattern_lower = pattern.to_ascii_lowercase();
        let pattern_compact: String = pattern_lower
            .chars()
            .filter(|character| !character.is_whitespace())
            .collect();
        normalized == pattern_lower || compact == pattern_compact
    })
}

/// Whether the query is non-technical (greeting or short query without technical keywords).
pub fn is_non_technical_query(query: &str) -> bool {
    if is_greeting_query(query) {
        return true;
    }
    let lower = query.to_ascii_lowercase();
    let has_tech_keyword = TECH_KEYWORDS.iter().any(|keyword| lower.contains(keyword));
    let cjk = cjk_count(query);
    let word_count = query.split_whitespace().count();
    let short = if cjk > 0_usize {
        cjk <= 10_usize
    } else {
        word_count <= 5_usize
    };
    short && !has_tech_keyword
}

/// Four-layer prefetch gate.
pub fn should_prefetch_experience(
    query_source: &str,
    query: &str,
    auto_memory_enabled: bool,
    experience_enabled: bool,
) -> bool {
    if !auto_memory_enabled || !experience_enabled {
        return false;
    }
    if !is_main_query_source(query_source) {
        return false;
    }
    let cjk = cjk_count(query);
    let length_ok = if cjk > 0_usize {
        cjk >= 4_usize
    } else {
        query.trim().contains(' ')
    };
    if !length_ok {
        return false;
    }
    !is_non_technical_query(query)
}

fn collect_content_strings(value: &serde_json::Value, output: &mut Vec<String>) {
    match value {
        serde_json::Value::String(text) => output.push(text.clone()),
        serde_json::Value::Array(items) => {
            for item in items {
                collect_content_strings(item, output);
            }
        }
        serde_json::Value::Object(map) => {
            for item in map.values() {
                collect_content_strings(item, output);
            }
        }
        _ => {}
    }
}

fn exit_code_non_zero(value: &serde_json::Value) -> bool {
    let Some(map) = value.as_object() else {
        return false;
    };
    for key in ["exitCode", "exit_code", "status"] {
        if let Some(number) = map.get(key).and_then(serde_json::Value::as_i64)
            && number != 0_i64
        {
            return true;
        }
    }
    false
}

fn looks_like_error(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "error",
        "failed",
        "failure",
        "exception",
        "panic",
        "非零",
        "报错",
        "错误",
    ]
    .iter()
    .any(|keyword| lower.contains(keyword))
}

fn extract_signature(text: &str) -> String {
    let signals = crate::memory_experience::preprocess::extract_strong_signals(text);
    if let Some(signal) = signals.first() {
        return signal.clone();
    }
    let trimmed = text.trim();
    trimmed.chars().take(50_usize).collect()
}

/// Derive the last error signature from recent tool results / non-zero exit codes.
pub fn derive_last_error_signature(messages: &[Message]) -> Option<String> {
    for message in messages.iter().rev() {
        for block in message.blocks() {
            let MessageBlock::ToolResult {
                content, is_error, ..
            } = block
            else {
                continue;
            };
            let mut strings = Vec::new();
            collect_content_strings(content, &mut strings);
            let content_text = strings.join(" ");
            let error = *is_error || exit_code_non_zero(content) || looks_like_error(&content_text);
            if !error {
                continue;
            }
            if !content_text.trim().is_empty() {
                return Some(extract_signature(&content_text));
            }
            if let Some(text) = content.as_str()
                && !text.trim().is_empty()
            {
                return Some(extract_signature(text));
            }
        }
    }
    None
}

/// Build the `relevant_experiences` attachment for a retrieval result.
pub fn relevant_experiences_attachment(
    result: &RetrievalResult,
    v2: bool,
) -> Option<AttachmentMessage> {
    let text = render_injection(result, v2);
    if text.trim().is_empty() {
        return None;
    }
    Some(AttachmentMessage::text(ATTACHMENT_RELEVANT_EXPERIENCES, text).with_is_mute(true))
}
