//! 两个扩展加载器共用的名称与显示路径检查。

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
