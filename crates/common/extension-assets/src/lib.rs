//! 文件型 Agent 扩展（技能、命令与子代理定义）共用的解析逻辑。
//!
//! 这个 crate 负责文件头的提取、名称的校验，以及技能和命令的调用策略字段的
//! 解析和校验；几个扩展插件都使用它，这样它们在磁盘格式上的基本行为就不会
//! 出现差异。按目录扫描并加载技能文件和命令文件（[`scan_skills`]、
//! [`scan_commands`]）的过程也在这里，内置的文件系统来源和插件来源共用。

pub mod frontmatter;
pub mod loaders;
pub mod paths;
pub mod policy;
pub mod usage;

pub use frontmatter::{
    Frontmatter, FrontmatterText, parse_frontmatter, read_frontmatter_file, read_text_file,
    split_frontmatter,
};
pub use loaders::{LoadedCommand, LoadedSkill, scan_commands, scan_skills};
pub use paths::{
    display_path, normalize_absolute, strip_verbatim_prefix, validate_agent_name,
    validate_command_name, validate_skill_name,
};
pub use policy::{
    CommandFields, FieldIssue, FieldReport, Policy, RunContext, Shell, SkillFields, glob_is_valid,
    parse_command_fields, parse_policy, parse_skill_fields, placeholder_hints,
    validate_command_file, validate_skill_file,
};

/// Maximum accepted size of one extension file before parsing is skipped.
pub const DEFAULT_MAX_FILE_BYTES: usize = 64 * 1024;

/// 解析单个扩展文件时可能出现的错误。
///
/// 错误信息刻意不包含文件内容：它们会出现在日志和诊断里。
#[derive(Debug, thiserror::Error)]
pub enum AssetError {
    /// 文件超过 [`DEFAULT_MAX_FILE_BYTES`]，解析被跳过。
    #[error("extension file is too large")]
    TooLarge,
    /// 文件开头没有 `---` frontmatter 块。
    #[error("extension file is missing YAML frontmatter")]
    MissingFrontmatter,
    /// frontmatter 块存在，但不是合法的 YAML。
    #[error("invalid YAML frontmatter")]
    InvalidFrontmatter(#[source] serde_yaml::Error),
    /// 文件内容不是合法的 UTF-8 文本。
    #[error("extension file is not valid UTF-8 text")]
    InvalidText,
    /// 从文件路径推导出的扩展名称不合法。
    #[error("invalid extension name")]
    InvalidName,
    /// 路径指向的不是普通文件（FIFO、目录、设备等），不读取。
    #[error("extension path is not a regular file")]
    NotRegularFile,
    /// 读取文件失败。
    #[error("extension file could not be read")]
    Io(#[source] std::io::Error),
}

impl AssetError {
    /// 适用于诊断的简短稳定原因码；永不包含文件内容。
    pub fn reason(&self) -> &'static str {
        match self {
            Self::TooLarge => "too_large",
            Self::MissingFrontmatter => "missing_frontmatter",
            Self::InvalidFrontmatter(_) => "invalid_frontmatter",
            Self::InvalidText => "invalid_text",
            Self::InvalidName => "invalid_name",
            Self::NotRegularFile => "not_regular_file",
            Self::Io(_) => "io",
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/tests.rs"]
mod tests;

pub mod compat;

pub use compat::*;
