//! Workspace 的契约与进程内服务：身份、数据结构、错误，以及创建、查询、删除和关联维护。
//!
//! [`WorkspaceService`] 是本插件对外的标准协议。`create_workspace`、`list_workspaces` 和
//! `get_workspace` 与 HTTP 契约 `workspaces.create`、`workspaces.list`、`workspaces.get`
//! 使用相同的入参和出参类型，HTTP 接口只做协议转换。其他插件经 Cordis 取得服务后，通过
//! `call_async` 调用这些方法。

use crate::{clock, path, repository::Repository};
use context_management_contracts::{BoxFuture, SessionId};
use cordis_plugin_sdk::{GenerationCancellation, Service};
use core_wire::requests::workspace::{WorkspacesCreateBody, WorkspacesListQuery};
use core_wire::responses::workspace::{
    TrustStateResponse, Workspace, WorkspacePage, WorkspacePermissionPolicy,
};
use std::{
    fmt,
    path::{Path, PathBuf},
    str::FromStr,
    sync::Arc,
};
use tokio::sync::Mutex;

/// 未指定 `limit` 时的页大小。
const DEFAULT_LIMIT: i64 = 100;
/// `limit` 的上限。
const MAX_LIMIT: i64 = 1000;

/// Workspace 标识，格式为 `ws_<N>`；序号从 1 起只增不减，删除后不复用。
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WorkspaceId(String);

impl WorkspaceId {
    /// 标识的前缀。
    pub const PREFIX: &'static str = "ws_";

    /// 由序号构造，序号从 1 开始。
    pub fn from_sequence(sequence: u64) -> Self {
        Self(format!("{}{sequence}", Self::PREFIX))
    }

    /// 解析 `ws_<N>` 形式的标识；前缀不符、带前导零或超出序号范围时返回 `None`。
    pub fn parse(value: &str) -> Option<Self> {
        let digits = value.strip_prefix(Self::PREFIX)?;
        if digits.starts_with('0') || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        digits.parse::<u64>().ok().map(Self::from_sequence)
    }

    /// 标识的序号。
    pub fn sequence(&self) -> u64 {
        self.0[Self::PREFIX.len()..]
            .parse()
            .expect("workspace identifiers always carry a sequence")
    }

    /// 标识的文本形式。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for WorkspaceId {
    type Err = WorkspaceError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::parse(value).ok_or(WorkspaceError::InvalidId)
    }
}

impl fmt::Display for WorkspaceId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// 登记库中的一条 Workspace 记录；对外以契约类型 [`Workspace`] 返回。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WorkspaceRecord {
    pub(crate) id: WorkspaceId,
    pub(crate) root_path: PathBuf,
    pub(crate) additional_roots: Vec<String>,
    pub(crate) env: Vec<(String, String)>,
    pub(crate) permission_mode: Option<String>,
    pub(crate) created_at: String,
    pub(crate) updated_at: String,
}

/// 创建 Workspace 时随目录一起登记的属性。目录已登记时返回已有 Workspace，这些属性不覆盖
/// 已有记录。
#[derive(Clone, Default)]
struct Details {
    additional_roots: Vec<String>,
    env: Vec<(String, String)>,
    permission_mode: Option<String>,
}

impl Details {
    fn from_request(request: &WorkspacesCreateBody) -> Self {
        Self {
            additional_roots: request.additional_roots.clone().unwrap_or_default(),
            env: request
                .env
                .clone()
                .unwrap_or_default()
                .into_iter()
                .collect(),
            permission_mode: request
                .permission_policy
                .as_ref()
                .and_then(|policy| serde_json::to_value(policy.mode.clone()).ok())
                .and_then(|mode| mode.as_str().map(str::to_owned)),
        }
    }

    fn apply_to(&self, record: &mut WorkspaceRecord) {
        record.additional_roots = self.additional_roots.clone();
        record.env = self.env.clone();
        record.permission_mode = self.permission_mode.clone();
    }
}

/// Workspace 接口的错误。文案是固定句子，不携带路径。
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WorkspaceError {
    /// 给定的路径不是现存目录。
    #[error("workspace root is not an existing directory")]
    NotDirectory,
    /// 路径无法规范化。
    #[error("workspace root path could not be resolved")]
    UnresolvablePath,
    /// Workspace 标识格式不正确。
    #[error("workspace identifier is invalid")]
    InvalidId,
    /// 查询参数不合法。
    #[error("workspace query is invalid")]
    InvalidQuery,
    /// 游标不是非负整数。
    #[error("workspace cursor is invalid")]
    InvalidCursor,
    /// `limit` 超过上限。
    #[error("workspace limit is invalid")]
    LimitTooLarge,
    /// Workspace 不存在。
    #[error("workspace not found")]
    NotFound,
    /// 插件已退役，或者存储当前不可用。
    #[error("workspace service is unavailable")]
    Unavailable,
    /// 存储拒绝了本次请求。
    #[error("workspace storage rejected the request")]
    Rejected,
}

/// 对账所需的会话目录来源。插件默认用会话服务实现；装配方可以替换，例如在测试中提供
/// 固定的会话清单。
pub trait SessionDirectorySource: Send + Sync + 'static {
    /// 列出当前存在的会话及其工作目录；无法列出时返回 [`WorkspaceError::Unavailable`]。
    fn list_sessions(&self) -> BoxFuture<'_, Result<Vec<SessionDirectory>, WorkspaceError>>;
    /// 按标识判断会话是否仍然存在；无法判断时返回 [`WorkspaceError::Unavailable`]。
    fn session_exists(&self, session_id: SessionId) -> BoxFuture<'_, Result<bool, WorkspaceError>>;
}

/// 一个会话及其工作目录。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionDirectory {
    /// 会话标识。
    pub session_id: SessionId,
    /// 会话当前的工作目录。
    pub cwd: PathBuf,
}

/// Workspace 的进程内服务，也是本插件对外的标准协议。经 Cordis 取得后用 `call_async` 调用；
/// 发布它的插件代次退役后，调用返回 [`WorkspaceError::Unavailable`]。
#[derive(Clone)]
pub struct WorkspaceService {
    state: Arc<WorkspaceState>,
}

impl Service for WorkspaceService {
    const NAME: &'static str = "codeagent.workspace.management";
}

/// 信任状态的读写入口：经配置模块访问用户主目录下的全局状态文件。
#[derive(Clone)]
pub(crate) struct TrustStore {
    pub(crate) provider: configuration_and_feature_flags_contracts::services::SettingsProvider,
    pub(crate) writer: configuration_and_feature_flags_contracts::services::SettingsWriter,
}

/// 一个插件代次持有的登记库与写入串行化。
pub(crate) struct WorkspaceState {
    pub(crate) repository: Repository,
    pub(crate) trust_store: TrustStore,
    pub(crate) cancellation: GenerationCancellation,
    /// 串行化进程内的登记写入；跨进程由数据库约束和事务保证。
    write: Mutex<()>,
}

impl WorkspaceService {
    pub(crate) fn new(
        repository: Repository,
        cancellation: GenerationCancellation,
        trust_store: TrustStore,
    ) -> Self {
        Self {
            state: Arc::new(WorkspaceState {
                repository,
                trust_store,
                cancellation,
                write: Mutex::new(()),
            }),
        }
    }

    pub(crate) fn state(&self) -> &Arc<WorkspaceState> {
        &self.state
    }

    /// 对应 `workspaces.create`：登记请求中的 `cwd`，并记下随附属性。目录已登记时返回
    /// 已有的 Workspace，不覆盖它的属性。
    pub async fn create_workspace(
        &self,
        request: &WorkspacesCreateBody,
    ) -> Result<Workspace, WorkspaceError> {
        self.state.check()?;
        let root = path::canonical_root(Path::new(&request.cwd))?;
        let details = Details::from_request(request);
        let _write = self.state.write.lock().await;
        let record = self.state.ensure(&root, &details).await?;
        agent_telemetry::event!(Info, "workspace_registered");
        tracing::info!(
            target: crate::LOG_TARGET,
            workspace_id = record.id.as_str(),
            "workspace_registered"
        );
        Ok(response(&record))
    }

    /// 对应 `workspaces.list`：按标识序号升序分页，可按 `cwd` 过滤。
    pub async fn list_workspaces(
        &self,
        query: Option<&WorkspacesListQuery>,
    ) -> Result<WorkspacePage, WorkspaceError> {
        self.state.check()?;
        let limit = query.and_then(|query| query.limit).unwrap_or(DEFAULT_LIMIT);
        if limit < 1 {
            return Err(WorkspaceError::InvalidQuery);
        }
        if limit > MAX_LIMIT {
            return Err(WorkspaceError::LimitTooLarge);
        }
        let limit = usize::try_from(limit).expect("limit is a positive i64");
        let cursor = query.and_then(|query| query.cursor.as_deref());
        let cwd = query.and_then(|query| query.cwd.as_deref());
        // 游标是过滤后列表的整数偏移量；空串与缺省等价。
        let cursor = match cursor.filter(|cursor| !cursor.is_empty()) {
            None => 0,
            Some(cursor) => Self::parse_offset(cursor).ok_or(WorkspaceError::InvalidCursor)?,
        };
        let mut records = self.state.list().await?;
        if let Some(cwd) = cwd.filter(|cwd| !cwd.is_empty()) {
            // 过滤条件按与登记相同的规则规范化；无法规范化的目录没有已登记的 Workspace。
            let directory = match path::canonical_root(Path::new(cwd)) {
                Ok(root) => self.state.repository.find_by_path(&root).await?,
                Err(WorkspaceError::NotDirectory | WorkspaceError::UnresolvablePath) => None,
                Err(error) => return Err(error),
            };
            match directory {
                Some(directory) => records.retain(|record| record.id == directory.id),
                None => records.clear(),
            }
        }
        let start = cursor.min(records.len());
        let end = start.saturating_add(limit);
        let page = &records[start..end.min(records.len())];
        // 还有后续条目时才返回游标。
        let next_cursor = (end < records.len()).then(|| end.to_string());
        Ok(WorkspacePage {
            data: page.iter().map(response).collect(),
            next_cursor,
        })
    }

    /// 解析非负整数形式的游标。
    fn parse_offset(cursor: &str) -> Option<usize> {
        if cursor.is_empty() || !cursor.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        cursor.parse::<usize>().ok()
    }

    /// 对应 `workspaces.get`：按标识查询 Workspace，不存在时返回 [`WorkspaceError::NotFound`]。
    pub async fn get_workspace(&self, workspace_id: &str) -> Result<Workspace, WorkspaceError> {
        self.state.check()?;
        let id = WorkspaceId::parse(workspace_id).ok_or(WorkspaceError::InvalidId)?;
        self.state
            .repository
            .find_by_id(id.as_str())
            .await?
            .as_ref()
            .map(response)
            .ok_or(WorkspaceError::NotFound)
    }

    /// 对应 `workspaces.trust.query`：按目录查询信任状态，并返回项目级安全风险。
    pub async fn get_trust(
        &self,
        directory: impl AsRef<Path>,
    ) -> Result<TrustStateResponse, WorkspaceError> {
        self.state.trust(directory.as_ref(), true).await
    }

    /// 对应 `workspaces.trust.update`：按目录设置信任状态并返回最终状态。只写入信任状态，
    /// 不应用项目配置，也不加载任何服务器。
    pub async fn set_trust(
        &self,
        directory: impl AsRef<Path>,
        trusted: bool,
    ) -> Result<TrustStateResponse, WorkspaceError> {
        let response = self.state.set_trust(directory.as_ref(), trusted).await?;
        agent_telemetry::event!(Info, "workspace_trust_changed");
        tracing::info!(
            target: crate::LOG_TARGET,
            scope = "directory",
            trusted = response.trusted,
            "workspace_trust_changed"
        );
        Ok(response)
    }

    /// 对应 `workspaces.trust.get`：按 Workspace 标识查询其目录的信任状态和安全风险。
    pub async fn get_workspace_trust(
        &self,
        workspace_id: &str,
    ) -> Result<TrustStateResponse, WorkspaceError> {
        let directory = self.workspace_directory(workspace_id).await?;
        self.state.trust(&directory, true).await
    }

    /// 对应 `workspaces.trust.set`：按 Workspace 标识设置其目录的信任状态。
    pub async fn set_workspace_trust(
        &self,
        workspace_id: &str,
        trusted: bool,
    ) -> Result<TrustStateResponse, WorkspaceError> {
        let directory = self.workspace_directory(workspace_id).await?;
        let response = self.state.set_trust(&directory, trusted).await?;
        agent_telemetry::event!(Info, "workspace_trust_changed");
        tracing::info!(
            target: crate::LOG_TARGET,
            scope = "workspace",
            workspace_id,
            trusted = response.trusted,
            "workspace_trust_changed"
        );
        Ok(response)
    }

    /// 目录是否已信任。其他模块需要在运行时判断信任时调用这个方法。
    pub async fn is_trusted(&self, directory: impl AsRef<Path>) -> Result<bool, WorkspaceError> {
        self.state.is_trusted(directory.as_ref()).await
    }

    /// Workspace 的工作目录；Workspace 不存在时返回 [`WorkspaceError::NotFound`]。
    async fn workspace_directory(&self, workspace_id: &str) -> Result<PathBuf, WorkspaceError> {
        // 复用按标识查询：它已经包含标识校验和不存在时的错误。
        Ok(PathBuf::from(self.get_workspace(workspace_id).await?.cwd))
    }
    /// 删除 Workspace 及其全部会话关联；不删除会话，也不删除本地目录。
    pub async fn delete_workspace(&self, workspace_id: &str) -> Result<(), WorkspaceError> {
        self.state.check()?;
        let id = WorkspaceId::parse(workspace_id).ok_or(WorkspaceError::InvalidId)?;
        let _write = self.state.write.lock().await;
        let removed = self.state.repository.delete_workspace(id.as_str()).await?;
        if removed {
            agent_telemetry::event!(Info, "workspace_deleted");
            tracing::info!(
                target: crate::LOG_TARGET,
                workspace_id = id.as_str(),
                "workspace_deleted"
            );
        }
        removed.then_some(()).ok_or(WorkspaceError::NotFound)
    }

    /// 列出关联到指定 Workspace 的会话标识。Workspace 不存在时返回空列表。
    pub async fn list_sessions(
        &self,
        workspace_id: &str,
    ) -> Result<Vec<SessionId>, WorkspaceError> {
        self.state.check()?;
        let id = WorkspaceId::parse(workspace_id).ok_or(WorkspaceError::InvalidId)?;
        Ok(self
            .state
            .repository
            .list_session_associations(id.as_str())
            .await?
            .into_iter()
            .map(SessionId::from)
            .collect())
    }

    /// 按工作目录查询 Workspace。目录不存在或无法规范化时视为未登记。
    pub async fn get_workspace_by_path(
        &self,
        root_path: impl AsRef<Path>,
    ) -> Result<Option<Workspace>, WorkspaceError> {
        self.state.check()?;
        let root = match path::canonical_root(root_path.as_ref()) {
            Ok(root) => root,
            Err(WorkspaceError::NotDirectory | WorkspaceError::UnresolvablePath) => {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        Ok(self
            .state
            .repository
            .find_by_path(&root)
            .await?
            .as_ref()
            .map(response))
    }

    /// 按标识查询工作目录的绝对路径。
    pub async fn get_workspace_path(
        &self,
        workspace_id: &str,
    ) -> Result<Option<PathBuf>, WorkspaceError> {
        self.state.check()?;
        let id = WorkspaceId::parse(workspace_id).ok_or(WorkspaceError::InvalidId)?;
        Ok(self
            .state
            .repository
            .find_by_id(id.as_str())
            .await?
            .map(|record| record.root_path))
    }
}

/// 把登记记录转换为契约规定的 Workspace。
fn response(record: &WorkspaceRecord) -> Workspace {
    let directory = record.root_path.to_string_lossy().into_owned();
    Workspace {
        id: record.id.as_str().to_owned(),
        cwd: directory.clone(),
        directory,
        additional_roots: record.additional_roots.clone(),
        env: record.env.iter().cloned().collect(),
        permission_policy: record
            .permission_mode
            .as_deref()
            .and_then(|mode| {
                serde_json::from_value(serde_json::Value::String(mode.to_owned())).ok()
            })
            .map(|mode| WorkspacePermissionPolicy { mode }),
        created_at: record.created_at.clone(),
        updated_at: record.updated_at.clone(),
    }
}

impl WorkspaceState {
    /// 把会话关联到其工作目录对应的 Workspace，必要时先登记该目录。会话已关联到同一个
    /// Workspace 时不写入。
    pub(crate) async fn attach(
        &self,
        session_id: &SessionId,
        cwd: &Path,
    ) -> Result<(), WorkspaceError> {
        self.check()?;
        let root = path::canonical_root(cwd)?;
        let session_id = session_id.to_string();
        let _write = self.write.lock().await;
        if let Some(current) = self.repository.association(&session_id).await?
            && self
                .repository
                .find_by_id(&current)
                .await?
                .is_some_and(|record| record.root_path == root)
        {
            return Ok(());
        }
        let record = self.ensure(&root, &Details::default()).await?;
        self.repository
            .attach(record.id.as_str(), &session_id, &clock::now())
            .await
    }

    /// 解除会话的关联；会话没有关联时不写入。
    pub(crate) async fn detach(&self, session_id: &SessionId) -> Result<(), WorkspaceError> {
        self.check()?;
        let session_id = session_id.to_string();
        let _write = self.write.lock().await;
        if let Some(workspace_id) = self.repository.association(&session_id).await? {
            self.repository
                .detach(&workspace_id, &session_id, &clock::now())
                .await?;
        }
        Ok(())
    }

    /// 调用方持有写入锁：复用已登记的目录，否则分配下一个序号后登记。
    async fn ensure(
        &self,
        root: &Path,
        details: &Details,
    ) -> Result<WorkspaceRecord, WorkspaceError> {
        if let Some(existing) = self.repository.find_by_path(root).await? {
            return Ok(existing);
        }
        // 另一个进程可能同时占用同一个序号；冲突后重新读取序号再试。
        for _ in 0..8 {
            let sequence = self.repository.sequence().await?.saturating_add(1);
            let now = clock::now();
            let mut candidate = WorkspaceRecord {
                id: WorkspaceId::from_sequence(sequence),
                root_path: root.to_path_buf(),
                additional_roots: Vec::new(),
                env: Vec::new(),
                permission_mode: None,
                created_at: now.clone(),
                updated_at: now,
            };
            details.apply_to(&mut candidate);
            match self.repository.insert_workspace(&candidate).await {
                Ok(()) => return Ok(candidate),
                Err(WorkspaceError::Rejected) => {
                    // 同一个目录被另一个调用方抢先登记时直接复用。
                    if let Some(existing) = self.repository.find_by_path(root).await? {
                        return Ok(existing);
                    }
                }
                Err(error) => return Err(error),
            }
        }
        Err(WorkspaceError::Rejected)
    }

    /// 全部登记记录，按标识序号升序。
    async fn list(&self) -> Result<Vec<WorkspaceRecord>, WorkspaceError> {
        let mut records = self.repository.list_workspaces().await?;
        records.sort_by_key(|record| record.id.sequence());
        Ok(records)
    }

    pub(crate) fn check(&self) -> Result<(), WorkspaceError> {
        if self.cancellation.is_cancelled() {
            return Err(WorkspaceError::Unavailable);
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "../tests/unit/workspace/mod.rs"]
mod tests;
