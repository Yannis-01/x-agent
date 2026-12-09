//! 文件名检索：枚举一个目录下的文件，对文件名和相对路径做大小写不敏感的单关键词子串匹配，
//! 并按相关度排序。入参与 HTTP 契约 `find.files` 一致，HTTP 层只做参数校验和错误映射。
//!
//! 检索范围是调用方给出的目录；未给出时使用登记的 Workspace 目录，再退到调用方指定的默认
//! 目录。枚举遵守 `.gitignore`、跳过隐藏文件和写死的构建产物目录，不建立索引，每次请求
//! 完整遍历后排序截断。

mod scan;

#[cfg(test)]
#[path = "../../tests/unit/find/mod.rs"]
mod tests;

use crate::{path, workspace::WorkspaceService};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

/// 未指定 `limit` 时返回的条数上限。
pub const DEFAULT_LIMIT: usize = 10;
/// `limit` 的最大值，与契约一致。
pub const MAX_LIMIT: usize = 200;
/// 单次检索的遍历时限；超时后返回 [`FindError::Timeout`]。
const SEARCH_TIMEOUT: Duration = Duration::from_secs(10);
/// 保留的匹配上限；超过后停止遍历，只对已收集的匹配排序。
const MAX_CANDIDATES: usize = 50_000;

/// 一次文件名检索的入参，字段含义与契约 `find.files` 的查询参数相同。
///
/// `directory` 必须是现存目录的绝对路径，优先于 `workspace`；两者都未给出时使用
/// `default_directory`。`query` 为空时不遍历，直接返回空结果。`dirs` 非空时只保留位于
/// 这些相对目录下的匹配。`limit` 取值 1 到 [`MAX_LIMIT`]。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FindRequest {
    /// 直接指定的检索目录。
    pub directory: Option<String>,
    /// 已登记的 Workspace 标识，解析为检索目录。
    pub workspace: Option<String>,
    /// 文件名或相对路径包含的关键词。
    pub query: String,
    /// 相对目录前缀过滤。
    pub dirs: Vec<String>,
    /// 返回条数上限。
    pub limit: usize,
    /// 未指定 `directory` 和 `workspace` 时使用的目录。
    pub default_directory: PathBuf,
}

/// 文件名检索的错误。文案是固定句子，不携带路径。
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum FindError {
    /// 检索目录不是现存目录的绝对路径。
    #[error("directory must be an existing directory")]
    NotDirectory,
    /// Workspace 标识格式不正确。
    #[error("workspace identifier is invalid")]
    InvalidId,
    /// Workspace 未登记。
    #[error("workspace not found")]
    WorkspaceNotFound,
    /// 发布服务的插件代次已经退役。
    #[error("workspace service is unavailable")]
    Unavailable,
    /// 遍历超过了时限。
    #[error("file search timed out")]
    Timeout,
    /// 检索目录无法读取。
    #[error("file search failed")]
    WalkFailed,
}

/// 遍历的停止信号。调用方不再需要结果时置位，遍历在处理下一条目时返回
/// [`FindError::Unavailable`]。
#[derive(Clone, Default)]
pub struct FindCancellation(Arc<AtomicBool>);

impl FindCancellation {
    /// 请求遍历停止；重复调用没有额外效果。
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// 与一次检索的等待绑定的停止信号：持有者被丢弃时停止遍历，例如请求断开或路由退役。
pub struct FindGuard(FindCancellation);

impl FindGuard {
    /// 创建守卫和交给检索的停止信号。
    pub fn new() -> (Self, FindCancellation) {
        let cancellation = FindCancellation::default();
        (Self(cancellation.clone()), cancellation)
    }
}

impl Drop for FindGuard {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

impl WorkspaceService {
    /// 按文件名检索文件，返回以 `/` 分隔的相对于检索目录的路径，按相关度从高到低排列，
    /// 最多 `limit` 条。
    ///
    /// 相关度依次为：文件名与关键词相同、文件名以关键词开头、文件名包含关键词、其余路径
    /// 包含关键词；同一档内路径较浅的在前。`cancelled` 置位或 [`FindGuard`] 被丢弃时，
    /// 调用返回 [`FindError::Unavailable`]。
    pub async fn find_files(
        &self,
        request: FindRequest,
        cancelled: FindCancellation,
    ) -> Result<Vec<String>, FindError> {
        if self.state().cancellation.is_cancelled() {
            return Err(FindError::Unavailable);
        }
        let root = self.resolve_directory(&request).await?;
        if request.query.is_empty() {
            return Ok(Vec::new());
        }
        let deadline = Instant::now()
            .checked_add(SEARCH_TIMEOUT)
            .ok_or(FindError::Timeout)?;
        let generation = self.state().cancellation.clone();
        tokio::select! {
            biased;
            _ = generation.cancelled() => Err(FindError::Unavailable),
            searched = tokio::task::spawn_blocking(move || {
                scan::search(&root, &request.query, &request.dirs, request.limit, deadline, cancelled)
            }) => searched.map_err(|_| FindError::Unavailable)?,
        }
    }

    /// `directory` 优先于 `workspace`，都未给出时使用默认目录；三者都必须是现存目录。
    async fn resolve_directory(&self, request: &FindRequest) -> Result<PathBuf, FindError> {
        let directory = match present(&request.directory) {
            Some(directory) => {
                let path = PathBuf::from(directory);
                // 相对路径依赖进程状态，拒绝而不是自行补全。
                return if path.is_absolute() {
                    existing(&path)
                } else {
                    Err(FindError::NotDirectory)
                };
            }
            None => match present(&request.workspace) {
                Some(workspace) => self
                    .get_workspace_path(workspace)
                    .await
                    .map_err(|error| match error {
                        crate::WorkspaceError::InvalidId => FindError::InvalidId,
                        _ => FindError::Unavailable,
                    })?
                    .ok_or(FindError::WorkspaceNotFound)?,
                None => request.default_directory.clone(),
            },
        };
        existing(&directory)
    }
}

fn present(value: &Option<String>) -> Option<&str> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn existing(path: &std::path::Path) -> Result<PathBuf, FindError> {
    path::canonical_root(path).map_err(|_| FindError::NotDirectory)
}
