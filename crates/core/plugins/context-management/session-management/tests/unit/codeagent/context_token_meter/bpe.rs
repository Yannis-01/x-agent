//! 紧凑 BPE 与 tiktoken-rs 参考实现的等价性测试。

use std::io::Read;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use rustc_hash::FxHashMap;
use tiktoken_rs::{CoreBPE, Rank};

use super::super::tokenizer::GLM4_PATTERN;
use super::BpeEncoder;

/// 内嵌 GLM4 词表（与生产构建使用同一份资产）。
const GLM4_VOCABULARY: &[u8] = include_bytes!("../../../../assets/tokenizers/glm4.tokenizer.gz");

fn vocabulary() -> String {
    let mut decoder = flate2::read::GzDecoder::new(GLM4_VOCABULARY);
    let mut text = String::new();
    decoder.read_to_string(&mut text).expect("解压内嵌词表");
    text
}

fn reference(vocabulary: &str) -> CoreBPE {
    let mut ranks: FxHashMap<Vec<u8>, Rank> = FxHashMap::default();
    for line in vocabulary.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut fields = line.split_ascii_whitespace();
        let token = fields.next().expect("token");
        let rank = fields.next().expect("rank");
        let bytes = STANDARD.decode(token).expect("base64");
        ranks.insert(bytes, rank.parse().expect("rank"));
    }
    CoreBPE::new(ranks, FxHashMap::default(), GLM4_PATTERN).expect("参考词表")
}

fn fixture() -> Vec<String> {
    let mut texts = vec![
        String::new(),
        "hello world".to_owned(),
        "CodeAgent — an interactive CLI coding agent for software engineering tasks.".to_owned(),
        "中文上下文管理与 token 估算：没有空白分隔的一整段很长的中文内容需要合并成尽量少的 token。"
            .to_owned(),
        "fn main() { println!(\"hi\"); }".to_owned(),
        r#"{"role":"user","content":"第一问-413"}"#.to_owned(),
        "🙂🙃 emoji 混排 1234567890".to_owned(),
        "  \n\t  ".to_owned(),
        "a".repeat(300),
        "中".repeat(300),
        "x".repeat(5_000),
        STANDARD.encode((0_u8..=255).collect::<Vec<u8>>()),
    ];
    texts.push("line1\nline2\r\n\ttabbed   spaced  ".to_owned());
    texts
}

#[test]
fn compact_encoder_counts_like_reference() {
    let vocabulary = vocabulary();
    let compact = BpeEncoder::from_vocabulary(&vocabulary, GLM4_PATTERN).expect("紧凑词表");
    let reference = reference(&vocabulary);
    for text in fixture() {
        let expected = reference.encode_ordinary(&text).len() as u64;
        assert_eq!(
            compact.count(&text),
            Some(expected),
            "token 数应与参考实现一致：{text:?}"
        );
    }
}

#[test]
fn compact_encoder_counts_random_text() {
    let vocabulary = vocabulary();
    let compact = BpeEncoder::from_vocabulary(&vocabulary, GLM4_PATTERN).expect("紧凑词表");
    let reference = reference(&vocabulary);
    let pool: Vec<char> = "abcXYZ 中文测试，。！？{}[]:,\"\\0123456789🙂\n\t-_/="
        .chars()
        .collect();
    let mut state = 0x2545_F491_4F6C_DD1D_u64;
    for _ in 0..1_500_usize {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let length = usize::try_from(state % 200_u64).unwrap_or(0) + 1;
        let mut text = String::new();
        for _ in 0..length {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let index = usize::try_from(state % pool.len() as u64).unwrap_or(0);
            text.push(pool[index]);
        }
        let expected = reference.encode_ordinary(&text).len() as u64;
        assert_eq!(
            compact.count(&text),
            Some(expected),
            "随机文本 token 数应与参考实现一致：{text:?}"
        );
    }
}

#[test]
fn compact_encoder_keeps_index_and_arena_small() {
    let compact = BpeEncoder::from_vocabulary(&vocabulary(), GLM4_PATTERN).expect("紧凑词表");
    assert_eq!(compact.vocabulary_len(), 151_329);
    // 词表文本约 2.5 MiB；紧凑结构应控制在 4 MiB 以内（原三份结构约 20 MiB 表 + 三份字节）。
    assert!(
        compact.byte_len() < 4 * 1024 * 1024,
        "紧凑编码器占用 {} 字节，超出预期",
        compact.byte_len()
    );
}

#[test]
fn duplicate_vocabulary_entries_are_rejected() {
    let error = BpeEncoder::from_vocabulary("IQ== 0\nIQ== 1\n", ".").err();
    assert!(error.is_some_and(|message| message.contains("duplicate token")));
}

#[test]
fn missing_single_byte_yields_no_exact_count() {
    let compact = BpeEncoder::from_vocabulary("IQ== 0\n", ".").expect("单条词表");
    assert_eq!(compact.count("!"), Some(1));
    assert_eq!(compact.count("?"), None);
}
