//! 本地 BPE tokenizer：按模型族选择词表，作为估算链的第二级。
//!
//! 估算链（设计「模型 API → 本地精确 → 本地粗估」三级）：模型侧 count API 不可用时先用本地
//! BPE 精确计数；词表缺失/加载失败/模型不匹配时才回退 [`super::estimation`] 的采样加权粗估。
//!
//! 词表来源：
//! - GLM 系：内嵌 `THUDM/glm-4-9b-chat` 的 tiktoken 词表（151,329 条 ranks，gzip 后约 1.1 MB），
//!   预分词正则与上游 `ChatGLM4Tokenizer.pat_str` 一致；
//! - OpenAI 系：`tiktoken-rs` 内置的 `o200k_base`（gpt-4o / gpt-4.1 / o1 / o3 等）与
//!   `cl100k_base`（gpt-4 / gpt-3.5 等）；
//! - 其余模型族（Claude / Gemini / 自建模型等）：无公开词表，直接回退粗估。
//!
//! 构建在首次计数时惰性完成（解压 + 构建 BPE 表 + 编译正则），失败只记录一次并永久回退。
//!
//! TODO(design): 模型族判定当前按模型名子串匹配；权威来源应是模型配置（providers 元数据），
//! 待模型域提供后改为按配置解析。

use std::io::Read;
use std::sync::OnceLock;
use std::time::Instant;

use context_management_contracts::session_management::pending_deps::ModelId;
use rustc_hash::FxHashMap;
use tiktoken_rs::{CoreBPE, Rank};

const LOG_TARGET: &str = "codeagent_context_token_meter";

/// GLM4 官方 chat tokenizer 的预分词正则（与上游 `ChatGLM4Tokenizer.pat_str` 保持一致）。
const GLM4_PATTERN: &str = r"(?i:'s|'t|'re|'ve|'m|'ll|'d)|[^\r\n\p{L}\p{N}]?\p{L}+|\p{N}{1,3}| ?[^\s\p{L}\p{N}]+[\r\n]*|\s*[\r\n]+|\s+(?!\S)|\s+";

/// 内嵌词表：GLM4 tiktoken 词表的 gzip 包（原始 2.5 MB，压缩后 1.1 MB）。
static GLM4_VOCABULARY: &[u8] = include_bytes!("../../../assets/tokenizers/glm4.tokenizer.gz");

/// 模型族：决定去哪个词表计数，`Unsupported` 表示没有可用词表。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VocabularyFamily {
    Glm4,
    O200k,
    Cl100k,
    Unsupported,
}

impl VocabularyFamily {
    /// 按模型名判定词表族：规则表 + 最长命中优先。
    ///
    /// 只做保守匹配：命中不了就返回 `Unsupported`（回退粗估），不在未知模型上瞎猜词表。
    /// 用最长命中而不是书写顺序，避免「`gpt-4.1` 被 `gpt-4` 抢先命中」这类顺序敏感问题。
    fn for_model(model: &ModelId) -> Self {
        let id = model.0.to_ascii_lowercase();
        FAMILY_RULES
            .iter()
            .flat_map(|(markers, family)| markers.iter().map(move |marker| (*marker, *family)))
            .filter(|(marker, _)| marker.hits(&id))
            .max_by_key(|(marker, _)| marker.len())
            .map_or(Self::Unsupported, |(_, family)| family)
    }
}

/// 模型名标记的匹配方式：前缀用于 `o1` / `o3` 这类短命名，子串用于含版本号的族名。
#[derive(Clone, Copy)]
enum Marker {
    Contains(&'static str),
    StartsWith(&'static str),
}

impl Marker {
    fn hits(self, id: &str) -> bool {
        match self {
            Self::Contains(marker) => id.contains(marker),
            Self::StartsWith(marker) => id.starts_with(marker),
        }
    }

    fn len(self) -> usize {
        match self {
            Self::Contains(marker) | Self::StartsWith(marker) => marker.len(),
        }
    }
}

/// 模型族判定规则表：新增模型族只加一行，不改判定逻辑。
///
/// TODO(design): 权威来源应为模型配置（providers 元数据），届时把这张表换成配置读取即可。
const FAMILY_RULES: &[(&[Marker], VocabularyFamily)] = &[
    (
        &[
            Marker::Contains("gpt-4o"),
            Marker::Contains("gpt-4.1"),
            Marker::Contains("gpt-5"),
            Marker::StartsWith("o1"),
            Marker::StartsWith("o3"),
            Marker::StartsWith("o4"),
        ],
        VocabularyFamily::O200k,
    ),
    (
        &[
            Marker::Contains("gpt-4"),
            Marker::Contains("gpt-3"),
            Marker::Contains("davinci"),
        ],
        VocabularyFamily::Cl100k,
    ),
    (
        &[Marker::Contains("glm"), Marker::Contains("chatglm")],
        VocabularyFamily::Glm4,
    ),
];

/// 已构建的词表：BPE 表与条目数（内建词表不统计条目数，记为 0）。
struct Built {
    bpe: CoreBPE,
    vocabulary: usize,
}

/// 本地 tokenizer：按词表族惰性构建，构建失败后不再重试（避免每次估算重试解压）。
#[derive(Default)]
pub struct LocalTokenizer {
    glm4: OnceLock<Option<Built>>,
    o200k: OnceLock<Option<Built>>,
    cl100k: OnceLock<Option<Built>>,
}

impl LocalTokenizer {
    /// 精确计数：该模型的词表可用时返回 BPE token 数，不可用时返回 `None` 由调用方回退粗估。
    pub fn count(&self, model: &ModelId, text: &str) -> Option<u64> {
        if text.is_empty() {
            return Some(0);
        }
        self.vocabulary(model)
            .map(|built| built.bpe.encode_ordinary(text).len() as u64)
    }

    /// 该模型是否已有可用词表：不触发惰性构建，供估算口径埋点使用。
    pub fn is_loaded(&self, model: &ModelId) -> bool {
        match VocabularyFamily::for_model(model) {
            VocabularyFamily::Glm4 => self.glm4.get().is_some_and(Option::is_some),
            VocabularyFamily::O200k => self.o200k.get().is_some_and(Option::is_some),
            VocabularyFamily::Cl100k => self.cl100k.get().is_some_and(Option::is_some),
            VocabularyFamily::Unsupported => false,
        }
    }

    /// 该模型词表的条目数：内建词表不统计（返回 `None`），内嵌 GLM4 词表返回真实条目数。
    pub fn vocabulary_len(&self, model: &ModelId) -> Option<usize> {
        let built = self.vocabulary(model)?;
        (built.vocabulary > 0).then_some(built.vocabulary)
    }

    /// 该模型对应的已构建词表；不支持或构建失败时为 `None`。
    fn vocabulary(&self, model: &ModelId) -> Option<&Built> {
        match VocabularyFamily::for_model(model) {
            VocabularyFamily::Glm4 => Self::load(&self.glm4, build_glm4).as_ref(),
            VocabularyFamily::O200k => Self::load(&self.o200k, build_o200k).as_ref(),
            VocabularyFamily::Cl100k => Self::load(&self.cl100k, build_cl100k).as_ref(),
            VocabularyFamily::Unsupported => None,
        }
    }

    /// 惰性构建一个词表：成功与失败都缓存，失败只告警一次。
    fn load(
        cell: &OnceLock<Option<Built>>,
        build: fn() -> Result<Built, String>,
    ) -> &Option<Built> {
        cell.get_or_init(|| {
            let started = Instant::now();
            match build() {
                Ok(built) => {
                    tracing::info!(
                        target: LOG_TARGET,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        vocabulary = built.vocabulary,
                        "local_tokenizer_ready"
                    );
                    Some(built)
                }
                Err(error) => {
                    tracing::warn!(
                        target: LOG_TARGET,
                        error = %error,
                        "local_tokenizer_unavailable"
                    );
                    None
                }
            }
        })
    }
}

impl std::fmt::Debug for LocalTokenizer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalTokenizer")
            .field("glm4", &self.glm4.get().is_some_and(Option::is_some))
            .field("o200k", &self.o200k.get().is_some_and(Option::is_some))
            .field("cl100k", &self.cl100k.get().is_some_and(Option::is_some))
            .finish()
    }
}

/// 解压并构建 GLM4 的 BPE 表。
fn build_glm4() -> Result<Built, String> {
    let vocabulary = gunzip(GLM4_VOCABULARY)?;
    let ranks = parse_tiktoken_vocabulary(&vocabulary)?;
    let entries = ranks.len();
    let bpe = CoreBPE::new(ranks, FxHashMap::default(), GLM4_PATTERN)
        .map_err(|error| error.to_string())?;
    Ok(Built {
        bpe,
        vocabulary: entries,
    })
}

/// OpenAI o200k 词表（gpt-4o / gpt-4.1 / o1 / o3 系）。
fn build_o200k() -> Result<Built, String> {
    let bpe = tiktoken_rs::o200k_base().map_err(|error| error.to_string())?;
    Ok(Built { bpe, vocabulary: 0 })
}

/// OpenAI cl100k 词表（gpt-4 / gpt-3.5 系）。
fn build_cl100k() -> Result<Built, String> {
    let bpe = tiktoken_rs::cl100k_base().map_err(|error| error.to_string())?;
    Ok(Built { bpe, vocabulary: 0 })
}

/// 解压内嵌词表：gzip 解压失败意味着资产损坏，直接降级。
fn gunzip(compressed: &[u8]) -> Result<String, String> {
    let mut decoder = flate2::read::GzDecoder::new(compressed);
    let mut vocabulary = String::new();
    decoder
        .read_to_string(&mut vocabulary)
        .map_err(|error| format!("gunzip glm4 vocabulary: {error}"))?;
    Ok(vocabulary)
}

/// 解析 tiktoken 词表格式：每行 `<base64 token> <rank>`。
fn parse_tiktoken_vocabulary(vocabulary: &str) -> Result<FxHashMap<Vec<u8>, Rank>, String> {
    let mut ranks = FxHashMap::default();
    ranks.reserve(160_000);
    for (index, line) in vocabulary.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut fields = line.split_ascii_whitespace();
        let token = fields
            .next()
            .ok_or_else(|| format!("missing token on vocabulary line {}", index + 1))?;
        let rank = fields
            .next()
            .ok_or_else(|| format!("missing rank on vocabulary line {}", index + 1))?;
        let rank = rank
            .parse::<Rank>()
            .map_err(|error| format!("invalid rank on vocabulary line {}: {error}", index + 1))?;
        let bytes = decode_base64(token)
            .ok_or_else(|| format!("invalid base64 token on vocabulary line {}", index + 1))?;
        if ranks.insert(bytes, rank).is_some() {
            return Err(format!("duplicate token on vocabulary line {}", index + 1));
        }
    }
    if ranks.is_empty() {
        return Err("glm4 vocabulary is empty".to_owned());
    }
    Ok(ranks)
}

/// 标准 base64 解码（tiktoken 词表的 token 均为标准字母表 + `=` 填充）。
fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let mut buffer = 0_u32;
    let mut bits = 0_u32;
    let mut decoded = Vec::with_capacity(input.len() * 3 / 4);
    for byte in input.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return None,
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            decoded.push((buffer >> bits) as u8);
        }
    }
    Some(decoded)
}
