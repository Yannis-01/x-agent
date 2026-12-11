//! 工作目录信任：确定信任范围，查询和设置信任状态，并收集项目级安全风险。
//!
//! 信任状态保存在用户主目录的全局状态文件（`.cac.json`）的
//! `projects[目录键].hasTrustDialogAccepted`。目录键是规范化后的路径：解析符号链接，回溯到
//! Git 仓库根目录，统一使用 `/` 作为分隔符。信任一个目录等于信任它的全部子目录。
//!
//! 这里的查询和设置只读写信任状态，不应用项目配置，也不加载任何服务器。

mod risks;
pub(crate) mod store;

use crate::workspace::WorkspaceError;
use core_wire::responses::workspace::{TrustRiskItem, TrustStateResponse};
use std::path::{Path, PathBuf};

/// 一个目录的信任范围：实际用于判断和存储的目录，以及它在全局状态文件中的键。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TrustScope {
    pub(crate) root: PathBuf,
    pub(crate) key: String,
}

/// 全局状态文件中记录信任的字段名。
const ACCEPTED_FIELD: &str = "hasTrustDialogAccepted";

/// 确定目录的信任范围。目录必须存在；符号链接被解析，Git 仓库内的目录回溯到仓库根目录。
pub(crate) fn scope(directory: &Path) -> Result<TrustScope, WorkspaceError> {
    if !directory.is_dir() {
        return Err(WorkspaceError::NotDirectory);
    }
    let resolved =
        std::fs::canonicalize(directory).map_err(|_| WorkspaceError::UnresolvablePath)?;
    let resolved = crate::path::without_verbatim_prefix(resolved);
    let resolved = with_drive_root(resolved);
    let root = repository_root(&resolved).unwrap_or(resolved);
    let key = config_key(&root);
    Ok(TrustScope { root, key })
}

/// 把路径转换为全局状态文件使用的键：分隔符统一为 `/`。
fn config_key(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Windows 上盘根规范化后可能只剩盘符（`D:`），补回根分隔符，避免成为相对当前目录的路径。
fn with_drive_root(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        let mut components = path.components();
        if let Some(Component::Prefix(prefix)) = components.next()
            && matches!(prefix.kind(), Prefix::Disk(_))
            && components.next().is_none()
        {
            return PathBuf::from(format!("{}\\", prefix.as_os_str().to_string_lossy()));
        }
    }
    path
}

/// 沿父目录链查找 Git 仓库根目录：`.git` 是目录，或是以 `gitdir:` 开头的文件（worktree）。
fn repository_root(directory: &Path) -> Option<PathBuf> {
    directory
        .ancestors()
        .find(|ancestor| {
            let marker = ancestor.join(".git");
            match std::fs::metadata(&marker) {
                Ok(metadata) if metadata.is_dir() => true,
                Ok(_) => std::fs::read(&marker)
                    .map(|bytes| bytes.starts_with(b"gitdir:"))
                    .unwrap_or(false),
                Err(_) => false,
            }
        })
        .map(Path::to_path_buf)
}

impl super::workspace::WorkspaceState {
    /// 查询目录的信任状态；需要风险清单时收集项目级安全风险。
    pub(crate) async fn trust(
        &self,
        directory: &Path,
        with_risks: bool,
    ) -> Result<TrustStateResponse, WorkspaceError> {
        self.check()?;
        let scope = scope(directory)?;
        let trusted = self
            .trust_store
            .is_trusted(&scope)
            .await
            .map_err(|_| WorkspaceError::Unavailable)?;
        let root = scope.root.clone();
        let risks = if with_risks {
            tokio::task::spawn_blocking(move || risks::collect(&root))
                .await
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        Ok(state(trusted, &scope.key, risks))
    }

    /// 设置目录的信任状态并返回最终状态；不收集风险，也不触发其他模块。
    pub(crate) async fn set_trust(
        &self,
        directory: &Path,
        trusted: bool,
    ) -> Result<TrustStateResponse, WorkspaceError> {
        self.check()?;
        let scope = scope(directory)?;
        let store = &self.trust_store;
        let accepted = scope.key.clone();
        // 写入前先确认当前状态，已经是目标状态时不写磁盘。
        let already = store
            .is_trusted(&scope)
            .await
            .map_err(|_| WorkspaceError::Unavailable)?;
        if already != trusted
            && store
                .update(move |projects| set_accepted(projects, &accepted, trusted))
                .await
                .is_err()
        {
            return Err(WorkspaceError::Unavailable);
        }
        // 并发的写入可能改变结果，以重新读取的状态为准。
        let final_state = store
            .is_trusted(&scope)
            .await
            .map_err(|_| WorkspaceError::Unavailable)?;
        Ok(state(final_state, &scope.key, Vec::new()))
    }

    /// 判断目录是否已信任，供其他模块在需要时查询。
    pub(crate) async fn is_trusted(&self, directory: &Path) -> Result<bool, WorkspaceError> {
        self.check()?;
        self.trust_store
            .is_trusted(&scope(directory)?)
            .await
            .map_err(|_| WorkspaceError::Unavailable)
    }
}

/// 在 `projects` 下写入一个目录的信任标记，返回文档是否有变化。
fn set_accepted(projects: &mut serde_json::Value, key: &str, accepted: bool) -> bool {
    let Some(projects) = projects.as_object_mut() else {
        return false;
    };
    let entry = projects
        .entry(key)
        .or_insert_with(|| serde_json::Value::Object(Default::default()));
    let Some(entry) = entry.as_object_mut() else {
        return false;
    };
    let next = serde_json::Value::Bool(accepted);
    if entry.get(ACCEPTED_FIELD) == Some(&next) {
        return false;
    }
    entry.insert(ACCEPTED_FIELD.to_owned(), next);
    true
}

fn state(trusted: bool, directory: &str, risks: Vec<TrustRiskItem>) -> TrustStateResponse {
    TrustStateResponse {
        trusted,
        directory: directory.to_owned(),
        risks,
    }
}

#[cfg(test)]
#[path = "../../tests/unit/trust/mod.rs"]
mod tests;
