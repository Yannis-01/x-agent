//! `---` frontmatter 的提取，以及两个插件共用的小型访问器。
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
    /// 结束标记 `---` 之后的内容。
    pub body: String,
}

impl Frontmatter {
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

/// 解析开头的 `---` 块。缺少该块属于正常、可恢复的跳过；
/// YAML 格式错误会附带解析器的错误信息返回。
pub fn parse_frontmatter(raw: &str) -> Result<Frontmatter, AssetError> {
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut lines = raw.split_inclusive('\n');
    let Some(first) = lines.next() else {
        return Err(AssetError::MissingFrontmatter);
    };
    if first.trim_end_matches(['\r', '\n']).trim() != "---" {
        return Err(AssetError::MissingFrontmatter);
    }

    let start = first.len();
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

    let yaml = &raw[start..end];
    // 空块（`---\n---`）是一个没有元数据的合法文件；把它当作空映射，
    // 而不是解析失败。
    let values = if yaml.trim().is_empty() {
        BTreeMap::new()
    } else {
        let parsed: serde_yaml::Value =
            serde_yaml::from_str(yaml).map_err(AssetError::InvalidFrontmatter)?;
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
    let body = raw[end..]
        .split_once('\n')
        .map(|(_, body)| body.to_owned())
        .unwrap_or_default();
    Ok(Frontmatter { values, body })
}

/// 读取至多 `max_bytes` 字节并解析 frontmatter。
///
/// 文件只打开一次，并且实际读取的字节数被限制在 `max_bytes + 1`：多出的
/// 一个字节只用来判断文件是否超限。这样即使文件在打开之后被替换或增大，
/// 读入内存的数据量也不会超过上限。
pub fn read_frontmatter_file(path: &Path, max_bytes: usize) -> Result<Frontmatter, AssetError> {
    let max_bytes = max_bytes.clamp(1, DEFAULT_MAX_FILE_BYTES);
    let mut file = fs::File::open(path).map_err(AssetError::Io)?;
    // 只读取普通文件。FIFO（命名管道）、设备等特殊文件不在这里处理：在 Unix
    // 上打开一个没有写入端的 FIFO 会一直等待，大小上限和下面的读取循环都
    // 轮不到执行；读设备则可能读不到尽头。路径在扫描时被并发替换成特殊文件
    // 的情况也由这一步拒绝，因为检查的是打开后的文件本身，而不是路径。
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
    let text = String::from_utf8(bytes).map_err(|_| AssetError::InvalidText)?;
    parse_frontmatter(&text)
}
