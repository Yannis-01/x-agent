//! 导出文件名策略：标题净化、显式文件名校验与 `.txt` 后缀。
//!
//! 显式给出的文件名必须是纯文件名并避开 Windows 设备名，否则 `directory.join(filename)` 会落到
//! 会话目录之外（绝对路径覆盖基目录、`..` 向上穿越）或在 Windows 上写到设备而不是文件。设备名
//! 在所有平台上一律拒绝：导出文件可能被同步到 Windows。

use std::path::{Component, Path};

use super::ExportError;

/// 导出文件的后缀。
const TXT_SUFFIX: &str = ".txt";

/// Windows 文件名里禁用的字符。
const FORBIDDEN_CHARACTERS: [char; 7_usize] = [':', '"', '*', '?', '<', '>', '|'];

/// 净化后为空或命中设备名时的文件名。
const FALLBACK_FILENAME: &str = "session";

/// Windows 保留的设备名：整名或第一个 `.` 之前的部分与之相同（不区分大小写）即命中。
const RESERVED_DEVICE_NAMES: [&str; 4_usize] = ["CON", "PRN", "AUX", "NUL"];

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

/// 调用方给出的导出文件名：必须是纯文件名——非空，只含一个普通路径段，没有分隔符、`..`、盘符、
/// 根或控制字符，且补上 `.txt` 后不是设备名。已以 `.txt` 结尾时原样使用，否则补上后缀。
pub(crate) fn explicit_filename(filename: &str) -> Result<String, ExportError> {
    let mut components = Path::new(filename).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) => {}
        _ => {
            return Err(ExportError::InvalidInput(format!(
                "export filename must be a plain file name: {filename:?}"
            )));
        }
    }
    if filename.chars().any(char::is_control) {
        return Err(ExportError::InvalidInput(
            "export filename must not contain control characters".to_owned(),
        ));
    }
    let filename = with_txt_suffix(filename);
    if is_reserved_device_name(&filename) {
        return Err(ExportError::InvalidInput(format!(
            "export filename is a reserved device name: {filename:?}"
        )));
    }
    Ok(filename)
}

/// 由标题生成的导出文件名：[`sanitize_filename`] 净化后加 `.txt`；净化结果命中设备名时改用
/// `"session.txt"`。
pub(crate) fn title_filename(title: &str) -> String {
    let filename = with_txt_suffix(&sanitize_filename(title));
    if is_reserved_device_name(&filename) {
        format!("{FALLBACK_FILENAME}{TXT_SUFFIX}")
    } else {
        filename
    }
}

/// 导出文件名：已以 `.txt` 结尾时原样使用，否则补上后缀。
fn with_txt_suffix(filename: &str) -> String {
    if filename.ends_with(TXT_SUFFIX) {
        filename.to_owned()
    } else {
        format!("{filename}{TXT_SUFFIX}")
    }
}

/// 是否为 Windows 设备名：`CON` / `PRN` / `AUX` / `NUL`，或 `COM1`–`COM9`、`LPT1`–`LPT9`；
/// 只看第一个 `.` 之前的部分，不区分大小写。
fn is_reserved_device_name(filename: &str) -> bool {
    let stem = filename
        .split_once('.')
        .map_or(filename, |(stem, _)| stem)
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    if RESERVED_DEVICE_NAMES.contains(&stem.as_str()) {
        return true;
    }
    let numbered = |prefix: &str| {
        stem.strip_prefix(prefix).is_some_and(|digits| {
            matches!(digits.as_bytes(), [digit] if digit.is_ascii_digit() && *digit != b'0')
        })
    };
    numbered("COM") || numbered("LPT")
}

/// 字符能否出现在文件名里：路径分隔符、控制字符与 Windows 禁用字符不能。
fn is_unsafe(character: char) -> bool {
    matches!(character, '/' | '\\')
        || character.is_control()
        || FORBIDDEN_CHARACTERS.contains(&character)
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session_export/filename/tests.rs"]
mod tests;
