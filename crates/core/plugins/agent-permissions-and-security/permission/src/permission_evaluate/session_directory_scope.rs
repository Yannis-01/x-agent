//! 按会话给出沙箱可以使用的目录范围。
//!
//! 范围由三部分组成：会话的目录（工作目录和额外目录）、允许 Write 或 Edit 的
//! 规则写明的目录、允许 Read 的规则写明的目录。没有写明目录的允许规则和所有
//! 拒绝规则都不进入沙箱：前者没有目录可以列出，后者只由权限判断负责。
use super::EvaluatePermission;
use crate::contracts::permission::{DecisionVote, PermissionError};
use crate::contracts::permission_rules::RuleSpec;
use permission_contracts::directory_scope::{
    DirectoryScopeError, QuerySessionDirectoryScope, SessionDirectoryScope,
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

/// 沙箱可写或只读的目录，来自带路径的允许规则。
#[derive(Debug, Default, PartialEq, Eq)]
pub struct RuleDirectories {
    /// 允许 Write 或 Edit 的规则写明的目录。
    pub read_write: Vec<PathBuf>,
    /// 允许 Read 的规则写明的目录。
    pub read_only: Vec<PathBuf>,
}

/// 从允许规则里取出它写明的目录。
///
/// 规则内容是一个路径，可以带通配符，例如 `Edit(/repo/src/**)`。取通配符之前
/// 的目录部分；相对路径按会话的工作目录补全。无法当作路径的规则不产生目录。
pub fn directories_from_allow_rules(
    rules: &[RuleSpec],
    working_directory: &Path,
) -> RuleDirectories {
    let mut directories = RuleDirectories::default();
    for rule in rules {
        if rule.behavior != DecisionVote::Allow
            || rule.matcher_id
                != crate::permission_rules::parse_permission_rules::FILE_PATH_MATCHER_ID
        {
            continue;
        }
        let Some(tool) = rule
            .parameters
            .get("tool")
            .and_then(serde_json::Value::as_str)
        else {
            continue;
        };
        let Some(pattern) = rule
            .parameters
            .get("pattern")
            .and_then(serde_json::Value::as_str)
        else {
            continue;
        };
        let Some(directory) = rule_directory(pattern, working_directory) else {
            continue;
        };
        match tool {
            "Write" | "Edit" => directories.read_write.push(directory),
            "Read" => directories.read_only.push(directory),
            _ => {}
        }
    }
    directories.read_write.sort();
    directories.read_write.dedup();
    directories.read_only.sort();
    directories.read_only.dedup();
    directories
}

/// 一条规则内容对应的目录。
fn rule_directory(pattern: &str, working_directory: &Path) -> Option<PathBuf> {
    // 通配符从第一个出现的任意通配字符开始；之前的静态部分决定目录。
    let static_part = pattern.split(['*', '?', '[']).next().unwrap_or("").trim();
    let has_wildcard = static_part.len() != pattern.trim().len();
    let path = Path::new(static_part);
    let directory = if path.is_absolute() {
        path.to_path_buf()
    } else {
        working_directory.join(path)
    };
    if !has_wildcard {
        return non_empty(directory);
    }
    // `src/**` 和 `src/ma*` 都指向 `src`；`*.log` 指向工作目录本身。
    if static_part.is_empty() {
        return non_empty(working_directory.to_path_buf());
    }
    let mut parent = directory;
    if !static_part.ends_with(['/', '\\']) {
        parent.pop();
    }
    non_empty(parent)
}

fn non_empty(directory: PathBuf) -> Option<PathBuf> {
    (!directory.as_os_str().is_empty()).then_some(directory)
}
impl EvaluatePermission {
    /// 会话在沙箱里的目录范围。`allow_rules` 是这个会话当前生效的规则。
    pub async fn session_directory_scope(
        &self,
        session_id: &str,
        allow_rules: &[RuleSpec],
    ) -> Result<SessionDirectoryScope, DirectoryScopeError> {
        let session = self
            .session_snapshot(session_id)
            .await
            .map_err(|error| match error {
                PermissionError::SessionNotFound => DirectoryScopeError::SessionNotFound,
                error => DirectoryScopeError::Unavailable(error.to_string()),
            })?;
        let Some(working_directory) = session.session_paths.working_directory.clone() else {
            return Err(DirectoryScopeError::SessionNotFound);
        };
        let mut read_write_roots = self
            .working_directories(&session)
            .await
            .directories()
            .to_vec();
        let from_rules = directories_from_allow_rules(allow_rules, &working_directory);
        // 只读目录如果同时可以读写，按可以读写处理。
        read_write_roots.extend(from_rules.read_write);
        read_write_roots.sort();
        read_write_roots.dedup();
        let read_only_roots = from_rules
            .read_only
            .into_iter()
            .filter(|directory| !read_write_roots.contains(directory))
            .collect();
        Ok(SessionDirectoryScope {
            working_directory,
            read_write_roots,
            read_only_roots,
        })
    }
}

/// 把权限判断的目录范围能力发布为查询服务。
pub struct DirectoryScopeQuerier {
    engine: Arc<EvaluatePermission>,
    rules: Arc<crate::permission_rules::ManagePermissionRules>,
}

impl DirectoryScopeQuerier {
    /// 用权限判断引擎和规则存储创建查询入口。
    pub fn new(
        engine: Arc<EvaluatePermission>,
        rules: Arc<crate::permission_rules::ManagePermissionRules>,
    ) -> Self {
        Self { engine, rules }
    }

    /// 这个会话当前生效的规则：进程级、工作区级和会话级三层。
    async fn allow_rules(&self, session_id: &str, workspace: Option<&str>) -> Vec<RuleSpec> {
        let mut scopes =
            vec![crate::permission_rules::evaluate_permission_rules::process_rule_scope()];
        if let Some(directory) = workspace {
            scopes.push(
                crate::permission_rules::evaluate_permission_rules::workspace_rule_scope(directory),
            );
        }
        scopes.push(crate::contracts::permission::EvaluationScope {
            subject: "*".into(),
            workspace: workspace.map(str::to_owned),
            session: session_id.to_owned(),
            run: None,
        });
        let mut rules = Vec::new();
        for scope in scopes {
            if let Ok(compiled) = self.rules.snapshot(scope).await {
                rules.extend(compiled.specs().cloned());
            }
        }
        rules
    }
}

impl QuerySessionDirectoryScope for DirectoryScopeQuerier {
    fn session_directory_scope<'a>(
        &'a self,
        session_id: &'a str,
    ) -> permission_contracts::BoxFuture<'a, Result<SessionDirectoryScope, DirectoryScopeError>>
    {
        Box::pin(async move {
            let session = self
                .engine
                .session_snapshot(session_id)
                .await
                .map_err(|error| match error {
                    PermissionError::SessionNotFound => DirectoryScopeError::SessionNotFound,
                    error => DirectoryScopeError::Unavailable(error.to_string()),
                })?;
            let workspace = session
                .session_paths
                .working_directory
                .as_deref()
                .and_then(|path| path.to_str());
            let rules = self.allow_rules(session_id, workspace).await;
            self.engine
                .session_directory_scope(session_id, &rules)
                .await
        })
    }
}

#[cfg(test)]
#[path = "../../tests/unit/permission_evaluate/session_directory_scope.rs"]
mod tests;
