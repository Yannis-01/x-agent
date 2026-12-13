//! 把已启用的插件携带的技能、命令和子代理提供给各自的目录。
//!
//! 每个启用的插件实例是一个来源。技能和命令的名称带上 `插件名:` 前缀，来源
//! 层级是 [`ExtensionScope::Plugin`]；项目级和项目本地的实例只在它绑定的项目
//! 目录里生效。
//!
//! 子代理与技能、命令一样注册在插件的命名空间里，名称是 `插件名:名称`，来源是
//! [`AgentSource::Plugin`]。前缀由这里加上：定义文件里的 `name` 仍然只能使用小写
//! 字母、数字和连字符。有了命名空间，插件的子代理不会与同名的本地子代理冲突，
//! 清单里也能看出一个子代理来自哪个插件。子代理目录不按项目目录区分定义，因此
//! 只有对服务的工作目录生效的实例才提供子代理。

use codeagent_extension_assets::{
    DEFAULT_MAX_FILE_BYTES, display_path, read_frontmatter_file, scan_commands, scan_skills,
};
use plugin_management_contracts::{CommandsDeclaration, PluginManifest, PluginScope};
use skill_command_contracts::{
    CommandCatalogService, CommandDefinition, CommandProvider, CommandProviderRegistration,
    CommandSummary, ExtensionError, ExtensionScope, SkillCatalogService, SkillDefinition,
    SkillProvider, SkillProviderRegistration, SkillState, SkillSummary,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use subagent_management_contracts::{
    AgentCatalogError, AgentDefinition, AgentProvider, AgentProviderRegistration, AgentSource,
    SubagentCatalogService, parse_agent_definition,
};

/// 名称里插件与它提供的技能、命令之间的分隔符。
const NAMESPACE: char = ':';
/// 清单没有声明位置时技能所在的目录。
const DEFAULT_SKILLS: &str = "skills";
/// 清单没有声明位置时命令所在的目录。
const DEFAULT_COMMANDS: &str = "commands";
/// 清单没有声明位置时子代理所在的目录。
const DEFAULT_AGENTS: &str = "agents";

/// 一个处于启用状态的插件实例：一份安装和它的清单。
pub struct PluginInstance {
    /// 插件的标识，形式是 `名称@市场`。
    pub id: String,
    /// 插件所在的市场。
    pub marketplace: String,
    /// 安装的范围。
    pub scope: PluginScope,
    /// 插件的安装目录。
    pub root: PathBuf,
    /// 项目级和项目本地的安装所绑定的项目目录；用户级的安装是 `None`。
    pub project: Option<PathBuf>,
    /// 插件的清单。
    pub manifest: PluginManifest,
}

impl PluginInstance {
    /// 这个实例是否对 `directory` 这个项目目录生效。没有给出目录时指进程的
    /// 当前目录。
    fn applies_to(&self, directory: Option<&Path>) -> bool {
        let Some(project) = &self.project else {
            return true;
        };
        let directory = directory
            .map(Path::to_path_buf)
            .or_else(|| std::env::current_dir().ok());
        directory.is_some_and(|directory| crate::config::same_path(project, &directory))
    }
}

/// 清单里声明的一组位置；没有声明时使用默认位置。
fn declared(
    declared: Option<&plugin_management_contracts::PathList>,
    default: &str,
) -> Vec<PathBuf> {
    declared.map_or_else(
        || vec![PathBuf::from(default)],
        |list| list.paths().iter().map(PathBuf::from).collect(),
    )
}

fn qualified(plugin: &str, name: &str) -> String {
    format!("{plugin}{NAMESPACE}{name}")
}

/// 去掉名称里的插件前缀。名称不属于这个插件时返回 `NotFound`。
fn unqualified<'a>(plugin: &str, name: &'a str) -> Result<&'a str, ExtensionError> {
    name.strip_prefix(plugin)
        .and_then(|rest| rest.strip_prefix(NAMESPACE))
        .ok_or_else(|| ExtensionError::NotFound(name.to_owned()))
}

/// 插件来源的层级。
fn extension_scope(scope: PluginScope) -> ExtensionScope {
    use skill_command_contracts::PluginScope as Layer;
    match scope {
        PluginScope::User => ExtensionScope::Plugin(Layer::User),
        PluginScope::Project => ExtensionScope::Plugin(Layer::Project),
        PluginScope::Local => ExtensionScope::Plugin(Layer::Local),
        PluginScope::Managed => ExtensionScope::Builtin,
    }
}

/// 一个启用的插件提供的技能。
pub struct PluginSkillProvider {
    instance: Arc<PluginInstance>,
    roots: Vec<PathBuf>,
}

impl PluginSkillProvider {
    /// 为一个实例创建来源；插件没有技能目录时返回 `None`。
    fn new(instance: Arc<PluginInstance>) -> Option<Self> {
        let roots: Vec<PathBuf> = declared(instance.manifest.skills.as_ref(), DEFAULT_SKILLS)
            .into_iter()
            .map(|location| instance.root.join(location))
            .filter(|root| root.is_dir())
            .collect();
        (!roots.is_empty()).then_some(Self { instance, roots })
    }

    fn scan(&self) -> Vec<codeagent_extension_assets::LoadedSkill> {
        let mut skills = Vec::new();
        for root in &self.roots {
            for skill in scan_skills(root, DEFAULT_MAX_FILE_BYTES) {
                // 插件在几个位置声明了同名的技能时，先找到的生效。
                if skills
                    .iter()
                    .any(|known: &codeagent_extension_assets::LoadedSkill| known.name == skill.name)
                {
                    continue;
                }
                skills.push(skill);
            }
        }
        skills
    }

    fn summary(&self, skill: &codeagent_extension_assets::LoadedSkill) -> SkillSummary {
        SkillSummary {
            name: qualified(&self.instance.manifest.name, &skill.name),
            description: skill.description.clone(),
            when_to_use: skill.when_to_use.clone(),
            version: skill.version.clone(),
            scope: extension_scope(self.instance.scope),
            // 可见性属于目录的状态；插件来源的资产状态是锁定的，这里始终报告为启用。
            state: SkillState::On,
            path: skill.path.clone(),
            is_bundle: skill.is_bundle,
            fields: skill.fields.clone(),
        }
    }
}

impl SkillProvider for PluginSkillProvider {
    fn list(&self) -> Result<Vec<SkillSummary>, ExtensionError> {
        Ok(self
            .scan()
            .iter()
            .map(|skill| self.summary(skill))
            .collect())
    }

    fn get(&self, name: &str) -> Result<SkillDefinition, ExtensionError> {
        let bare = unqualified(&self.instance.manifest.name, name)?;
        self.scan()
            .into_iter()
            .find(|skill| skill.name == bare)
            .map(|skill| SkillDefinition {
                summary: self.summary(&skill),
                content: skill.content,
                directory: skill.directory,
            })
            .ok_or_else(|| ExtensionError::NotFound(name.to_owned()))
    }

    fn list_at(&self, directory: Option<&Path>) -> Result<Vec<SkillSummary>, ExtensionError> {
        if self.instance.applies_to(directory) {
            self.list()
        } else {
            Ok(Vec::new())
        }
    }

    fn get_at(
        &self,
        name: &str,
        directory: Option<&Path>,
    ) -> Result<SkillDefinition, ExtensionError> {
        if self.instance.applies_to(directory) {
            self.get(name)
        } else {
            Err(ExtensionError::NotFound(name.to_owned()))
        }
    }

    fn scope(&self) -> ExtensionScope {
        extension_scope(self.instance.scope)
    }
}

/// 一个启用的插件提供的命令。
pub struct PluginCommandProvider {
    instance: Arc<PluginInstance>,
    roots: Vec<PathBuf>,
}

impl PluginCommandProvider {
    /// 为一个实例创建来源。插件没有命令目录，或者命令只在清单里以名称声明
    /// （没有对应的目录）时返回 `None`。
    fn new(instance: Arc<PluginInstance>) -> Option<Self> {
        let locations = match instance.manifest.commands.as_ref() {
            None => vec![PathBuf::from(DEFAULT_COMMANDS)],
            Some(CommandsDeclaration::Path(path)) => vec![PathBuf::from(path)],
            Some(CommandsDeclaration::Paths(paths)) => paths.iter().map(PathBuf::from).collect(),
            // 只在清单里声明的命令目前只出现在组件清单里，不注册为斜杠命令。
            Some(CommandsDeclaration::Entries(_)) => Vec::new(),
        };
        let roots: Vec<PathBuf> = locations
            .into_iter()
            .map(|location| instance.root.join(location))
            .filter(|root| root.exists())
            .collect();
        (!roots.is_empty()).then_some(Self { instance, roots })
    }

    fn scan(&self) -> Vec<codeagent_extension_assets::LoadedCommand> {
        let mut commands = Vec::new();
        for root in &self.roots {
            for command in scan_commands(root, DEFAULT_MAX_FILE_BYTES) {
                if commands
                    .iter()
                    .any(|known: &codeagent_extension_assets::LoadedCommand| {
                        known.name == command.name
                    })
                {
                    continue;
                }
                commands.push(command);
            }
        }
        commands
    }

    fn summary(&self, command: &codeagent_extension_assets::LoadedCommand) -> CommandSummary {
        CommandSummary {
            name: qualified(&self.instance.manifest.name, &command.name),
            description: command.description.clone(),
            scope: extension_scope(self.instance.scope),
            path: command.path.clone(),
            fields: command.fields.clone(),
        }
    }
}

impl CommandProvider for PluginCommandProvider {
    fn list(&self) -> Result<Vec<CommandSummary>, ExtensionError> {
        Ok(self
            .scan()
            .iter()
            .map(|command| self.summary(command))
            .collect())
    }

    fn get(&self, name: &str) -> Result<CommandDefinition, ExtensionError> {
        let bare = unqualified(&self.instance.manifest.name, name)?;
        self.scan()
            .into_iter()
            .find(|command| command.name == bare)
            .map(|command| CommandDefinition {
                summary: self.summary(&command),
                content: command.content,
                directory: command.directory,
            })
            .ok_or_else(|| ExtensionError::NotFound(name.to_owned()))
    }

    fn list_at(&self, directory: Option<&Path>) -> Result<Vec<CommandSummary>, ExtensionError> {
        if self.instance.applies_to(directory) {
            self.list()
        } else {
            Ok(Vec::new())
        }
    }

    fn get_at(
        &self,
        name: &str,
        directory: Option<&Path>,
    ) -> Result<CommandDefinition, ExtensionError> {
        if self.instance.applies_to(directory) {
            self.get(name)
        } else {
            Err(ExtensionError::NotFound(name.to_owned()))
        }
    }

    fn scope(&self) -> ExtensionScope {
        extension_scope(self.instance.scope)
    }
}

/// 一个启用的插件提供的子代理。
pub struct PluginAgentProvider {
    /// 插件的名称，是它提供的子代理的命名空间。
    plugin: String,
    locations: Vec<PathBuf>,
}

impl PluginAgentProvider {
    /// 为一个实例创建来源；插件没有子代理文件时返回 `None`。
    fn new(instance: &PluginInstance) -> Option<Self> {
        let locations: Vec<PathBuf> = declared(instance.manifest.agents.as_ref(), DEFAULT_AGENTS)
            .into_iter()
            .map(|location| instance.root.join(location))
            .filter(|location| location.exists())
            .collect();
        (!locations.is_empty()).then_some(Self {
            plugin: instance.manifest.name.clone(),
            locations,
        })
    }

    fn files(&self) -> Vec<PathBuf> {
        let mut files = Vec::new();
        for location in &self.locations {
            if location.is_file() {
                files.push(location.clone());
                continue;
            }
            let Ok(entries) = std::fs::read_dir(location) else {
                continue;
            };
            let mut found: Vec<PathBuf> = entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| {
                    // 用符号链接自身的类型判断，不跟随它去读取目录之外的内容。
                    path.symlink_metadata()
                        .is_ok_and(|meta| meta.file_type().is_file())
                        && path.extension().is_some_and(|extension| extension == "md")
                })
                .collect();
            found.sort();
            files.extend(found);
        }
        files
    }

    fn scan(&self) -> Vec<AgentDefinition> {
        let mut agents: Vec<AgentDefinition> = Vec::new();
        for file in self.files() {
            let Ok(frontmatter) = read_frontmatter_file(&file, DEFAULT_MAX_FILE_BYTES) else {
                continue;
            };
            let label = file
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("unnamed");
            match parse_agent_definition(
                &frontmatter,
                AgentSource::Plugin,
                &display_path(&file),
                label,
            ) {
                Ok(Some(mut definition)) => {
                    // 注册到插件的命名空间里：`插件名:名称`。
                    definition.name = qualified(&self.plugin, &definition.name);
                    // 同一个插件里有多份文件声明了同一个名称时，先扫描到的生效。
                    if agents.iter().any(|known| known.name == definition.name) {
                        tracing::warn!(
                            agent = %definition.name,
                            "subagent definition in a plugin skipped because an earlier file declares the same name"
                        );
                    } else {
                        agents.push(definition);
                    }
                }
                // 没有声明名称的 Markdown 不是子代理定义。
                Ok(None) => {}
                Err(error) => tracing::warn!(
                    reason = %error,
                    "subagent definition in a plugin skipped"
                ),
            }
        }
        agents
    }
}

impl AgentProvider for PluginAgentProvider {
    fn list(&self) -> Result<Vec<AgentDefinition>, AgentCatalogError> {
        Ok(self.scan())
    }

    fn get(&self, name: &str) -> Result<AgentDefinition, AgentCatalogError> {
        self.scan()
            .into_iter()
            .find(|agent| agent.name == name)
            .ok_or_else(|| AgentCatalogError::NotFound(name.to_owned()))
    }

    fn source(&self) -> AgentSource {
        AgentSource::Plugin
    }
}

/// 一次登记留下的全部来源句柄。句柄被丢弃时，对应的来源随之注销。
#[derive(Default)]
pub struct Registrations {
    skills: Vec<SkillProviderRegistration>,
    commands: Vec<CommandProviderRegistration>,
    agents: Vec<AgentProviderRegistration>,
}

/// 接受插件来源的三个目录，以及接收插件携带的 MCP 服务器的 MCP 客户端。
/// 某一项没有挂载时，相应的组件不提供。
#[derive(Default)]
pub struct ComponentCatalogs {
    /// 技能目录。
    pub skills: Option<Arc<SkillCatalogService>>,
    /// 命令目录。
    pub commands: Option<Arc<CommandCatalogService>>,
    /// 子代理目录。
    pub agents: Option<Arc<SubagentCatalogService>>,
    /// MCP 客户端。插件携带的 MCP 服务器登记到这里。
    pub mcp: Option<Arc<mcp_contracts::McpService>>,
}

impl ComponentCatalogs {
    /// 为每个实例登记它能提供的来源。`working_dir` 是服务的工作目录，用来决定
    /// 项目级和项目本地的实例是否提供子代理。
    pub fn register(&self, instances: &[Arc<PluginInstance>], working_dir: &Path) -> Registrations {
        let mut registrations = Registrations::default();
        for instance in instances {
            if let (Some(catalog), Some(provider)) =
                (&self.skills, PluginSkillProvider::new(instance.clone()))
            {
                registrations
                    .skills
                    .push(catalog.register_provider(Arc::new(provider)));
            }
            if let (Some(catalog), Some(provider)) =
                (&self.commands, PluginCommandProvider::new(instance.clone()))
            {
                registrations
                    .commands
                    .push(catalog.register_provider(Arc::new(provider)));
            }
            let provides_here = instance
                .project
                .as_deref()
                .is_none_or(|project| crate::config::same_path(project, working_dir));
            if let (Some(catalog), true, Some(provider)) = (
                &self.agents,
                provides_here,
                PluginAgentProvider::new(instance),
            ) {
                registrations
                    .agents
                    .push(catalog.register_provider(Arc::new(provider)));
            }
        }
        registrations
    }
}
