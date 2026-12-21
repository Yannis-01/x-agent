//! Query and field tokenization, stop words, synonyms and strong signals.

use std::collections::{HashMap, HashSet};

/// Chinese/English synonym pairs used for semantic field expansion.
pub const SYNONYM_GROUPS: &[(&str, &str)] = &[
    ("测试", "test"),
    ("错误", "error"),
    ("异常", "exception"),
    ("崩溃", "crash"),
    ("调试", "debug"),
    ("构建", "build"),
    ("编译", "compile"),
    ("部署", "deploy"),
    ("配置", "config"),
    ("依赖", "dependency"),
    ("插件", "plugin"),
    ("接口", "api"),
    ("文档", "document"),
    ("重构", "refactor"),
    ("设计", "design"),
    ("模式", "pattern"),
    ("流程", "workflow"),
    ("优化", "optimize"),
    ("性能", "performance"),
    ("缓存", "cache"),
    ("索引", "index"),
    ("数据库", "database"),
    ("网络", "network"),
    ("日志", "log"),
    ("权限", "permission"),
    ("认证", "auth"),
    ("会话", "session"),
    ("记忆", "memory"),
    ("上下文", "context"),
    ("提示词", "prompt"),
    ("模型", "model"),
    ("工具", "tool"),
    ("文件", "file"),
    ("目录", "directory"),
    ("路径", "path"),
    ("环境", "env"),
    ("变量", "variable"),
    ("函数", "function"),
    ("模块", "module"),
    ("组件", "component"),
    ("服务", "service"),
    ("进程", "process"),
    ("线程", "thread"),
    ("锁", "lock"),
    ("队列", "queue"),
    ("任务", "task"),
    ("计划", "plan"),
    ("状态", "state"),
    ("事件", "event"),
    ("消息", "message"),
    ("错误码", "error_code"),
    ("超时", "timeout"),
    ("重试", "retry"),
    ("并发", "concurrency"),
    ("内存", "memory"),
    ("引擎", "engine"),
    ("仓库", "repo"),
    ("分支", "branch"),
    ("提交", "commit"),
    ("合并", "merge"),
    ("发布", "release"),
    ("回滚", "rollback"),
    ("监控", "monitor"),
    ("指标", "metric"),
    ("遥测", "telemetry"),
    ("告警", "alert"),
];

/// English stop words (46+).
pub const ENGLISH_STOPWORDS: &[&str] = &[
    "the", "and", "for", "with", "this", "that", "from", "have", "has", "had", "was", "were",
    "are", "is", "be", "been", "being", "will", "would", "can", "could", "should", "may", "might",
    "must", "shall", "do", "does", "did", "done", "not", "but", "into", "onto", "over", "under",
    "about", "after", "before", "between", "when", "where", "what", "which", "who", "why", "how",
    "a", "an", "of", "to", "in", "on", "at", "by", "as", "or", "if", "then", "than", "so", "we",
    "you", "i", "it", "they", "them", "our", "your", "my",
];

/// Chinese stop words and question words.
pub const CHINESE_STOPWORDS: &[&str] = &[
    "为什么",
    "什么",
    "怎么",
    "哪些",
    "吗",
    "呢",
    "的",
    "了",
    "是",
    "在",
    "和",
    "与",
    "及",
    "或",
    "一个",
    "这个",
    "那个",
    "我们",
    "你们",
    "他们",
    "我",
    "你",
    "他",
    "它",
    "怎么",
    "如何",
    "请问",
];

/// Greeting/noise tokens excluded from retrieval candidates.
const GREETING_TOKENS: &[&str] = &[
    "你好", "您好", "嗨", "哈喽", "hi", "hello", "hey", "ok", "okay", "谢谢", "thanks", "thank",
    "好的", "嗯", "哦", "行", "可以", "收到", "明白",
];

/// Preprocessed query information.
#[derive(Debug, Clone, Default)]
pub struct PreprocessedQuery {
    /// All extracted tokens (query + error signature + strong signals).
    pub tokens: Vec<String>,
    /// Tokens after stop-word and question-word filtering.
    pub filtered_tokens: Vec<String>,
    /// Filtered tokens excluding greetings/noise.
    pub keyword_candidates: Vec<String>,
    /// Detected strong-signal tokens (lowercased).
    pub strong_tokens: Vec<String>,
    /// Synonym expansions per query token.
    pub synonyms: HashMap<String, Vec<String>>,
    /// Raw error signature passed by caller.
    pub error_signature: Option<String>,
}

fn is_cjk(character: char) -> bool {
    matches!(
        character as u32,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2FA1F
    )
}

/// Tokenize text into ASCII words (len > 1) and CJK bigrams.
pub fn tokenize_text(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut ascii = String::new();
    let mut cjk_run: Vec<char> = Vec::new();
    let flush_ascii = |buffer: &mut String, tokens: &mut Vec<String>| {
        if buffer.len() > 1_usize {
            tokens.push(buffer.to_ascii_lowercase());
        }
        buffer.clear();
    };
    let flush_cjk = |run: &mut Vec<char>, tokens: &mut Vec<String>| {
        if run.len() >= 2_usize {
            for pair in run.windows(2_usize) {
                tokens.push(pair.iter().collect());
            }
        } else if run.len() == 1_usize {
            tokens.push(run[0].to_string());
        }
        run.clear();
    };
    for character in text.chars() {
        if is_cjk(character) {
            flush_ascii(&mut ascii, &mut tokens);
            cjk_run.push(character);
        } else if character.is_ascii_alphanumeric() {
            flush_cjk(&mut cjk_run, &mut tokens);
            ascii.push(character);
        } else {
            flush_ascii(&mut ascii, &mut tokens);
            flush_cjk(&mut cjk_run, &mut tokens);
        }
    }
    flush_ascii(&mut ascii, &mut tokens);
    flush_cjk(&mut cjk_run, &mut tokens);
    tokens
}

/// Detect whether a raw token is a strong signal (error code/path/CLI flag).
pub fn detect_strong_signal(token: &str) -> bool {
    let trimmed = token.trim();
    if trimmed.len() < 3_usize {
        return false;
    }
    if let Some(rest) = trimmed.strip_prefix("--") {
        return !rest.is_empty()
            && rest.chars().all(|character| {
                character.is_ascii_lowercase() || character.is_ascii_digit() || character == '-'
            });
    }
    if trimmed.starts_with('/') && trimmed.len() > 2_usize {
        return trimmed[1_usize..]
            .chars()
            .next()
            .is_some_and(|character| character.is_ascii_alphabetic());
    }
    let bytes: Vec<char> = trimmed.chars().collect();
    if bytes.len() >= 4_usize
        && bytes[0].is_ascii_uppercase()
        && bytes[1] == ':'
        && matches!(bytes[2], '\\' | '/')
    {
        return true;
    }
    // Error code: uppercase letters/underscore and digits, containing both.
    let has_upper = trimmed
        .chars()
        .any(|character| character.is_ascii_uppercase());
    let has_digit = trimmed.chars().any(|character| character.is_ascii_digit());
    has_upper
        && has_digit
        && trimmed.chars().all(|character| {
            character.is_ascii_uppercase() || character.is_ascii_digit() || character == '_'
        })
}

/// Extract strong signals from raw whitespace-delimited query tokens.
pub fn extract_strong_signals(query: &str) -> Vec<String> {
    let mut signals = Vec::new();
    for raw in query.split_whitespace() {
        let trimmed = raw.trim_matches(|character: char| {
            matches!(
                character,
                ',' | ';' | '，' | '。' | '；' | '(' | ')' | '[' | ']' | '"' | '\''
            )
        });
        let candidate = trimmed.trim_end_matches(|character: char| {
            matches!(character, '.' | '?' | '!' | '。' | '？' | '！')
        });
        if detect_strong_signal(candidate) {
            let lower = candidate.to_ascii_lowercase();
            if !signals.iter().any(|signal| signal == &lower) {
                signals.push(lower);
            }
        }
    }
    signals
}

fn is_stopword(token: &str) -> bool {
    CHINESE_STOPWORDS.contains(&token) || ENGLISH_STOPWORDS.contains(&token)
}

fn is_greeting(token: &str) -> bool {
    GREETING_TOKENS.contains(&token)
}

/// Expand synonyms for one token (both directions).
pub fn expand_synonyms(token: &str) -> Vec<String> {
    let lower = token.to_ascii_lowercase();
    let mut output = Vec::new();
    for (left, right) in SYNONYM_GROUPS {
        let left_lower = left.to_ascii_lowercase();
        let right_lower = right.to_ascii_lowercase();
        let other = if lower == left_lower || lower == right_lower {
            Some(if lower == left_lower {
                right_lower
            } else {
                left_lower
            })
        } else {
            None
        };
        if let Some(other) = other
            && !output.contains(&other)
        {
            output.push(other);
        }
    }
    output
}

/// Preprocess a query with optional error signature.
pub fn preprocess_query(query: &str, error_signature: Option<&str>) -> PreprocessedQuery {
    let signature = error_signature
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let strong_tokens = extract_strong_signals(query);
    let mut tokens = tokenize_text(query);
    if let Some(signature) = signature.as_deref() {
        tokens.extend(tokenize_text(signature));
        tokens.extend(extract_strong_signals(signature));
    }
    for signal in &strong_tokens {
        if !tokens.contains(signal) {
            tokens.push(signal.clone());
        }
    }
    let mut seen = HashSet::new();
    let mut filtered_tokens = Vec::new();
    for token in &tokens {
        if is_stopword(token) {
            continue;
        }
        if !strong_tokens.contains(token) {
            let char_count = token.chars().count();
            if token.chars().all(is_cjk) && char_count < 2_usize {
                continue;
            }
        }
        if seen.insert(token.clone()) {
            filtered_tokens.push(token.clone());
        }
    }
    let keyword_candidates: Vec<String> = filtered_tokens
        .iter()
        .filter(|token| !is_greeting(token))
        .cloned()
        .collect();
    let mut synonyms = HashMap::new();
    for token in &filtered_tokens {
        if strong_tokens.contains(token) {
            continue;
        }
        let expanded = expand_synonyms(token);
        if !expanded.is_empty() {
            synonyms.insert(token.clone(), expanded);
        }
    }
    PreprocessedQuery {
        tokens,
        filtered_tokens,
        keyword_candidates,
        strong_tokens,
        synonyms,
        error_signature: signature,
    }
}

/// Tokenize a field text including embedded strong signals.
pub fn tokenize_field(text: &str) -> Vec<String> {
    let mut tokens = tokenize_text(text);
    tokens.extend(extract_strong_signals(text));
    tokens
}
