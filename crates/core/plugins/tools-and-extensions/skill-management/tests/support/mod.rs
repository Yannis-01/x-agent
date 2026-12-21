//! 搬自命令插件的测试共用的小工具。
//!
//! 这些测试原先直接挂载命令插件。命令插件并入技能插件之后，它们挂载的是
//! 带有命令配置的技能插件：命令目录由它发布，行为与合并前一致。技能插件
//! 总是同时提供技能目录，并随内置技能一起挂载，所以：
//!
//! - 技能的两个目录指向空路径，磁盘上不会出现任何技能；
//! - 斜杠命令注册表里会多出内置技能的命令，列出名称时用 [`file_names`]
//!   把它们连同注册表内置的命令一起滤掉。

use codeagent_plugin_skill_management::{CommandConfig, SkillConfig};
use skill_command_contracts::SlashCommandRegistryService;
use std::path::Path;

/// 只带命令配置的技能插件配置：命令的用户级和项目级目录按参数给出。
pub fn command_only(user: &Path, project: &Path) -> SkillConfig {
    SkillConfig::new("", "").with_commands(CommandConfig::new(user, project))
}

/// 注册表里由磁盘上的文件贡献的名称，按名称排序。注册表内置的命令
/// （`/reload`、`/statusline`）和随技能插件挂载的内置技能不在其中。
pub fn file_names(registry: &SlashCommandRegistryService) -> Vec<String> {
    let mut names: Vec<String> = registry
        .list()
        .into_iter()
        .filter(|command| {
            command.name != "reload"
                && command.name != codeagent_plugin_slash_command::STATUSLINE_COMMAND_NAME
                && !codeagent_plugin_skill_management::BUNDLED_SKILL_NAMES
                    .contains(&command.name.as_str())
        })
        .map(|command| command.name)
        .collect();
    names.sort();
    names
}
