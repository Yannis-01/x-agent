//! 会话文件差异。会话决定工作目录，Git 只接收一次查询的目录快照。
//! 历史消息由 file-backup 独立比较，不能用当前 Git 状态代替消息快照。
use core_wire::requests::session::{SessionDiffPath, SessionWorkingTreeDiffPath};
use std::{io, path::PathBuf, sync::Arc};

use agent_plugin_http::{ApiError, ApiErrorCode, HttpRegistrar, Json, Method, Path, Query};
use axum::http::StatusCode;
use context_management_contracts::session::{
    SessionError,
    service::{SessionService, SessionWorktreeService},
};
use cordis_plugin_sdk::{Context, PluginRunContext, ServiceLookupError, ServiceRef};
use core_contracts::SessionId;
use core_wire::{
    requests::session::{SessionDiffQuery, SessionWorkingTreeDiffQuery},
    responses::session::{
        SessionChangedFileStatus as Status, SnapshotFileDiff, SnapshotFileDiffArray,
        WorkingTreeDiffResponse, WorkingTreeDiffResponseFilesItem as TreeFile,
        WorkingTreeDiffResponseFilesItemHunksItem as TreeHunk, WorkingTreeDiffResponseStats,
    },
};
use git_contracts::{
    GitDiffFormat, GitDiffRequest, GitDiffResult, GitError, GitFileDiff, GitFileStatus,
    GitProvider, GitService,
};

use super::file_backup::{file_error, history_diff, parse_session_id};
use crate::codeagent::file_backup::{FileBackup, MessageDiffFile};

pub(super) fn register(
    ctx: &PluginRunContext,
    http: &HttpRegistrar,
    backup: Arc<FileBackup>,
    sessions: ServiceRef<SessionService>,
    git: Option<ServiceRef<GitService>>,
) -> io::Result<()> {
    let routes = Arc::new(DiffRoutes {
        root: ctx.context().root(),
        backup,
        sessions,
        git,
    });
    for prefix in ["/api/v1", "/api/v2"] {
        let route = format!("{prefix}/session/{{sessionID}}/diff");
        let routes = routes.clone();
        http.register(
            ctx,
            Method::GET,
            &route,
            move |Path(SessionDiffPath { session_id: id }): Path<SessionDiffPath>,
                  Query(query): Query<SessionDiffQuery>| {
                let routes = routes.clone();
                async move { routes.diff(parse_session_id(&id)?, query).await.map(Json) }
            },
        )?;
    }
    http.register(
        ctx,
        Method::GET,
        "/api/v2/session/{sessionID}/working-tree-diff",
        move |Path(SessionWorkingTreeDiffPath { session_id: id }): Path<
            SessionWorkingTreeDiffPath,
        >,
              Query(query): Query<SessionWorkingTreeDiffQuery>| {
            let routes = routes.clone();
            async move {
                let target = routes
                    .target(parse_session_id(&id)?, query.directory)
                    .await?;
                let diff = routes
                    .git_diff(target, GitDiffFormat::Hunks)
                    .await
                    .map_err(git_error)?;
                Ok::<_, ApiError>(Json(working_tree(diff)))
            }
        },
    )?;
    Ok(())
}

struct DiffTarget {
    cwd: PathBuf,
    /// 已登记活动工作树的规范根目录，供仓库发现后再次校验。
    active_root: Option<PathBuf>,
    /// 目标会话是否存在：不存在的会话回退目录级 diff，没有会话文件历史。
    session_present: bool,
}

struct DiffRoutes {
    root: Context,
    backup: Arc<FileBackup>,
    sessions: ServiceRef<SessionService>,
    git: Option<ServiceRef<GitService>>,
}

impl DiffRoutes {
    /// 已存在会话的目标由自身绑定工作区与工作目录决定；不存在的会话回退到查询
    /// `directory` 或进程当前目录，不打开也不创建会话。
    async fn target(
        &self,
        id: SessionId,
        directory: Option<String>,
    ) -> Result<DiffTarget, ApiError> {
        let session_id = id.clone();
        let bound = self
            .sessions
            .call_async(move |sessions, _| async move {
                if !sessions.api.session_exists(&id).await? {
                    return Ok(None);
                }
                // 仅使用会话自身的持久化绑定恢复，绝不把查询目录传给 open_session。
                sessions.api.open_session(&id, None, None).await?;
                sessions.api.get_workspace(&id).map(Some)
            })
            .await
            .map_err(|_| unavailable())?
            .map_err(|err| match err {
                SessionError::NotFound => {
                    ApiError::not_found("session.not_found", "session not found")
                }
                _ => ApiError::internal("session workspace unavailable"),
            })?;
        let Some(bound) = bound else {
            return fallback_target(directory).await;
        };
        let cwd = bound
            .cwd
            .ok_or_else(|| invalid("session has no working directory"))?;
        // Worktree 在 file-backup 之后挂载。恢复通知是异步的，不能在过渡期间读取主仓。
        let active = match self.root.get::<SessionWorktreeService>() {
            Ok(service) => service
                .call_async(move |worktrees, _| async move {
                    worktrees.api.active_worktree(&session_id).await
                })
                .await
                .map_err(|_| unavailable())?
                .map_err(|_| unavailable())?,
            Err(ServiceLookupError::Missing { .. }) => None,
            Err(_) => return Err(unavailable()),
        };
        let active_root = if let Some(tree) = active {
            let root = canonical(tree.worktree_path).await?;
            if !canonical(cwd.clone()).await?.starts_with(&root) {
                return Err(unavailable());
            }
            Some(root)
        } else {
            None
        };
        Ok(DiffTarget {
            cwd,
            active_root,
            session_present: true,
        })
    }

    async fn git_diff(
        &self,
        target: DiffTarget,
        format: GitDiffFormat,
    ) -> Result<GitDiffResult, GitError> {
        let git = self.git.as_ref().ok_or(GitError::GitUnavailable)?;
        let DiffTarget {
            cwd, active_root, ..
        } = target;
        let result = git
            .call_async(move |service, _| async move {
                service
                    .get_working_tree_diff(GitDiffRequest {
                        cwd,
                        format,
                        context_lines: 3,
                    })
                    .await
            })
            .await
            .map_err(|_| GitError::Retired)??;
        if let Some(root) = active_root
            && canonical(result.current_root.clone()).await.ok().as_ref() != Some(&root)
        {
            // 链接工作树的 .git 丢失时，Git 可能向上找到主仓库。
            return Err(GitError::UnsafePath("unexpected worktree root".into()));
        }
        Ok(result)
    }

    async fn diff(
        &self,
        id: SessionId,
        query: SessionDiffQuery,
    ) -> Result<SnapshotFileDiffArray, ApiError> {
        let patch = query.format.is_some();
        if query
            .message_id
            .as_deref()
            .is_some_and(|m| m.trim().is_empty())
        {
            return Err(invalid("messageID must not be empty"));
        }
        let target = self.target(id.clone(), query.directory).await?;
        let session_present = target.session_present;
        let backup = self.backup.clone();
        if let Some(message_id) = query.message_id {
            let result = tokio::task::spawn_blocking(move || {
                backup
                    .message_diff(&id, &message_id, patch, &target.cwd)
                    .map(|files| files.into_iter().map(message_file).collect())
                    .map_err(file_error)
            })
            .await
            .map_err(|_| ApiError::internal("message diff unavailable"))?;
            return match result {
                Ok(files) => Ok(files),
                Err(_) if !session_present => Ok(Vec::new()),
                Err(error) => Err(error),
            };
        }
        let active = target.active_root.is_some();
        if self.git.is_some() || active {
            let format = if patch {
                GitDiffFormat::Patch
            } else {
                GitDiffFormat::Stats
            };
            match self.git_diff(target, format).await {
                Ok(result) => return Ok(result.files.into_iter().map(snapshot_file).collect()),
                Err(GitError::NotARepository) if !active => {}
                Err(err) => return Err(git_error(err)),
            }
        }
        if !session_present {
            // 不存在的会话没有文件历史；Git 不可用或目录不是仓库时返回空差异。
            return Ok(Vec::new());
        }
        // 仅非 Git 项目和未装配 Git 的宿主兼容原始会话历史视图。空 Git diff 仍是空数组。
        tokio::task::spawn_blocking(move || history_diff(&backup, &id, patch))
            .await
            .map_err(|_| ApiError::internal("session diff unavailable"))?
    }
}

/// 未知会话的差异目标：优先使用查询 `directory`（相对路径按进程当前目录解析），
/// 缺省或空白时使用进程当前目录。
async fn fallback_target(directory: Option<String>) -> Result<DiffTarget, ApiError> {
    let directory = directory.filter(|dir| !dir.trim().is_empty());
    let cwd = match directory {
        Some(path) => {
            let path = PathBuf::from(path);
            if path.is_absolute() {
                path
            } else {
                process_cwd().await?.join(path)
            }
        }
        None => process_cwd().await?,
    };
    Ok(DiffTarget {
        cwd,
        active_root: None,
        session_present: false,
    })
}

async fn process_cwd() -> Result<PathBuf, ApiError> {
    tokio::task::spawn_blocking(std::env::current_dir)
        .await
        .map_err(|_| unavailable())?
        .map_err(|_| unavailable())
}

async fn canonical(path: PathBuf) -> Result<PathBuf, ApiError> {
    tokio::task::spawn_blocking(move || path.canonicalize())
        .await
        .map_err(|_| unavailable())?
        .map_err(|_| unavailable())
}

fn invalid(reason: &'static str) -> ApiError {
    ApiError::invalid_request("session.invalid_request", reason)
}

fn unavailable() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        ApiErrorCode::ServiceUnavailable,
        "session diff service unavailable",
    )
    .expect("503 is valid for ServiceUnavailable")
    .with_error_code("session.diff_unavailable")
}

fn git_error(err: GitError) -> ApiError {
    match err {
        GitError::NotARepository => ApiError::invalid_request(
            "session.not_git_repository",
            "session directory is outside a Git worktree",
        ),
        GitError::Retired | GitError::GitUnavailable | GitError::CommandTimeout => unavailable(),
        GitError::DiffLimitExceeded => ApiError::invalid_request(
            "session.diff_limit_exceeded",
            "working tree diff exceeds limits",
        ),
        _ => ApiError::internal("working tree diff failed"),
    }
}

fn message_file(file: MessageDiffFile) -> SnapshotFileDiff {
    let status = match file.status {
        "added" => Status::Added,
        "deleted" => Status::Deleted,
        _ => Status::Modified,
    };
    let additions = file.additions.map(f64::from);
    let deletions = file.deletions.map(f64::from);
    SnapshotFileDiff {
        file: file.path.clone(),
        path: file.path,
        status,
        patch: file.patch,
        additions,
        deletions,
        lines_added: additions,
        lines_removed: deletions,
        is_new_file: Some(file.status == "added"),
        is_untracked: Some(false),
        is_binary: Some(file.is_binary),
        is_large_file: Some(file.is_large_file),
        is_truncated: Some(file.is_truncated),
    }
}

fn git_path(path: PathBuf) -> String {
    let path = path.to_string_lossy();
    if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path.into_owned()
    }
}

fn snapshot_file(file: GitFileDiff) -> SnapshotFileDiff {
    let path = git_path(file.path);
    let status = match file.status {
        GitFileStatus::Added => Status::Added,
        GitFileStatus::Modified => Status::Modified,
        GitFileStatus::Deleted => Status::Deleted,
        GitFileStatus::Renamed => Status::Renamed,
        GitFileStatus::Untracked => Status::Untracked,
    };
    SnapshotFileDiff {
        file: path.clone(),
        path,
        status,
        patch: file.patch,
        additions: Some(file.additions as f64),
        deletions: Some(file.deletions as f64),
        lines_added: Some(file.additions as f64),
        lines_removed: Some(file.deletions as f64),
        is_new_file: Some(matches!(
            file.status,
            GitFileStatus::Added | GitFileStatus::Untracked
        )),
        is_untracked: Some(file.status == GitFileStatus::Untracked),
        is_binary: Some(file.is_binary),
        is_large_file: Some(file.is_large_file),
        is_truncated: Some(file.is_truncated),
    }
}

fn working_tree(diff: GitDiffResult) -> WorkingTreeDiffResponse {
    let files: Vec<_> = diff
        .files
        .into_iter()
        .map(|file| TreeFile {
            path: git_path(file.path),
            lines_added: file.additions as f64,
            lines_removed: file.deletions as f64,
            is_binary: file.is_binary,
            is_large_file: file.is_large_file,
            is_truncated: file.is_truncated,
            is_untracked: Some(file.status == GitFileStatus::Untracked),
            is_new_file: Some(matches!(
                file.status,
                GitFileStatus::Added | GitFileStatus::Untracked
            )),
            hunks: file
                .hunks
                .into_iter()
                .map(|hunk| TreeHunk {
                    old_start: hunk.old_start as f64,
                    old_lines: hunk.old_lines as f64,
                    new_start: hunk.new_start as f64,
                    new_lines: hunk.new_lines as f64,
                    lines: hunk.lines,
                })
                .collect(),
        })
        .collect();
    WorkingTreeDiffResponse {
        stats: WorkingTreeDiffResponseStats {
            files_count: files.len() as f64,
            lines_added: files.iter().map(|f| f.lines_added).sum(),
            lines_removed: files.iter().map(|f| f.lines_removed).sum(),
        },
        files,
    }
}
