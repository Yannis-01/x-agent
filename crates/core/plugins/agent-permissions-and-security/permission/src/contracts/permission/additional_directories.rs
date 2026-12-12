//! 额外工作目录的领域类型和管理端口。
//!
//! 额外工作目录是会话除了工作目录之外还允许读写的目录，由权限插件管理。它有两种存放方式：
//! 只对当前会话生效的目录保存在内存里；持久化的目录写入用户级配置文件。
use super::PermissionFuture;
use std::path::{Path, PathBuf};

/// 额外工作目录的来源。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AdditionalDirectorySource {
    /// 只对当前会话生效，保存在内存里，会话结束后清除。
    Session,
    /// 用户级配置文件；接口持久化添加的目录写在这里。
    UserSettings,
    /// 项目级配置文件，只能手工编辑。
    ProjectSettings,
    /// 本地级配置文件，只能手工编辑。
    LocalSettings,
    /// 其余配置来源（附加配置、启动标志等），只能手工编辑。
    OtherSettings,
}

impl AdditionalDirectorySource {
    /// 来源在接口里使用的名称。
    pub const fn name(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::UserSettings => "userSettings",
            Self::ProjectSettings => "projectSettings",
            Self::LocalSettings => "localSettings",
            Self::OtherSettings => "otherSettings",
        }
    }
}

/// 一个额外工作目录及其来源。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdditionalDirectory {
    /// 目录的绝对路径。
    pub path: PathBuf,
    /// 目录的来源。
    pub source: AdditionalDirectorySource,
}

/// 添加一个额外工作目录。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AddAdditionalDirectory {
    /// 目标会话的 ID。
    pub session_id: String,
    /// 目录的绝对路径。
    pub path: PathBuf,
    /// 为真时写入用户级配置文件，对该用户的所有会话生效；
    /// 为假时只对目标会话生效，保存在内存里。
    pub persist: bool,
    /// 读取配置时使用的工作目录；为空时使用目标会话的工作目录。
    pub directory: Option<PathBuf>,
}

/// 删除一个额外工作目录。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoveAdditionalDirectory {
    /// 目标会话的 ID。
    pub session_id: String,
    /// 目录的绝对路径。
    pub path: PathBuf,
    /// 为真时同时从用户级配置文件里移除；为假时只对目标会话移除，不改动任何文件。
    pub persist: bool,
    /// 读取配置时使用的工作目录；为空时使用目标会话的工作目录。
    pub directory: Option<PathBuf>,
}

/// 额外工作目录的查询、添加和删除。
pub trait ManageAdditionalDirectories: Send + Sync {
    /// 列出会话当前生效的额外工作目录：会话级目录在前，其后是各层配置里的目录。
    fn list_additional_directories<'a>(
        &'a self,
        session_id: &'a str,
        directory: Option<&'a Path>,
    ) -> PermissionFuture<'a, Vec<AdditionalDirectory>>;

    /// 添加一个目录，返回更新后的目录列表。
    fn add_additional_directory(
        &self,
        request: AddAdditionalDirectory,
    ) -> PermissionFuture<'_, Vec<AdditionalDirectory>>;

    /// 删除一个目录，返回更新后的目录列表。
    /// 不持久化时只对该会话移除：会话级目录直接清除，配置里的目录在该会话中不再生效，文件不变。
    /// 持久化时同时从用户级配置文件里移除；目录来自其他配置来源时返回
    /// [`PermissionError::DirectoryNotRemovable`]。
    fn remove_additional_directory(
        &self,
        request: RemoveAdditionalDirectory,
    ) -> PermissionFuture<'_, Vec<AdditionalDirectory>>;
}
