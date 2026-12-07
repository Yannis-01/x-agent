//! 技能、命令和子代理加载器共用的名称与显示路径检查。

use crate::AssetError;
use std::path::Path;

/// 把路径统一成正斜杠形式，供日志、错误消息和线协议使用，
/// 这样 Windows 与其他平台的输出保持一致。
pub fn display_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// 校验技能名称。技能和命令的名称都是类似命令的标识符：允许使用冒号，
/// 这样将来引入命名空间（如 `plugin:skill`）时不需要更改格式。
pub fn validate_skill_name(name: &str) -> Result<(), AssetError> {
    validate(name)
}

/// 校验命令名称，规则与 [`validate_skill_name`] 相同。
pub fn validate_command_name(name: &str) -> Result<(), AssetError> {
    validate(name)
}

/// 校验子代理名称。
///
/// 子代理由模型按名称选择，名称也可能出现在命令行参数里，因此只接受小写字母、
/// 数字和连字符，并以字母或数字开头和结尾。允许大小写混用会在不区分大小写的
/// 文件系统上让两个名称指向同一个文件。
pub fn validate_agent_name(name: &str) -> Result<(), AssetError> {
    let is_word_character =
        |character: char| character.is_ascii_lowercase() || character.is_ascii_digit();
    if name.is_empty()
        || name.len() > 64
        || !name.starts_with(is_word_character)
        || !name.ends_with(is_word_character)
        || !name
            .chars()
            .all(|character| is_word_character(character) || character == '-')
    {
        return Err(AssetError::InvalidName);
    }
    Ok(())
}

fn validate(name: &str) -> Result<(), AssetError> {
    if name.is_empty()
        || name.len() > 128
        || name == "."
        || name == ".."
        || name.chars().any(char::is_control)
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
    {
        return Err(AssetError::InvalidName);
    }
    for character in name.chars() {
        if character.is_ascii_alphanumeric()
            || character == '-'
            || character == '_'
            || character == ':'
        {
            continue;
        }
        return Err(AssetError::InvalidName);
    }
    Ok(())
}

#[cfg(test)]
#[path = "../tests/unit/paths/tests.rs"]
mod tests;
