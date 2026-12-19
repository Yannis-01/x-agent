//! 额外工作目录的管理：会话级目录保存在内存里，持久化的目录写入用户级配置文件。
use super::{
    config::{ReadPermissionSettings, ReadSessionDirectory},
    write_additional_directories::{
        SettingsAdditionalDirectoryWriter, absolute_directory, same_directory,
    },
};
use crate::contracts::permission::{
    AddAdditionalDirectory, AdditionalDirectory, AdditionalDirectorySource,
    ManageAdditionalDirectories, PermissionError, PermissionFuture, RemoveAdditionalDirectory,
};
use crate::contracts::services::permission::events::{
    WorkingDirectoriesUpdatedProperties, WorkingDirectoryEntry,
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
};

/// 会话的额外工作目录记录：只对该会话生效，保存在内存里，不写入任何文件。
#[derive(Clone, Debug, Default)]
struct SessionDirectories {
    /// 会话级目录：创建会话时带入，或通过接口不持久化添加的。
    directories: Vec<PathBuf>,
    /// 对该会话移除的配置目录：配置文件不变，但这个会话不再使用它们。
    excluded: Vec<PathBuf>,
}

/// 会话级额外工作目录：只对当前会话生效，保存在内存里，不写入任何文件。
#[derive(Debug, Default)]
pub struct SessionAdditionalDirectories {
    sessions: RwLock<HashMap<String, SessionDirectories>>,
}

impl SessionAdditionalDirectories {
    /// 记录会话创建时带入的目录，替换该会话已有的会话级目录。
    pub fn set(&self, session_id: &str, directories: Vec<PathBuf>) {
        let directories = Self::valid(directories);
        self.lock()
            .entry(session_id.to_owned())
            .or_default()
            .directories = directories;
    }

    /// 让子会话继承父会话的记录：会话级目录和对该会话移除的配置目录。父会话没有记录时子会话也没有。
    pub fn inherit(&self, session_id: &str, parent_session_id: &str) {
        let parent = self.lock().get(parent_session_id).cloned();
        if let Some(parent) = parent {
            self.lock().insert(session_id.to_owned(), parent);
        }
    }

    /// 该会话的会话级目录。
    pub fn get(&self, session_id: &str) -> Vec<PathBuf> {
        self.lock()
            .get(session_id)
            .map(|session| session.directories.clone())
            .unwrap_or_default()
    }

    /// 把一个配置里的目录对该会话移除；已经记录过时不重复记录。
    pub fn exclude(&self, session_id: &str, path: PathBuf) {
        let mut sessions = self.lock();
        let session = sessions.entry(session_id.to_owned()).or_default();
        if !session
            .excluded
            .iter()
            .any(|saved| same_directory(saved, &path))
        {
            session.excluded.push(path);
        }
    }

    /// 配置里的目录是否已对该会话移除。
    pub fn is_excluded(&self, session_id: &str, path: &Path) -> bool {
        self.lock().get(session_id).is_some_and(|session| {
            session
                .excluded
                .iter()
                .any(|saved| same_directory(saved, path))
        })
    }

    /// 加入一个会话级目录；已经存在时不重复加入，返回是否发生了变化。
    pub fn insert(&self, session_id: &str, path: PathBuf) -> bool {
        let mut sessions = self.lock();
        let session = sessions.entry(session_id.to_owned()).or_default();
        if session
            .directories
            .iter()
            .any(|saved| same_directory(saved, &path))
        {
            return false;
        }
        session.directories.push(path);
        true
    }

    /// 移除一个会话级目录，返回该目录是否存在。
    pub fn remove(&self, session_id: &str, path: &Path) -> bool {
        let mut sessions = self.lock();
        let Some(session) = sessions.get_mut(session_id) else {
            return false;
        };
        let before = session.directories.len();
        session
            .directories
            .retain(|saved| !same_directory(saved, path));
        before != session.directories.len()
    }

    /// 会话结束后删除它的记录。
    pub fn remove_session(&self, session_id: &str) {
        self.lock().remove(session_id);
    }

    /// 只保留绝对路径的目录并去掉两端的空白。
    fn valid(directories: Vec<PathBuf>) -> Vec<PathBuf> {
        directories
            .into_iter()
            .filter_map(|path| absolute_directory(&path).ok())
            .collect()
    }

    fn lock(&self) -> std::sync::RwLockWriteGuard<'_, HashMap<String, SessionDirectories>> {
        self.sessions
            .write()
            .unwrap_or_else(|error| error.into_inner())
    }
}

/// 额外工作目录的查询、添加和删除。
pub struct AdditionalDirectories {
    /// 会话级目录。
    sessions: Arc<SessionAdditionalDirectories>,
    /// 配置读取入口；没有挂载配置模块时只有会话级目录。
    settings: Option<Arc<dyn ReadPermissionSettings>>,
    /// 会话工作目录查询入口，用来确定读取哪份配置。
    directories: Option<Arc<dyn ReadSessionDirectory>>,
    /// 用户级配置的写入入口；没有它时不能持久化。
    writer: Option<Arc<SettingsAdditionalDirectoryWriter>>,
    /// 目录变化后的通知入口；没有它时只返回结果，不发布事件。
    notifications: Option<DirectoryChangeNotification>,
    /// 会话模块查询不到工作目录时使用的目录。
    default_working_directory: Option<PathBuf>,
}
/// 目录变化后的通知回调：参数是发生变化的会话和 `working_directories.updated` 的属性。
pub type DirectoryChangeNotification =
    Arc<dyn Fn(&str, WorkingDirectoriesUpdatedProperties) + Send + Sync>;

impl AdditionalDirectories {
    /// 创建管理入口。
    pub fn new(
        sessions: Arc<SessionAdditionalDirectories>,
        settings: Option<Arc<dyn ReadPermissionSettings>>,
        directories: Option<Arc<dyn ReadSessionDirectory>>,
        writer: Option<Arc<SettingsAdditionalDirectoryWriter>>,
        default_working_directory: Option<PathBuf>,
    ) -> Self {
        Self {
            sessions,
            settings,
            directories,
            writer,
            notifications: None,
            default_working_directory,
        }
    }
    /// 目录变化后调用这个回调发布 `working_directories.updated`。
    pub fn with_notifications(mut self, notifications: DirectoryChangeNotification) -> Self {
        self.notifications = Some(notifications);
        self
    }
    /// 通知目录列表的变化：给出更新后的完整列表和这次变更是否持久化。
    fn notify(&self, session_id: &str, persist: bool, directories: &[AdditionalDirectory]) {
        let Some(notify) = &self.notifications else {
            return;
        };
        notify(
            session_id,
            WorkingDirectoriesUpdatedProperties {
                directories: directories
                    .iter()
                    .map(|directory| WorkingDirectoryEntry {
                        path: directory.path.to_string_lossy().into_owned(),
                        source: directory.source.name().to_owned(),
                    })
                    .collect(),
                persist,
            },
        )
    }

    /// 读取配置时使用的工作目录：请求指定了就用请求里的，否则用会话的工作目录。
    async fn directory(
        &self,
        session_id: &str,
        requested: Option<&Path>,
    ) -> Result<Option<PathBuf>, PermissionError> {
        if requested.is_some() {
            return Ok(requested.map(Path::to_path_buf));
        }
        match &self.directories {
            Some(reader) => reader.read_session_directory(session_id).await,
            None => Ok(None),
        }
    }

    /// 各层配置里的额外工作目录及其来源；`session_id` 为空时不按会话过滤。
    async fn configured(
        &self,
        session_id: Option<&str>,
        directory: Option<&Path>,
    ) -> Result<Vec<AdditionalDirectory>, PermissionError> {
        let mut items: Vec<AdditionalDirectory> = Vec::new();
        if let Some(settings) = &self.settings {
            let configured = settings.read_permission_settings(directory).await?;
            for layer in configured.additional_directory_layers {
                for path in layer.directories {
                    // 对该会话移除的配置目录不列出；同一个目录出现在多层配置里时只报告最先出现的一层。
                    if session_id
                        .is_some_and(|session_id| self.sessions.is_excluded(session_id, &path))
                        || items.iter().any(|item| same_directory(&item.path, &path))
                    {
                        continue;
                    }
                    items.push(AdditionalDirectory {
                        path,
                        source: layer.source,
                    });
                }
            }
        }
        Ok(items)
    }

    async fn list(
        &self,
        session_id: &str,
        directory: Option<&Path>,
    ) -> Result<Vec<AdditionalDirectory>, PermissionError> {
        let mut items: Vec<AdditionalDirectory> = self
            .sessions
            .get(session_id)
            .into_iter()
            .map(|path| AdditionalDirectory {
                path,
                source: AdditionalDirectorySource::Session,
            })
            .collect();
        for item in self.configured(Some(session_id), directory).await? {
            // 会话级目录与配置里的目录相同时只报告会话级。
            if !items
                .iter()
                .any(|known| same_directory(&known.path, &item.path))
            {
                items.push(item);
            }
        }
        Ok(items)
    }

    /// 添加前的校验：目录必须存在且是目录，并且不被会话现有的工作目录覆盖。
    async fn validate(&self, session_id: &str, path: PathBuf) -> Result<PathBuf, PermissionError> {
        match std::fs::metadata(&path) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                return Err(PermissionError::NotADirectory(
                    path.to_string_lossy().into_owned(),
                ));
            }
            Err(error) if is_not_found(&error) => {
                return Err(PermissionError::DirectoryPathNotFound(
                    path.to_string_lossy().into_owned(),
                ));
            }
            Err(error) => return Err(PermissionError::StoreFailure(error.to_string())),
        }
        let directory = self.directory(session_id, None).await?;
        // 已经生效的目录：会话工作目录和该会话当前的额外工作目录。
        let mut covering = Vec::new();
        if let Some(working) = directory
            .clone()
            .or_else(|| self.default_working_directory.clone())
        {
            covering.push(working);
        }
        covering.extend(
            self.list(session_id, directory.as_deref())
                .await?
                .into_iter()
                .map(|item| item.path),
        );
        let candidate = super::check_path_in_working_directory::normalize_path(&path);
        for working in covering {
            if candidate.starts_with(super::check_path_in_working_directory::normalize_path(
                &working,
            )) {
                return Err(PermissionError::DirectoryAlreadyInWorkingDirectory(
                    path.to_string_lossy().into_owned(),
                    working.to_string_lossy().into_owned(),
                ));
            }
        }
        Ok(path)
    }
}

/// `stat` 失败是否表示“路径不存在或不可访问”。
fn is_not_found(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::NotFound
            | std::io::ErrorKind::NotADirectory
            | std::io::ErrorKind::PermissionDenied
    )
}

impl ManageAdditionalDirectories for AdditionalDirectories {
    fn list_additional_directories<'a>(
        &'a self,
        session_id: &'a str,
        directory: Option<&'a Path>,
    ) -> PermissionFuture<'a, Vec<AdditionalDirectory>> {
        Box::pin(async move {
            let directory = self.directory(session_id, directory).await?;
            self.list(session_id, directory.as_deref()).await
        })
    }

    fn add_additional_directory(
        &self,
        request: AddAdditionalDirectory,
    ) -> PermissionFuture<'_, Vec<AdditionalDirectory>> {
        Box::pin(async move {
            let path = absolute_directory(&request.path)?;
            // 与 add-dir 命令一致：路径必须存在、是目录，且不在现有工作目录内。
            let path = self.validate(&request.session_id, path).await?;
            if request.persist {
                let writer = self.writer.as_ref().ok_or_else(|| {
                    PermissionError::StoreFailure("settings are not writable".into())
                })?;
                writer.add(request.directory.as_deref(), &path).await?;
            } else {
                self.sessions.insert(&request.session_id, path);
            }
            let directory = self
                .directory(&request.session_id, request.directory.as_deref())
                .await?;
            let directories = self.list(&request.session_id, directory.as_deref()).await?;
            self.notify(&request.session_id, request.persist, &directories);
            Ok(directories)
        })
    }

    fn remove_additional_directory(
        &self,
        request: RemoveAdditionalDirectory,
    ) -> PermissionFuture<'_, Vec<AdditionalDirectory>> {
        Box::pin(async move {
            let path = absolute_directory(&request.path)?;
            let session_id = request.session_id.as_str();
            let directory = self
                .directory(session_id, request.directory.as_deref())
                .await?;
            if !self.sessions.remove(session_id, &path) {
                // 不是会话级目录时，按它在配置里的来源和是否持久化决定结果。
                // 已经对该会话移除的配置目录仍然可以持久化删除，所以这里不按会话过滤。
                let configured = self.configured(None, directory.as_deref()).await?;
                let source = configured
                    .iter()
                    .find(|item| same_directory(&item.path, &path))
                    .map(|item| item.source);
                match source {
                    // 持久化删除：用户级配置里的目录从配置文件里移除。
                    Some(AdditionalDirectorySource::UserSettings) if request.persist => {
                        let writer = self.writer.as_ref().ok_or_else(|| {
                            PermissionError::StoreFailure("settings are not writable".into())
                        })?;
                        writer.remove(directory.as_deref(), &path).await?;
                    }
                    Some(source) if request.persist => {
                        return Err(PermissionError::DirectoryNotRemovable(
                            source.name().to_owned(),
                            path.to_string_lossy().into_owned(),
                        ));
                    }
                    // 不持久化删除：只对该会话移除，配置文件不变。
                    Some(_) => self.sessions.exclude(session_id, path),
                    None => {
                        return Err(PermissionError::DirectoryNotFound(
                            path.to_string_lossy().into_owned(),
                        ));
                    }
                }
            }
            let directories = self.list(session_id, directory.as_deref()).await?;
            self.notify(session_id, request.persist, &directories);
            Ok(directories)
        })
    }
}
