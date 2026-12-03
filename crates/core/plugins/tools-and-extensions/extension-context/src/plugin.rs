//! 扩展上下文插件：把可用的技能与命令目录注入系统提示词。
//!
//! 模型通过系统提示词发现 `/name` 形式的技能和命令。本插件向
//! `ContextPromptService` 注册一个提示词段落，每次组装时动态读取两个目录，
//! 因此目录变化无需重新注册即可反映到提示词中。
//!
//! 两个目录和提示词服务都是可选依赖：缺少任何一个，插件照常激活，只是
//! 贡献空段落或不注册——与 skill-management 依赖斜杠注册表的方式一致。

use context_management_contracts::context::context_prompt::PromptSection;
use context_management_contracts::context::service::ContextPromptService;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext};
use skill_command_contracts::{CommandCatalogService, SkillCatalogService};
use std::{convert::Infallible, io, sync::Arc};

/// 提示词段落的名称。不能与 [`context_management_contracts::context::context_prompt::PROTECTED_SECTION_NAMES`]
/// 中的受保护名称冲突。
pub const SECTION_NAME: &str = "available_extensions";

/// 段落的优先级。内置段落在 0（产品前言）和 100（环境信息）；扩展目录
/// 放在它们之后、动态内容之前。
pub const SECTION_PRIORITY: u32 = 200;

/// 一条目录记录在提示词中的一行。
pub struct Entry {
    pub name: String,
    pub description: String,
}

/// 把目录记录渲染成提示词文本。没有可用资产时返回空串，组装器会丢弃空段。
pub fn render(entries: &[Entry]) -> String {
    if entries.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "可用扩展（技能与命令）。调用方式：在输入中以 `/名称` 单独一行引用，正文会作为你的下一条指令载入。\n",
    );
    for entry in entries {
        out.push_str(&format!("- `/{}`: {}\n", entry.name, entry.description));
    }
    out
}

/// 收集两个目录的条目。同名的技能和命令都保留——两者目录独立，由用户
/// 选择调用哪一个。
pub fn collect(
    skills: Option<&SkillCatalogService>,
    commands: Option<&CommandCatalogService>,
) -> Vec<Entry> {
    let mut entries = Vec::new();
    if let Some(skills) = skills {
        for skill in skills.list().unwrap_or_default() {
            if skill.enabled {
                entries.push(Entry {
                    name: skill.name,
                    description: skill.description,
                });
            }
        }
    }
    if let Some(commands) = commands {
        for command in commands.list().unwrap_or_default() {
            entries.push(Entry {
                name: command.name,
                description: command.description,
            });
        }
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    entries.dedup_by(|a, b| a.name == b.name);
    entries
}

pub struct ExtensionContextPlugin;

impl Plugin for ExtensionContextPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "codeagent.extension.context"
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, (): &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .optional::<ContextPromptService>()
            .optional::<SkillCatalogService>()
            .optional::<CommandCatalogService>()
    }

    async fn apply(&self, context: PluginRunContext, (): &Self::Input) -> Result<(), io::Error> {
        // 没有提示词服务就没有注册目标；两个目录各自可选，缺哪个就不列哪个。
        let Ok(prompt) = context.service_snapshot::<ContextPromptService>() else {
            return Ok(());
        };
        let skills = context
            .service_snapshot::<SkillCatalogService>()
            .ok()
            .map(|arc| (*arc).clone());
        let commands = context
            .service_snapshot::<CommandCatalogService>()
            .ok()
            .map(|arc| (*arc).clone());
        let handle = prompt
            .api
            .register_section(PromptSection {
                name: SECTION_NAME.to_owned(),
                priority: SECTION_PRIORITY,
                // 目录在会话期内可变（启用/禁用、文件增删），而 ContextPrompt
                // 只在自身事件时让普通段落的会话缓存失效。作为易失段落每轮
                // 重算，提示词才能跟随目录；列表很短，重算成本可以忽略。
                cache_break: true,
                get_prompt: Arc::new(move |_| render(&collect(skills.as_ref(), commands.as_ref()))),
            })
            .map_err(|_| io::Error::other("extension section is already registered"))?;

        // PromptSectionHandle 不是 RAII 句柄：drop 不会注销。取消时显式调
        // unregister_section，否则插件释放后段落会一直留在提示词里。
        let cancellation = context.cancellation();
        context
            .spawn_task(async move {
                cancellation.cancelled().await;
                let _ = prompt.api.unregister_section(handle);
            })
            .map_err(io::Error::other)?;
        Ok(())
    }
}

mod factory;
pub use factory::{Activation, Factory};
