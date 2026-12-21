//! Asymmetric tokenization for indexing and FTS5 queries.

/// Chinese function words filtered on the query side (26 entries).
pub const CHINESE_STOPWORDS: [&str; 26] = [
    "我们", "你们", "他们", "这个", "那个", "这些", "那些", "一个", "一些", "可以", "已经", "因为",
    "所以", "但是", "如果", "然后", "还是", "就是", "只是", "不过", "以及", "并且", "或者", "而且",
    "虽然", "由于",
];

/// English stop words filtered on the query side (46 entries).
pub const ENGLISH_STOPWORDS: [&str; 46] = [
    "the", "a", "an", "and", "or", "but", "if", "then", "else", "for", "of", "to", "in", "on",
    "at", "by", "with", "from", "as", "is", "are", "was", "were", "be", "been", "being", "am",
    "do", "does", "did", "have", "has", "had", "this", "that", "these", "those", "it", "its", "i",
    "you", "he", "she", "we", "they", "will",
];

const QUESTION_WORDS: [&str; 6] = ["为什么", "什么", "怎么", "哪些", "吗", "呢"];

fn is_cjk(character: char) -> bool {
    matches!(
        character as u32,
        0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2FA1F
    )
}

fn flush_ascii(token: &mut String, output: &mut Vec<String>) {
    if token.len() > 1 {
        output.push(std::mem::take(token));
    } else {
        token.clear();
    }
}

fn flush_cjk(run: &mut Vec<char>, output: &mut Vec<String>) {
    if run.len() >= 2 {
        for pair in run.windows(2) {
            let mut token = String::with_capacity(pair[0].len_utf8() + pair[1].len_utf8());
            token.push(pair[0]);
            token.push(pair[1]);
            output.push(token);
        }
    }
    run.clear();
}

/// Tokenize text for the FTS5 index: lowercase ASCII words of length > 1 and
/// CJK two-character bigrams.
pub fn tokenize_for_indexing(text: &str) -> Vec<String> {
    let mut output = Vec::new();
    let mut ascii = String::new();
    let mut cjk = Vec::new();
    for character in text.chars() {
        if character.is_ascii_alphanumeric() {
            flush_cjk(&mut cjk, &mut output);
            ascii.push(character.to_ascii_lowercase());
        } else if is_cjk(character) {
            flush_ascii(&mut ascii, &mut output);
            cjk.push(character);
        } else {
            flush_ascii(&mut ascii, &mut output);
            flush_cjk(&mut cjk, &mut output);
        }
    }
    flush_ascii(&mut ascii, &mut output);
    flush_cjk(&mut cjk, &mut output);
    output
}

/// Tokenize a query: remove question words, tokenize, then drop stop words.
pub fn tokenize_fts5_query(text: &str) -> Vec<String> {
    let mut cleaned = text.to_owned();
    for word in QUESTION_WORDS {
        cleaned = cleaned.replace(word, " ");
    }
    let mut tokens = tokenize_for_indexing(&cleaned);
    tokens.retain(|token| !is_stopword(token));
    tokens
}

fn is_stopword(token: &str) -> bool {
    if token.bytes().all(|byte| byte.is_ascii()) {
        ENGLISH_STOPWORDS.contains(&token)
    } else {
        CHINESE_STOPWORDS.contains(&token)
    }
}

/// P2 coverage weight: ASCII words weigh 2.0, CJK bigrams weigh 1.0.
pub(crate) fn token_weight(token: &str) -> f64 {
    if token.bytes().all(|byte| byte.is_ascii()) {
        2.0
    } else {
        1.0
    }
}
