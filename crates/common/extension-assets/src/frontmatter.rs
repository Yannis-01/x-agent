//! `---` frontmatter 的提取，以及扩展加载器共用的小型访问器。
//!
//! 本次交付只关心 `name` 和 `description`。未知字段会被解析为 YAML，
//! 但不会使用，因此将来新增字段不会改变文件格式或加载器的入口。

use crate::{AssetError, DEFAULT_MAX_FILE_BYTES};
use std::{collections::BTreeMap, fs, io::Read, path::Path};

/// 一个扩展文件的 frontmatter 键值，以及其后的 Markdown 正文。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Frontmatter {
    /// frontmatter 中字符串键对应的原始 YAML 值，按名称排序。
    pub values: BTreeMap<String, serde_yaml::Value>,
    /// 两个 `---` 标记之间的原始 YAML 文本。校验器用它定位字段所在的行号。
    pub yaml: String,
    /// 结束标记 `---` 之后的内容。
    pub body: String,
}

impl Frontmatter {
    /// 文件头中某个键所在的文件行号，从 1 开始；文件头从第 1 行的 `---`
    /// 开始。只认顶格书写的键，找不到时返回 `None`。
    pub fn line_of(&self, key: &str) -> Option<u64> {
        self.yaml
            .lines()
            .position(|line| {
                let Some((head, _)) = line.split_once(':') else {
                    return false;
                };
                let head = head
                    .trim()
                    .trim_matches(|quote| quote == '"' || quote == '\'');
                head == key
            })
            .map(|index| index as u64 + 2)
    }

    /// 把某个键的值作为非空字符串借用返回；其它类型的值视为不存在。
    pub fn text(&self, key: &str) -> Option<&str> {
        self.values.get(key).and_then(|value| match value {
            serde_yaml::Value::String(text) if !text.trim().is_empty() => Some(text.as_str()),
            _ => None,
        })
    }

    /// 把某个键的值读取为字符串。与 [`Frontmatter::text`] 不同，它也接受
    /// 数字和布尔值，因为作者写 `version: 2` 和写 `version: "2"` 一样常见。
    /// 空的标量值视为不存在。
    pub fn scalar(&self, key: &str) -> Option<String> {
        self.values.get(key).and_then(|value| match value {
            serde_yaml::Value::String(text) if !text.trim().is_empty() => {
                Some(text.trim().to_owned())
            }
            serde_yaml::Value::Number(number) => Some(number.to_string()),
            serde_yaml::Value::Bool(flag) => Some(flag.to_string()),
            _ => None,
        })
    }
}

/// 一份文件按 frontmatter 规则拆成的原文片段，供只改写其中一段的写入方使用。
///
/// 把四段按顺序拼起来得到的就是原文件。写入方替换 `yaml` 或 `body` 之后，
/// 其余部分可以原样保留。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrontmatterText<'a> {
    /// 开头的 `---` 行，连同它前面的字节序标记和它自己的换行符。
    pub opening: &'a str,
    /// 两个标记之间的 YAML 原文。
    pub yaml: &'a str,
    /// 结束的 `---` 行，连同它的换行符；文件在这一行结束时没有换行符。
    pub closing: &'a str,
    /// 结束标记之后的内容。
    pub body: &'a str,
}

/// 按与 [`parse_frontmatter`] 相同的规则把一份文件拆成四段。
///
/// 缺少 `---` 块属于正常、可恢复的跳过。
pub fn split_frontmatter(raw: &str) -> Result<FrontmatterText<'_>, AssetError> {
    let text = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut lines = text.split_inclusive('\n');
    let Some(first) = lines.next() else {
        return Err(AssetError::MissingFrontmatter);
    };
    if first.trim_end_matches(['\r', '\n']).trim() != "---" {
        return Err(AssetError::MissingFrontmatter);
    }

    let start = raw.len() - text.len() + first.len();
    let mut offset = start;
    let mut closing = None;
    for line in lines {
        offset += line.len();
        // 只认独立成行、未缩进的 `---`：YAML 块标量里缩进的 `---` 属于元数据，
        // 不能当作结束标记，否则其后的元数据会被当成正文。
        //
        // 行尾的空格和制表符不算缩进，要去掉：起始标记接受 `--- ` 这样的写法，
        // 结束标记却因为多一个空格而匹配不上的话，整个文件会被判为缺少
        // frontmatter。行首的空白必须保留参与比较，这正是排除缩进 `---` 的依据。
        if line.trim_end_matches(['\r', '\n', ' ', '\t']) == "---" {
            closing = Some(offset - line.len());
            break;
        }
    }
    let Some(end) = closing else {
        return Err(AssetError::MissingFrontmatter);
    };
    Ok(FrontmatterText {
        opening: &raw[..start],
        yaml: &raw[start..end],
        closing: &raw[end..offset],
        body: &raw[offset..],
    })
}

/// Quote scalar values which commonly make otherwise valid frontmatter fail YAML
/// parsing. Native YAML remains the first and authoritative parser.
fn quote_problematic_values(yaml: &str) -> String {
    yaml.lines()
        .map(|line| {
            if line.starts_with(char::is_whitespace) || line.trim_start().starts_with('#') {
                return line.to_owned();
            }
            let Some(colon) = line.find(':') else {
                return line.to_owned();
            };
            let (head, value) = line.split_at(colon + 1);
            let (value, comment) = split_yaml_comment(value);
            let trimmed = value.trim();
            if trimmed.is_empty()
                || trimmed.starts_with(['"', '\'', '[', '{', '|', '>', '&', '*', '!', '%', '`'])
                || !trimmed
                    .chars()
                    .any(|character| matches!(character, ':' | '#' | '{' | '}' | '[' | ']'))
            {
                return line.to_owned();
            }
            let escaped = trimmed.replace('\\', "\\\\").replace('"', "\\\"");
            if comment.is_empty() {
                format!("{head} \"{escaped}\"")
            } else {
                format!("{head} \"{escaped}\" {comment}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn split_yaml_comment(value: &str) -> (&str, &str) {
    value
        .match_indices('#')
        .find(|(index, _)| {
            *index > 0
                && value[..*index]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_whitespace)
        })
        .map_or((value, ""), |(index, _)| value.split_at(index))
}
/// 解析开头的 `---` 块。缺少该块属于正常、可恢复的跳过；
/// YAML 格式错误会附带解析器的错误信息返回。
pub fn parse_frontmatter(raw: &str) -> Result<Frontmatter, AssetError> {
    let text = split_frontmatter(raw)?;
    // 空块（`---\n---`）是一个没有元数据的合法文件；把它当作空映射，
    // 而不是解析失败。
    let values = if text.yaml.trim().is_empty() {
        BTreeMap::new()
    } else {
        let parsed: serde_yaml::Value = match serde_yaml::from_str(text.yaml) {
            Ok(parsed) => parsed,
            Err(error) => match serde_yaml::from_str(&quote_problematic_values(text.yaml)) {
                Ok(parsed) => parsed,
                Err(_) => return Err(AssetError::InvalidFrontmatter(error)),
            },
        };
        let serde_yaml::Value::Mapping(mapping) = parsed else {
            return Err(AssetError::MissingFrontmatter);
        };
        mapping
            .into_iter()
            .filter_map(|(key, value)| match key {
                serde_yaml::Value::String(key) => Some((key, value)),
                _ => None,
            })
            .collect()
    };
    Ok(Frontmatter {
        values,
        yaml: text.yaml.to_owned(),
        body: text.body.to_owned(),
    })
}

/// 读取至多 `max_bytes` 字节并解析 frontmatter。
pub fn read_frontmatter_file(path: &Path, max_bytes: usize) -> Result<Frontmatter, AssetError> {
    parse_frontmatter(&read_text_file(path, max_bytes)?)
}

/// 把一个普通文件读作 UTF-8 文本，至多 `max_bytes` 字节。
///
/// 文件只打开一次，并且实际读取的字节数被限制在 `max_bytes + 1`：多出的
/// 一个字节只用来判断文件是否超限。这样即使文件在打开之后被替换或增大，
/// 读入内存的数据量也不会超过上限。
pub fn read_text_file(path: &Path, max_bytes: usize) -> Result<String, AssetError> {
    let max_bytes = max_bytes.clamp(1, DEFAULT_MAX_FILE_BYTES);
    // Reject already-present FIFOs and devices before open; check the opened
    // handle again to avoid reading a non-regular file after a replacement.
    if !fs::metadata(path).map_err(AssetError::Io)?.is_file() {
        return Err(AssetError::NotRegularFile);
    }
    let mut file = fs::File::open(path).map_err(AssetError::Io)?;
    if !file.metadata().map_err(AssetError::Io)?.is_file() {
        return Err(AssetError::NotRegularFile);
    }
    let mut bytes = Vec::with_capacity(max_bytes.min(64 * 1024));
    // 读取上限比允许的大小多一个字节：读到 `max_bytes + 1` 字节即说明超限。
    let limit = max_bytes.saturating_add(1);
    let mut buffer = [0u8; 8192];
    let chunk = buffer.len();
    loop {
        let remaining = limit - bytes.len();
        if remaining == 0 {
            return Err(AssetError::TooLarge);
        }
        let read = file
            .read(&mut buffer[..remaining.min(chunk)])
            .map_err(AssetError::Io)?;
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&buffer[..read]);
    }
    if bytes.len() > max_bytes {
        return Err(AssetError::TooLarge);
    }
    String::from_utf8(bytes).map_err(|_| AssetError::InvalidText)
}
