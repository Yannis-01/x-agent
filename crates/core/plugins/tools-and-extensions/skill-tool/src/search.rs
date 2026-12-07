//! `skill_search` 工具的核心：在技能和命令的名称、使用时机与描述上做检索。
//!
//! 设计（`Tool-内置工具-SkillSearch插件`）：BM25，`K1` 为 1.5、`B` 为 0.55；
//! 字段权重是名称 2.5、使用时机 1.5、描述 1.0；中文按字符二元组匹配，英文按
//! 单词匹配；内置中英文同义词在查询时扩展。`query` 以 `select:` 开头时按名称
//! 直接选定。只负责发现：返回名称和描述，不加载正文。
//!
//! 这个模块不依赖 Cordis，可以直接做单元测试。

use serde_json::{Value, json};

/// `skill_search` 在工具运行时中的名字。权限规则按这个名字匹配。
pub const SKILL_SEARCH_TOOL_NAME: &str = "skill_search";

/// BM25 的词频饱和参数。
const K1: f64 = 1.5;
/// BM25 的长度归一化参数。
const B: f64 = 0.55;

/// 每个字段在评分中的权重：名称、使用时机、描述。
const FIELD_WEIGHTS: [f64; 3] = [2.5, 1.5, 1.0];

/// 查询是名称的子串时的加分，以及是描述的子串时的加分。
const NAME_SUBSTRING_BONUS: f64 = 5.0;
const DESCRIPTION_SUBSTRING_BONUS: f64 = 2.0;

/// `select:` 直接选定时的评分。
const SELECT_SCORE: f64 = 100.0;

/// 返回给模型的文本的最大长度（字符数）。
pub const MAX_RESULT_CHARS: usize = 10_000;

/// `top_k` 的默认值。
pub const DEFAULT_TOP_K: usize = 5;

/// 一条可以被发现的项目：一个技能，或者一个命令。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Document {
    /// 技能或命令的名称，模型用它调用。
    pub name: String,
    /// 文件头中的描述。
    pub description: String,
    /// 文件头中的 `when-to-use` 路由提示，没有写时为 `None`。
    pub when_to_use: Option<String>,
}

/// 一条命中：名称、描述和评分。描述原样返回，评分只用于排序。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Hit {
    /// 技能或命令的名称。
    pub name: String,
    /// 文件头中的描述，原样返回。
    pub description: String,
    /// 得分，只用于排序。用 `select:` 直接选定名称时固定为 100，否则是
    /// BM25 得分（含子串加分）向下取整。
    pub score: u64,
}

/// 一次搜索的结果，对应设计的输出结构。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Outcome {
    /// 搜索是否正常完成。输入不合法等情况下为 `false`，此时看 `error`。
    pub success: bool,
    /// 是否找到了至少一项。
    pub found: bool,
    /// 命中的项目，按得分从高到低排列，至多 `top_k` 项。
    pub skills: Vec<Hit>,
    /// 给模型的补充提示，例如没有找到时建议换一组关键词。
    pub hint: Option<String>,
    /// 没有正常完成的原因；正常完成时为 `None`。
    pub error: Option<String>,
}

/// 把文本切成检索单元：英文按单词（转成小写），中文按相邻两个字符组成的
/// 二元组。其他文字的字母按单词处理。
///
/// TODO(技能搜索)：设计要求中文先用 jieba 分词、再按字符二元组处理。这里
/// 没有引入分词库，直接对连续的汉字取二元组；单个汉字单独成组。
pub fn tokenize(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut word = String::new();
    let mut cjk: Vec<char> = Vec::new();
    let flush_word = |word: &mut String, tokens: &mut Vec<String>| {
        if !word.is_empty() {
            tokens.push(post_stem(word));
            word.clear();
        }
    };
    let flush_cjk = |cjk: &mut Vec<char>, tokens: &mut Vec<String>| {
        if cjk.len() == 1 {
            tokens.push(cjk[0].to_string());
        } else {
            for pair in cjk.windows(2) {
                tokens.push(format!("{}{}", pair[0], pair[1]));
            }
        }
        cjk.clear();
    };
    for character in text.chars() {
        if is_cjk(character) {
            flush_word(&mut word, &mut tokens);
            cjk.push(character);
            continue;
        }
        flush_cjk(&mut cjk, &mut tokens);
        if character.is_alphanumeric() {
            word.extend(character.to_lowercase());
        } else {
            flush_word(&mut word, &mut tokens);
        }
    }
    flush_word(&mut word, &mut tokens);
    flush_cjk(&mut cjk, &mut tokens);
    tokens
}

fn is_cjk(character: char) -> bool {
    matches!(
        character as u32,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2FA1F
    )
}

/// 英文单词的轻量词干归一化：去掉词尾的 `-ment`，再去掉词尾的 `-e`。
pub fn post_stem(word: &str) -> String {
    let mut word = word;
    if let Some(stemmed) = word.strip_suffix("ment")
        && !stemmed.is_empty()
    {
        word = stemmed;
    }
    if let Some(stemmed) = word.strip_suffix('e')
        && !stemmed.is_empty()
    {
        word = stemmed;
    }
    word.to_owned()
}

/// 内置的中英文同义词：同一个意思的中文词和英文词。查询和文档两侧都会
/// 扩展，所以用中文也能搜到只有英文描述的技能，反之亦然。
const SYNONYMS: &[&[&str]] = &[
    &["技能", "skill"],
    &["命令", "command"],
    &["工具", "tool"],
    &["插件", "plugin"],
    &["代理", "agent"],
    &["模型", "model"],
    &["代码", "code"],
    &["审查", "评审", "review"],
    &["部署", "发布", "deploy", "release"],
    &["测试", "test"],
    &["文档", "document", "doc"],
    &["修复", "解决", "fix"],
    &["提交", "commit"],
    &["安全", "security"],
    &["性能", "performance"],
    &["翻译", "translate"],
    &["总结", "摘要", "summarize", "summary"],
    &["搜索", "检索", "search", "retrieve"],
    &["生成", "generate"],
    &["检查", "check"],
    &["优化", "optimize"],
    &["调试", "debug"],
    &["构建", "build"],
    &["分析", "analyze", "analysis"],
    &["重构", "refactor"],
    &["计划", "plan"],
    &["设计", "design"],
    &["配置", "config", "configuration"],
    &["安装", "install"],
    &["运行", "执行", "run", "execute"],
    &["查询", "query"],
    &["数据", "data"],
    &["接口", "api"],
    &["项目", "project"],
    &["任务", "task"],
    &["日志", "log"],
    &["监控", "monitor"],
    &["错误", "问题", "error", "issue", "bug"],
    &["帮助", "help"],
    &["说明", "指南", "guide"],
];

/// 同义词扩展：为每个检索单元补上同一组里的其他词的检索单元。
fn expand(tokens: &[String]) -> Vec<String> {
    let mut expanded = tokens.to_vec();
    for group in SYNONYMS {
        let group_tokens: Vec<String> = group.iter().flat_map(|word| tokenize(word)).collect();
        // 二元组形式的中文词不会整体出现在单元里，所以按“词的单元全部出现”
        // 判断这个词是否在查询中。
        let present = group_tokens.iter().any(|token| tokens.contains(token))
            || group
                .iter()
                .any(|word| tokens.contains(&word.to_lowercase()));
        if present {
            expanded.extend(group_tokens);
        }
    }
    expanded.sort();
    expanded.dedup();
    expanded
}

#[derive(Default)]
struct FieldIndex {
    /// 每个单元在各个文档中出现的次数。
    frequencies: std::collections::HashMap<String, Vec<usize>>,
    /// 每个文档这个字段的长度（单元数）。
    lengths: Vec<usize>,
    total_length: usize,
}

impl FieldIndex {
    fn term_frequency(&self, token: &str, document: usize) -> usize {
        self.frequencies
            .get(token)
            .and_then(|counts| counts.get(document))
            .copied()
            .unwrap_or(0)
    }

    fn idf(&self, token: &str, documents: usize) -> f64 {
        let containing = self.frequencies.get(token).map_or(0, |counts| {
            counts.iter().filter(|count| **count > 0).count()
        });
        // 出现在所有文档中的单元没有区分度，但仍给出一个很小的权重。
        ((documents - containing + 1) as f64 / (containing + 1) as f64) + 1.0
    }
}

/// 一组文档三个字段的索引。
pub struct Index {
    documents: Vec<Document>,
    fields: [FieldIndex; 3],
}

impl Index {
    pub fn build(documents: Vec<Document>) -> Self {
        let mut fields = [
            FieldIndex::default(),
            FieldIndex::default(),
            FieldIndex::default(),
        ];
        for (position, document) in documents.iter().enumerate() {
            let texts = [
                document.name.clone(),
                document.when_to_use.clone().unwrap_or_default(),
                document.description.clone(),
            ];
            for (field, text) in fields.iter_mut().zip(texts) {
                let tokens = expand(&tokenize(&text));
                field.lengths.push(tokens.len());
                field.total_length += tokens.len();
                for token in tokens {
                    let counts = field.frequencies.entry(token).or_default();
                    if counts.len() <= position {
                        counts.resize(position + 1, 0);
                    }
                    counts[position] += 1;
                }
            }
        }
        // 让每个单元的计数表都与文档数一样长，查询时可以直接按位置取。
        for field in &mut fields {
            for counts in field.frequencies.values_mut() {
                counts.resize(documents.len(), 0);
            }
        }
        Self { documents, fields }
    }

    /// 一次检索的匹配单元：查询的单元经过同义词扩展后的集合。
    fn query_tokens(query: &str) -> Vec<String> {
        expand(&tokenize(query))
    }

    /// 一个文档的 BM25 得分：三个字段各自的得分乘以字段权重后相加。
    fn score(&self, document: usize, tokens: &[String], needle: &str) -> f64 {
        let documents = self.documents.len();
        let mut score = 0.0_f64;
        let mut matched = false;
        for (field, weight) in self.fields.iter().zip(FIELD_WEIGHTS) {
            let average = if field.total_length == 0 {
                0.0_f64
            } else {
                field.total_length as f64 / documents as f64
            };
            let length = field.lengths.get(document).copied().unwrap_or(0) as f64;
            for token in tokens {
                let frequency = field.term_frequency(token, document);
                if frequency == 0 {
                    continue;
                }
                matched = true;
                let idf = field.idf(token, documents);
                let normalizer = 1.0_f64 - B + B * (length / average.max(1.0_f64));
                score += weight * idf * (frequency as f64 * (K1 + 1.0_f64))
                    / (frequency as f64 + K1 * normalizer);
            }
        }
        if !matched {
            return 0.0;
        }
        // 查询是名称或描述的子串时加分，让名称正好包含查询的技能排在前面。
        let document = &self.documents[document];
        if document.name.to_lowercase().contains(needle) {
            score += NAME_SUBSTRING_BONUS;
        }
        if document.description.to_lowercase().contains(needle) {
            score += DESCRIPTION_SUBSTRING_BONUS;
        }
        score
    }

    /// 检索，返回按得分从高到低排列的至多 `top_k` 条命中。
    pub fn search(&self, query: &str, top_k: usize) -> Vec<Hit> {
        let query = query.trim();
        // `select:` 前缀按名称直接选定。
        if let Some(name) = query.strip_prefix("select:") {
            let name = name.trim();
            return self
                .documents
                .iter()
                .find(|document| document.name == name)
                .map(|document| {
                    vec![Hit {
                        name: document.name.clone(),
                        description: document.description.clone(),
                        score: SELECT_SCORE as u64,
                    }]
                })
                .unwrap_or_default();
        }
        let tokens = Self::query_tokens(query);
        let needle = query.to_lowercase();
        if tokens.is_empty() {
            return Vec::new();
        }
        let mut hits: Vec<Hit> = self
            .documents
            .iter()
            .enumerate()
            .map(|(position, document)| Hit {
                name: document.name.clone(),
                description: document.description.clone(),
                score: self.score(position, &tokens, &needle).floor() as u64,
            })
            .filter(|hit| hit.score > 0)
            .collect();
        hits.sort_by(|left, right| {
            right
                .score
                .cmp(&left.score)
                .then_with(|| left.name.cmp(&right.name))
        });
        hits.truncate(top_k);
        hits
    }
}

/// 执行一次搜索：`documents` 是当前可以被模型调用的全部技能和命令。
pub fn search(documents: &[Document], query: &str, top_k: usize) -> Outcome {
    let index = Index::build(documents.to_vec());
    let skills = index.search(query, top_k);
    Outcome {
        success: true,
        found: !skills.is_empty(),
        hint: (!skills.is_empty()).then(|| {
            "Call the Skill tool with the name of the skill or command to load its instructions."
                .to_owned()
        }),
        skills,
        error: None,
    }
}

/// 工具面向模型的参数：`query` 必填，`top_k` 可选。
///
/// 工具运行时只接受一部分 JSON Schema 的写法（类型、说明、必填项等），不接受
/// `default` 一类的关键字，所以默认值写在说明里。
pub fn input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "query": {
                "type": "string",
                "description": "Task keywords, for example \"PDF generation\", \"code review\" or \"git commit\". Start with \"select:\" followed by a name to pick that skill or command directly."
            },
            "top_k": {
                "type": "number",
                "description": "The maximum number of skills to return. Defaults to 5."
            }
        },
        "required": ["query"],
        "additionalProperties": false
    })
}

/// 工具面向模型的说明：什么时候使用它，以及下一步做什么。
pub fn describe_for_model() -> String {
    String::from(
        "Search the available skills and commands by task keywords and get their names and \
         descriptions. Use it when a task may need a skill or command that has not been loaded. \
         Then call the Skill tool with the name of the one that fits to load its instructions.",
    )
}

impl Outcome {
    /// 返回给模型的文本。有命中、没有命中和失败三种情况的文案不同，模型
    /// 据此区分“没有合适的技能”和“搜索出了问题”。
    pub fn render(&self) -> String {
        if let Some(error) = &self.error {
            return format!("Search failed: {error}");
        }
        if self.skills.is_empty() {
            return String::from("No matching skills found.");
        }
        let mut out = format!("Found {} matching skill(s):\n", self.skills.len());
        for hit in &self.skills {
            out.push_str(&format!("- {}: {}\n", hit.name, hit.description));
        }
        if let Some(hint) = &self.hint {
            out.push_str(hint);
            out.push('\n');
        }
        if out.chars().count() > MAX_RESULT_CHARS {
            let mut cut: String = out.chars().take(MAX_RESULT_CHARS).collect();
            cut.pop();
            cut.push('…');
            out = cut;
        }
        out
    }

    /// 设计规定的输出结构。
    pub fn to_json(&self) -> Value {
        json!({
            "success": self.success,
            "found": self.found,
            "skills": self.skills.iter().map(|hit| json!({ "name": hit.name, "description": hit.description })).collect::<Vec<_>>(),
            "hint": self.hint,
            "error": self.error,
        })
    }

    /// 空的查询：不进入检索，直接返回失败。
    pub fn empty_query() -> Self {
        Self {
            success: false,
            found: false,
            skills: Vec::new(),
            hint: None,
            error: Some("query must not be empty".to_owned()),
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/search/tests.rs"]
mod tests;
