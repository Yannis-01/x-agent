//! `session` 插件的导出原语：文件名的校验、净化与后缀补全，导出文本的渲染，以及不覆盖已有文件
//! 的写入。
//!
//! 导出流程本身（定位会话与输出目录、读取转录、落盘并映射错误）是 `queries.rs` 的
//! [`Session::export_session`](super::Session::export_session)。

use std::io::{self, Write};
use std::path::{Component, Path};

use context_management_contracts::session_management::session::{Message, SessionError};
use core_contracts::SessionId;
use tempfile::NamedTempFile;

use super::codec::render_message;

/// 导出文件的后缀。
const TXT_SUFFIX: &str = ".txt";

/// Windows 文件名里禁用的字符。
const FORBIDDEN_CHARACTERS: [char; 7] = [':', '"', '*', '?', '<', '>', '|'];

/// 净化后为空时的文件名。
const FALLBACK_FILENAME: &str = "session";

/// 把标题净化成单段文件名（不含后缀）：保留空格与其余可打印字符，只把路径分隔符、控制字符和
/// Windows 禁用字符（`: " * ? < > |`）替换为 `_`；连续的 `_` 合并为一个，首尾的 `_` 与空白去掉；
/// 结果为空时返回 `"session"`。
pub(crate) fn sanitize_filename(title: &str) -> String {
    let mut sanitized = String::with_capacity(title.len());
    // 上一字符是否已被替换成 `_`：连续的不安全字符只留一个 `_`。
    let mut after_underscore = false;
    for character in title.chars() {
        if is_unsafe(character) {
            if !after_underscore {
                sanitized.push('_');
                after_underscore = true;
            }
        } else {
            sanitized.push(character);
            after_underscore = false;
        }
    }
    let trimmed =
        sanitized.trim_matches(|character: char| character == '_' || character.is_whitespace());
    if trimmed.is_empty() {
        FALLBACK_FILENAME.to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// 调用方给出的导出文件名必须是纯文件名：非空，且只含一个普通路径段——没有分隔符、`..`、盘符
/// 或根。否则 `directory.join(filename)` 会落到会话目录之外（绝对路径覆盖基目录，`..` 向上穿越）。
pub(crate) fn plain_filename(filename: &str) -> Result<&str, SessionError> {
    let mut components = Path::new(filename).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) => Ok(filename),
        _ => Err(SessionError::InvalidInput(format!(
            "export filename must be a plain file name: {filename:?}"
        ))),
    }
}

/// 导出文件名：已以 `.txt` 结尾时原样使用，否则补上后缀。
pub(crate) fn with_txt_suffix(filename: &str) -> String {
    if filename.ends_with(TXT_SUFFIX) {
        filename.to_owned()
    } else {
        format!("{filename}{TXT_SUFFIX}")
    }
}

/// 由标题生成的导出文件名：[`sanitize_filename`] 净化后加 `.txt`。
pub(crate) fn title_filename(title: &str) -> String {
    with_txt_suffix(&sanitize_filename(title))
}

/// 导出文本：首三行是 `# codeagent session export`、`session: {id}`、`cwd: {cwd}`，空一行之后按
/// [`render_message`] 逐条渲染消息。
pub(crate) fn render_export(session_id: &SessionId, cwd: &Path, messages: &[Message]) -> String {
    let mut out = format!(
        "# codeagent session export\nsession: {session_id}\ncwd: {}\n\n",
        cwd.display()
    );
    for message in messages {
        out.push_str(&render_message(message));
    }
    out
}

/// 以独占创建方式把 `content` 写入 `path`：文件已存在时失败而不覆盖；返回写入的字节数。
pub(crate) fn write_new_file(path: &Path, content: &str) -> io::Result<u64> {
    // 先写同目录临时文件，成功后再以“禁止覆盖”的方式发布：写入失败不会留下占用目标名的残片。
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut temp = NamedTempFile::new_in(parent)?;
    temp.write_all(content.as_bytes())?;
    temp.as_file_mut().sync_all()?;
    temp.persist_noclobber(path).map_err(|error| error.error)?;
    Ok(content.len() as u64)
}

/// 字符能否出现在文件名里：路径分隔符、控制字符与 Windows 禁用字符不能。
fn is_unsafe(character: char) -> bool {
    matches!(character, '/' | '\\')
        || character.is_control()
        || FORBIDDEN_CHARACTERS.contains(&character)
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session/export/tests.rs"]
mod tests;
