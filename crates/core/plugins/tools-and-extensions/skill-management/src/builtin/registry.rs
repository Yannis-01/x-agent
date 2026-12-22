//! 内置技能的登记表：启动期登记，有条件的内置技能在条件满足之后才对调用方可见。
//!
//! 登记表是进程级的，只在启动时写入。每次查询时，登记表按当前的环境判断每个
//! 有条件的内置技能是否可见，也重新询问可见性回调，并核对必需的 MCP 服务器是否
//! 已经连接。环境变量和策略要等提供它们的插件就绪之后才能读到，所以不在登记时
//! 判断，而是在查询时判断。

use super::BuiltinSkills;
use super::types::{BuiltinField, BuiltinSkill};
use codeagent_extension_assets::Policy;
use skill_command_contracts::{
    ExtensionError, ExtensionScope, SkillDefinition, SkillFields, SkillProvider, SkillState,
    SkillSummary,
};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex},
};

/// 策略 `allow_remote_sessions` 的名称。
pub const POLICY_REMOTE_SESSIONS: &str = "allow_remote_sessions";

/// 关闭定时运行的开关；设为真时不登记依赖定时的内置技能。
const DISABLE_CRON: &str = "CODEAGENT3_DISABLE_CRON";

/// 登记一个有条件的内置技能时的条件。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Condition {
    /// 定时运行没有被关闭：环境变量 `CODEAGENT3_DISABLE_CRON` 没有设为真。
    CronEnabled,
    /// 策略 [`POLICY_REMOTE_SESSIONS`] 允许使用远程会话。
    RemoteSessionsAllowed,
}

/// 读取一项策略是否允许。
pub type PolicyReader = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// 说明定时运行是否被关闭。
pub type CronReader = Arc<dyn Fn() -> bool + Send + Sync>;

/// 给出当前已连接的 MCP 服务器的名称。
pub type McpReader = Arc<dyn Fn() -> Vec<String> + Send + Sync>;

/// 登记表了解运行环境的三个途径：策略、定时运行的开关和已连接的 MCP 服务器。
/// 插件给出真实的读取方式，测试给出固定的答案。
pub struct Probes {
    /// 读取一项策略是否允许。
    pub policy: PolicyReader,
    /// 说明定时运行是否被关闭。
    pub cron_disabled: CronReader,
    /// 给出当前已连接的 MCP 服务器的名称。
    pub connected_mcp: McpReader,
}

impl Probes {
    /// 没有任何限制的环境：策略都放行，定时运行没有被关闭，没有 MCP 服务器。
    pub fn unrestricted() -> Self {
        Self {
            policy: Arc::new(policies_allow_everything),
            cron_disabled: Arc::new(|| false),
            connected_mcp: Arc::new(|| Vec::new()),
        }
    }
}

/// 没有加载到任何策略限制时的读法：没有限制时放行，未知的策略也放行。
pub fn policies_allow_everything(_policy: &str) -> bool {
    true
}

/// 提取参考文件时的错误。
#[derive(Debug, thiserror::Error)]
pub enum ExtractError {
    /// 没有这个名字的可用内置技能。
    #[error("no available built-in skill is called `{0}`")]
    NotFound(String),
    /// 参考文件的路径不是提取目录之内的相对路径。
    #[error("`{0}` is not a relative path inside the extraction directory")]
    UnsafePath(String),
    /// 提取路径的途中有一个符号链接。
    #[error("a symbolic link is in the way of `{0}`")]
    SymbolicLink(String),
    /// 提取路径的途中有一个不是目录的文件。
    #[error("`{0}` exists and is not a directory")]
    NotDirectory(String),
    /// 参考文件写入失败。
    #[error("a reference file could not be written")]
    Write(#[source] std::io::Error),
}

/// 一条登记：一个内置技能，以及它可见所要满足的条件。
struct Entry {
    skill: &'static BuiltinSkill,
    condition: Option<Condition>,
}

/// [`BuiltinSkills`] 的实现：进程级的登记表。
pub struct BuiltinRegistry {
    entries: Mutex<Vec<Entry>>,
    probes: Probes,
}

impl BuiltinRegistry {
    /// 一个空的登记表。`probes` 是登记表了解运行环境的途径。
    pub fn new(probes: Probes) -> Self {
        Self {
            entries: Mutex::new(Vec::new()),
            probes,
        }
    }

    /// 一个内置技能现在是否可用：条件满足、可见性回调允许、必需的 MCP 服务器
    /// 都已连接。
    fn is_available(&self, entry: &Entry) -> bool {
        let condition_met = entry.condition.is_none_or(|condition| match condition {
            Condition::CronEnabled => !(self.probes.cron_disabled)(),
            Condition::RemoteSessionsAllowed => (self.probes.policy)(POLICY_REMOTE_SESSIONS),
        });
        let visible = entry.skill.fields.visible.is_none_or(|visible| visible());
        let mcp_connected = entry.skill.fields.required_mcp.iter().all(|server| {
            (self.probes.connected_mcp)()
                .iter()
                .any(|connected| connected.eq_ignore_ascii_case(server))
        });
        condition_met && visible && mcp_connected
    }

    /// 当前可用的登记，按登记的顺序排列。
    fn available(&self) -> Vec<&'static BuiltinSkill> {
        let Ok(entries) = self.entries.lock() else {
            return Vec::new();
        };
        entries
            .iter()
            .filter(|entry| self.is_available(entry))
            .map(|entry| entry.skill)
            .collect()
    }
}

/// 环境变量的取值是否算作“真”：`1`、`true`、`yes`、`on`，不区分大小写，前后空白不计。
pub fn is_truthy(value: Option<std::ffi::OsString>) -> bool {
    value.is_some_and(|value| {
        let value = value.to_string_lossy().trim().to_ascii_lowercase();
        matches!(value.as_str(), "1" | "true" | "yes" | "on")
    })
}

/// 定时运行是否被环境变量 [`DISABLE_CRON`] 关闭，按本插件读取环境变量的方式读取。
pub fn cron_disabled_by_environment() -> bool {
    is_truthy(crate::env_access::ENVIRONMENT.var_os(DISABLE_CRON))
}

impl Default for BuiltinRegistry {
    /// 没有任何限制的环境里的登记表。
    fn default() -> Self {
        Self::new(Probes::unrestricted())
    }
}

impl BuiltinSkills for BuiltinRegistry {
    fn register_startup(&self, skill: &'static BuiltinSkill) {
        self.register_conditional_inner(None, skill);
    }

    fn register_conditional(&self, condition: Condition, skill: &'static BuiltinSkill) {
        self.register_conditional_inner(Some(condition), skill);
    }

    fn get_builtin_skill(&self, name: &str) -> Option<&'static BuiltinSkill> {
        self.available()
            .into_iter()
            .find(|skill| skill.matches(name))
    }

    fn list_builtins(&self) -> Vec<&'static BuiltinSkill> {
        self.available()
    }

    fn extract_reference_files(
        &self,
        name: &str,
        directory: &Path,
    ) -> Result<Vec<PathBuf>, ExtractError> {
        let skill = self
            .get_builtin_skill(name)
            .ok_or_else(|| ExtractError::NotFound(name.to_owned()))?;
        let mut written = Vec::new();
        for file in skill.fields.reference_files {
            written.push(extract_file(file, directory)?);
        }
        Ok(written)
    }
}

impl BuiltinRegistry {
    /// 登记一个内置技能；`condition` 为 `None` 时它没有条件。
    fn register_conditional_inner(
        &self,
        condition: Option<Condition>,
        skill: &'static BuiltinSkill,
    ) {
        let Ok(mut entries) = self.entries.lock() else {
            agent_telemetry::event!(Error, "built-in skill registry lock is poisoned");
            tracing::error!(
                { "error.type" = "lock_poisoned" },
                "built-in skill registry lock is poisoned"
            );
            return;
        };
        // 同一个技能只登记一次。
        if entries.iter().any(|entry| entry.skill.name == skill.name) {
            return;
        }
        entries.push(Entry { skill, condition });
    }
}

/// 把一个内置技能整理成技能目录里的概要。内置技能不对应磁盘上的位置。
fn summarise(skill: &BuiltinSkill) -> SkillSummary {
    SkillSummary {
        name: skill.name.to_owned(),
        description: skill.description.to_owned(),
        when_to_use: skill.when_to_use.map(str::to_owned),
        version: None,
        scope: ExtensionScope::Builtin,
        state: SkillState::On,
        path: String::new(),
        is_bundle: true,
        fields: fields_of(skill),
    }
}

/// 内置技能的调用策略：仅限显式调用的技能不列入给模型的清单。
fn fields_of(skill: &BuiltinSkill) -> SkillFields {
    let BuiltinField {
        explicit_invocation_only,
        ..
    } = &skill.fields;
    SkillFields {
        policy: Policy {
            argument_hint: skill.argument_hint.map(str::to_owned),
            disable_model_invocation: *explicit_invocation_only,
            user_invocable: skill.user_invocable,
            allowed_tools: skill
                .allowed_tools
                .iter()
                .map(|tool| (*tool).to_owned())
                .collect(),
            ..Policy::default()
        },
        ..SkillFields::default()
    }
}

/// 内置技能的来源：把 [`BuiltinSkills`] 登记的内容交给技能目录。
pub struct BuiltinSkillProvider {
    builtin: Arc<dyn BuiltinSkills>,
}

impl BuiltinSkillProvider {
    /// 以 `builtin` 作为内置技能的来源。
    pub fn new(builtin: Arc<dyn BuiltinSkills>) -> Self {
        Self { builtin }
    }
}

impl SkillProvider for BuiltinSkillProvider {
    fn list(&self) -> Result<Vec<SkillSummary>, ExtensionError> {
        Ok(self
            .builtin
            .list_builtins()
            .into_iter()
            .map(summarise)
            .collect())
    }

    fn get(&self, name: &str) -> Result<SkillDefinition, ExtensionError> {
        self.builtin
            .get_builtin_skill(name)
            .map(|skill| SkillDefinition {
                summary: summarise(skill),
                content: skill.body.trim().to_owned(),
                directory: PathBuf::new(),
            })
            .ok_or_else(|| ExtensionError::NotFound(name.to_owned()))
    }

    fn scope(&self) -> ExtensionScope {
        ExtensionScope::Builtin
    }
}

/// 提取一份参考文件，返回它的位置。已经存在的文件保持原样。
fn extract_file(
    file: &super::types::ReferenceFile,
    directory: &Path,
) -> Result<PathBuf, ExtractError> {
    let relative = inside_directory(file.path)?;
    let target = directory.join(relative);
    if let Some(parent) = target.parent() {
        ensure_directory(parent)?;
    }
    // 已经有的文件不动：可能是上一次提取的，也可能是用户改过的。
    match fs::symlink_metadata(&target) {
        Ok(metadata) => {
            return if metadata.file_type().is_symlink() {
                Err(ExtractError::SymbolicLink(file.path.to_owned()))
            } else {
                Ok(target)
            };
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(ExtractError::Write(error)),
    }
    // 以独占创建的方式写入：路径上此时出现的符号链接或同名文件都会让创建失败，
    // 不会被覆盖，也不会被跟随。
    let mut handle = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)
        .map_err(ExtractError::Write)?;
    handle
        .write_all(file.content.as_bytes())
        .map_err(ExtractError::Write)?;
    Ok(target)
}

/// 一个路径只有在不含盘符、根目录、`.` 和 `..` 时才是提取目录之内的路径。
fn inside_directory(path: &str) -> Result<&Path, ExtractError> {
    let relative = Path::new(path);
    let components: Vec<_> = relative.components().collect();
    let inside = !components.is_empty()
        && components
            .iter()
            .all(|component| matches!(component, Component::Normal(_)));
    inside
        .then_some(relative)
        .ok_or_else(|| ExtractError::UnsafePath(path.to_owned()))
}

/// 逐级建立目录。途中的每一级都不能是符号链接，也不能是普通文件。
fn ensure_directory(directory: &Path) -> Result<(), ExtractError> {
    let mut current = PathBuf::new();
    for component in directory.components() {
        current.push(component);
        let name = current.display().to_string();
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(ExtractError::SymbolicLink(name));
            }
            Ok(metadata) if !metadata.is_dir() => return Err(ExtractError::NotDirectory(name)),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&current).map_err(ExtractError::Write)?;
            }
            Err(error) => return Err(ExtractError::Write(error)),
        }
    }
    Ok(())
}
