//! 会话列表的过滤条件：把 [`ListSessionsParams`] 解析成一份可复用的筛选器，逐条判定会话入选。
//!
//! 条件分工：
//! - `directory` 精确匹配会话目录（`scope = Project` 而未给出目录时取当前目录）；
//! - `path` 是从该路径向下包含子目录的前缀条件；
//! - `includeWorktrees` 打开时，`directory` 所在仓库的主检出与关联工作树也算作匹配目录；
//! - `roots` 只保留没有父会话的会话；`excludeTeam` 剔除带团队归属的会话；
//! - `includeArchived`、`start`/`end`、`workspace`、`search` 沿用列表既有口径。
//!
//! 路径比较一律用规范化形式：`canonicalize` 成功取规范路径，失败（目录不存在、无权限）取原路径，
//! 与详情、跨项目恢复判定的口径一致；Windows 上按组件做 ASCII 大小写折叠。

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use context_management_contracts::WorkspaceId;
use context_management_contracts::session::session::SessionScope;
use context_management_contracts::session::session_meta::MetaValue;
use context_management_contracts::session::{ListSessionsParams, SessionError};
use context_management_contracts::transcript::TranscriptSummary;
use core_contracts::SessionId;

use super::codec::InitInfo;
use super::queries::{
    ARCHIVED_TAG, DEFAULT_TITLE, META_TAG, current_directory, meta_text, resolve_title,
};
use super::worktrees;

/// 一个富化之后、过滤与组装之前的会话。
pub(super) struct Listed {
    /// 转录摘要。
    pub(super) summary: TranscriptSummary,
    /// init 条目记录的身份；读不到或链头不是 init 条目时为 `None`。
    pub(super) init: Option<InitInfo>,
    /// 会话的全部元数据；读取失败时为空。
    pub(super) metas: HashMap<String, MetaValue>,
    /// 是否带团队归属：写过 `codeagent.team`（含其子命名空间）字段。
    pub(super) team: bool,
    /// 子代理扫描给出的父会话：只有 `withSubSession` 打开、且会话来自子代理扫描时才有值。
    pub(super) sub_session_parent: Option<SessionId>,
}

impl Listed {
    /// 会话目录：元数据里的当前目录（`cd` 的投影），没有时取 init 条目记录的目录。
    fn directory(&self) -> PathBuf {
        current_directory(self.init.as_ref(), &self.metas)
    }

    /// 元数据里的 tag。
    fn tag(&self) -> Option<&str> {
        meta_text(&self.metas, META_TAG)
    }

    /// 是否归档：带归档标签。
    fn archived(&self) -> bool {
        self.tag() == Some(ARCHIVED_TAG)
    }

    /// 标题回退链的结果。
    fn title(&self) -> String {
        resolve_title(&self.metas, self.summary.first_prompt.as_deref())
    }

    /// 是否没有标题：标题回退链落到 [`DEFAULT_TITLE`]，即既没有用户自定义标题、也没有 AI 标题、
    /// 也没有首条 prompt。这类会话等同于空会话，不进入列表，也不占分页名额。
    fn is_untitled(&self) -> bool {
        self.title() == DEFAULT_TITLE
    }

    /// 父会话：init 条目记录的关系优先，子代理扫描给出的父会话兜底。
    fn parent_id(&self) -> Option<&SessionId> {
        self.init
            .as_ref()
            .and_then(|init| init.parent_session_id.as_ref())
            .or(self.sub_session_parent.as_ref())
    }

    /// init 条目记录的工作区。
    fn workspace_id(&self) -> Option<&WorkspaceId> {
        self.init
            .as_ref()
            .and_then(|init| init.workspace_id.as_ref())
    }

    /// 转录的修改时刻（epoch 毫秒）。
    fn updated_at(&self) -> u64 {
        self.summary.updated_at
    }

    /// 关键词（已转小写）是否出现在标题、首条 prompt 或任一字符串元数据值里。tag 也是元数据，
    /// 经最后一项匹配。
    fn matches_search(&self, query: &str) -> bool {
        self.title().to_lowercase().contains(query)
            || self
                .summary
                .first_prompt
                .as_deref()
                .is_some_and(|prompt| prompt.to_lowercase().contains(query))
            || self.metas.values().any(|value| {
                value
                    .as_str()
                    .is_some_and(|value| value.to_lowercase().contains(query))
            })
    }
}

/// 会话列表的一份筛选条件；[`Self::resolve`] 之后与参数没有关系，判定只读 [`Listed`]。
pub(super) struct ListFilter {
    /// 精确目录（已规范化）。
    directory: Option<PathBuf>,
    /// 目录前缀（已规范化）。
    path: Option<PathBuf>,
    /// `includeWorktrees` 展开出的其他检出目录（已规范化）。
    checkouts: Vec<PathBuf>,
    /// 只保留没有父会话的会话。
    roots_only: bool,
    /// 剔除带团队归属的会话。
    exclude_team: bool,
    /// 是否包含归档会话。
    include_archived: bool,
    /// 关键词（已转小写）。
    search: Option<String>,
    /// `updated_at` 闭区间的下界与上界。
    start: Option<u64>,
    end: Option<u64>,
    /// 工作区过滤。
    workspace_id: Option<WorkspaceId>,
}

impl ListFilter {
    /// 解析参数：目录条件取规范化路径，工作树按 `directory` 展开。
    pub(super) fn resolve(params: &ListSessionsParams) -> Result<Self, SessionError> {
        let directory = filter_directory(params)?.map(|path| canonical_or_self(&path));
        let checkouts = match (&directory, params.include_worktrees) {
            (Some(directory), Some(true)) => worktrees::checkouts_of(directory)
                .iter()
                .map(|path| canonical_or_self(path))
                .collect(),
            _ => Vec::new(),
        };
        Ok(Self {
            directory,
            path: params.path.as_ref().map(|path| canonical_or_self(path)),
            checkouts,
            roots_only: params.roots == Some(true),
            exclude_team: params.exclude_team == Some(true),
            include_archived: params.include_archived == Some(true),
            search: params.search.as_ref().map(|search| search.to_lowercase()),
            start: params.start,
            end: params.end,
            workspace_id: params.workspace_id.clone(),
        })
    }

    /// 会话是否通过全部条件。
    pub(super) fn matches(&self, listed: &Listed) -> bool {
        if listed.is_untitled() {
            return false;
        }
        if self.roots_only && listed.parent_id().is_some() {
            return false;
        }
        if self.exclude_team && listed.team {
            return false;
        }
        if !self.include_archived && listed.archived() {
            return false;
        }
        let directory = listed.directory();
        if !self.directory_matches(&directory) {
            return false;
        }
        if let Some(path) = &self.path
            && !is_under(&directory, path)
        {
            return false;
        }
        if let Some(start) = self.start
            && listed.updated_at() < start
        {
            return false;
        }
        if let Some(end) = self.end
            && listed.updated_at() > end
        {
            return false;
        }
        if let Some(workspace_id) = &self.workspace_id
            && listed.workspace_id() != Some(workspace_id)
        {
            return false;
        }
        if let Some(search) = &self.search
            && !listed.matches_search(search)
        {
            return false;
        }
        true
    }

    /// 目录过滤：没有目录条件时全部通过；有条件时要求等于它或（打开 `includeWorktrees` 时）等于
    /// 它的某个检出目录。
    fn directory_matches(&self, directory: &Path) -> bool {
        let Some(filter) = &self.directory else {
            return true;
        };
        same_directory(directory, filter)
            || self
                .checkouts
                .iter()
                .any(|checkout| same_directory(directory, checkout))
    }
}

/// 目录过滤条件：`scope = All` 时不过滤；`scope = Project` 而未给出目录时取当前目录。
fn filter_directory(params: &ListSessionsParams) -> Result<Option<PathBuf>, SessionError> {
    match params.scope {
        Some(SessionScope::All) => Ok(None),
        Some(SessionScope::Project) if params.directory.is_none() => {
            std::env::current_dir().map(Some).map_err(|error| {
                SessionError::Internal(format!("current directory unavailable: {error}"))
            })
        }
        _ => Ok(params.directory.clone()),
    }
}

/// 路径的规范形式：规范化成功取规范路径，目录不存在或无权限时用原路径。
pub(super) fn canonical_or_self(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// 两个路径是否指向同一个目录：比较双方的规范形式，大小写、分隔符与相对写法的差异因此被抹平；
/// 只有一方能规范化（另一方不存在）时视为不同。
pub(super) fn same_directory(left: &Path, right: &Path) -> bool {
    canonical_or_self(left) == canonical_or_self(right)
}

/// `path` 是否等于 `root` 或位于它之下：双方规范化后按组件比较，Windows 上路径段大小写不敏感。
fn is_under(path: &Path, root: &Path) -> bool {
    let path = canonical_or_self(path);
    let root = canonical_or_self(root);
    let mut path_components = path.components();
    root.components().all(|root_component| {
        path_components
            .next()
            .is_some_and(|path_component| components_equal(path_component, root_component))
    })
}

/// 两个路径组件是否等价：Windows 上路径段大小写不敏感，其余平台逐字节比较。
#[cfg(windows)]
fn components_equal(left: Component<'_>, right: Component<'_>) -> bool {
    left.as_os_str()
        .to_string_lossy()
        .eq_ignore_ascii_case(&right.as_os_str().to_string_lossy())
}

/// 两个路径组件是否等价：Windows 上路径段大小写不敏感，其余平台逐字节比较。
#[cfg(not(windows))]
fn components_equal(left: Component<'_>, right: Component<'_>) -> bool {
    left == right
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session/list_filter/tests.rs"]
mod tests;
