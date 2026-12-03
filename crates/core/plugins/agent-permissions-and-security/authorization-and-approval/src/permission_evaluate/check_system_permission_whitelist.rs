//! 系统白名单：命中时直接允许，优先于所有规则和模式。
use permission_approval_contracts::permission::SessionPaths;
use std::path::{Path, PathBuf};

/// 白名单条目的名称，用于说明允许的原因。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SystemWhitelistEntry {
    /// 会话计划文件。
    SessionPlanFile,
    /// 草稿本目录。
    Scratchpad,
    /// Agent 记忆文件。
    AgentMemory,
    /// 自动记忆文件。
    AutoMemory,
    /// 项目目录下的 `.cac/launch.json`。
    LaunchConfig,
    /// 会话记忆目录。
    SessionMemory,
    /// 项目目录下的 `.cac/` 目录。
    ProjectConfigDir,
    /// 工具结果目录。
    ToolResults,
    /// 项目临时目录。
    ProjectTemp,
    /// 配置目录下的 tasks 目录。
    TasksDir,
    /// 配置目录下的 teams 目录。
    TeamsDir,
    /// 内置 skills 目录。
    BundledSkills,
}

impl SystemWhitelistEntry {
    /// 条目的中文名称。
    pub fn label(self) -> &'static str {
        match self {
            Self::SessionPlanFile => "会话计划文件",
            Self::Scratchpad => "草稿本目录",
            Self::AgentMemory => "Agent 记忆文件",
            Self::AutoMemory => "自动记忆文件",
            Self::LaunchConfig => ".cac/launch.json",
            Self::SessionMemory => "会话记忆目录",
            Self::ProjectConfigDir => "项目 .cac 目录",
            Self::ToolResults => "工具结果目录",
            Self::ProjectTemp => "项目临时目录",
            Self::TasksDir => "tasks 目录",
            Self::TeamsDir => "teams 目录",
            Self::BundledSkills => "内置 skills 目录",
        }
    }
}

/// 判断系统白名单时需要的目录：由宿主或配置提供，暂未接入时为 None。
#[derive(Clone, Debug, Default)]
pub struct SystemWhitelistDirectories {
    /// TODO(配置目录接入)：配置根目录，用于推导 tasks 和 teams 目录。
    pub config_home: Option<PathBuf>,
    /// TODO(内置资源接入)：内置 skills 的根目录。
    pub bundled_skills: Option<PathBuf>,
    /// TODO(会话模块接入)：依赖会话信息、读写都放行的白名单路径（计划文件、草稿目录、记忆文件），由宿主按会话提供。
    pub read_write_paths: Vec<PathBuf>,
    /// TODO(会话模块接入)：依赖会话信息、只有读操作放行的白名单路径（会话记忆目录、工具结果目录、项目临时目录）。
    pub read_only_paths: Vec<PathBuf>,
}

/// 判断路径是否在目录内（含目录本身）。
fn within(directory: &Path, path: &Path) -> bool {
    let normalized = super::check_path_in_working_directory::normalize_path;
    path == directory || normalized(path).starts_with(normalized(directory))
}

fn under(base: &Path, segments: &[&str]) -> Option<PathBuf> {
    Some(base.join(segments.iter().collect::<PathBuf>()))
}

/// 系统白名单检查：读操作检查可读写和仅可读两组，写操作只检查可读写组。未命中返回 None。
pub fn check_system_permission_whitelist(
    path: &Path,
    read_only: bool,
    session: &SessionPaths,
    directories: &SystemWhitelistDirectories,
) -> Option<SystemWhitelistEntry> {
    // 可读写白名单：5 项。
    // TODO(会话模块接入)：会话计划文件、草稿目录、Agent 记忆文件、自动记忆文件这 4 项的路径
    // 依赖会话信息，由会话路径缓存提供；来源接通之前列表为空，不会命中。
    let read_write: [(SystemWhitelistEntry, Option<PathBuf>); 5] = [
        (
            SystemWhitelistEntry::SessionPlanFile,
            directories.read_write_paths.first().cloned(),
        ),
        (
            SystemWhitelistEntry::Scratchpad,
            directories.read_write_paths.get(1).cloned(),
        ),
        (
            SystemWhitelistEntry::AgentMemory,
            directories.read_write_paths.get(2).cloned(),
        ),
        (
            SystemWhitelistEntry::AutoMemory,
            directories.read_write_paths.get(3).cloned(),
        ),
        (
            SystemWhitelistEntry::LaunchConfig,
            under(
                session
                    .original_working_directory
                    .as_deref()
                    .or(session.working_directory.as_deref())?,
                &[".cac", "launch.json"],
            ),
        ),
    ];
    for (entry, candidate) in read_write {
        if candidate.is_some_and(|candidate| within(&candidate, path)) {
            return Some(entry);
        }
    }
    if !read_only {
        return None;
    }
    // 仅可读白名单：7 项。
    // TODO(会话模块接入)：会话记忆目录、工具结果目录、项目临时目录这 3 项的路径依赖会话信息。
    let read_only_entries: [(SystemWhitelistEntry, Option<PathBuf>); 7] = [
        (
            SystemWhitelistEntry::SessionMemory,
            directories.read_only_paths.first().cloned(),
        ),
        (
            SystemWhitelistEntry::ProjectConfigDir,
            under(session.working_directory.as_deref()?, &[".cac"]),
        ),
        (
            SystemWhitelistEntry::ToolResults,
            directories.read_only_paths.get(1).cloned(),
        ),
        (
            SystemWhitelistEntry::ProjectTemp,
            directories.read_only_paths.get(2).cloned(),
        ),
        (
            SystemWhitelistEntry::TasksDir,
            directories
                .config_home
                .as_deref()
                .and_then(|h| under(h, &["tasks"])),
        ),
        (
            SystemWhitelistEntry::TeamsDir,
            directories
                .config_home
                .as_deref()
                .and_then(|h| under(h, &["teams"])),
        ),
        (
            SystemWhitelistEntry::BundledSkills,
            directories.bundled_skills.clone(),
        ),
    ];
    read_only_entries
        .into_iter()
        .find_map(|(entry, candidate)| {
            candidate
                .filter(|candidate| within(candidate, path))
                .map(|_| entry)
        })
}
