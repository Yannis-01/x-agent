//! 目录枚举与匹配。遍历在阻塞线程上执行，每个条目检查一次停止信号和时限。
use super::{FindCancellation, FindError, MAX_CANDIDATES};
use ignore::{WalkBuilder, overrides::OverrideBuilder};
use std::{path::Path, time::Instant};

/// 写死跳过的目录，任意层级生效。
pub(super) const SKIP_DIRECTORIES: [&str; 5] = [".git", "node_modules", "dist", "build", ".next"];

/// 一条匹配及其排序依据。
struct Match {
    path: String,
    tier: u8,
    depth: usize,
}

/// 枚举 `root` 下的文件，返回包含关键词的相对路径，按相关度排序后截断到 `limit` 条。
pub(super) fn search(
    root: &Path,
    query: &str,
    dirs: &[String],
    limit: usize,
    deadline: Instant,
    cancelled: FindCancellation,
) -> Result<Vec<String>, FindError> {
    let mut overrides = OverrideBuilder::new(root);
    // 模板只含字面量目录名，解析不会失败。
    for directory in SKIP_DIRECTORIES {
        overrides
            .add(&format!("!**/{directory}"))
            .expect("literal directory glob");
    }
    let overrides = overrides.build().map_err(|_| FindError::WalkFailed)?;
    let walker = WalkBuilder::new(root)
        .overrides(overrides)
        // 没有 Git 仓库时同样遵守 `.gitignore`。
        .require_git(false)
        .build();

    let needle = query.to_lowercase();
    let dirs: Vec<String> = dirs.iter().filter_map(|dir| normalize_dir(dir)).collect();
    let mut matches: Vec<Match> = Vec::new();
    let mut skipped = 0;
    for (index, entry) in walker.enumerate() {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => {
                // 根目录读取失败时没有任何结果可报；其余条目的读取错误只跳过该条目。
                if index == 0 {
                    return Err(FindError::WalkFailed);
                }
                skipped += 1;
                continue;
            }
        };
        if cancelled.is_cancelled() {
            return Err(FindError::Unavailable);
        }
        if Instant::now() >= deadline {
            return Err(FindError::Timeout);
        }
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            continue;
        }
        let Some(relative) = entry
            .path()
            .strip_prefix(root)
            .ok()
            .and_then(|p| p.to_str())
        else {
            skipped += 1;
            continue;
        };
        let relative = with_forward_separators(relative);
        if !dirs.is_empty() && !dirs.iter().any(|dir| under(&relative, dir)) {
            continue;
        }
        let lowered = relative.to_lowercase();
        if !lowered.contains(&needle) {
            continue;
        }
        let name = relative
            .rsplit('/')
            .next()
            .unwrap_or(&relative)
            .to_lowercase();
        let tier = if name == needle {
            3
        } else if name.starts_with(&needle) {
            2
        } else if name.contains(&needle) {
            1
        } else {
            0
        };
        matches.push(Match {
            depth: relative.bytes().filter(|byte| *byte == b'/').count(),
            tier,
            path: relative.into_owned(),
        });
        if matches.len() >= MAX_CANDIDATES {
            break;
        }
    }
    if skipped > 0 {
        // 路径不进日志，只记录未纳入检索的条目数。
        agent_telemetry::event!(Debug, "find_files_skipped_entries");
        tracing::debug!(target: "codeagent_workspace_management", skipped, "find_files_skipped_entries");
    }

    matches.sort_by(|a, b| {
        b.tier
            .cmp(&a.tier)
            .then(a.depth.cmp(&b.depth))
            .then_with(|| a.path.cmp(&b.path))
    });
    Ok(matches
        .into_iter()
        .take(limit)
        .map(|matched| matched.path)
        .collect())
}

/// 把过滤目录统一成不带首尾分隔符的相对路径。
fn normalize_dir(dir: &str) -> Option<String> {
    let dir = with_forward_separators(dir.trim());
    let dir = dir.trim_matches('/');
    let dir = dir.strip_prefix("./").unwrap_or(dir);
    (!dir.is_empty()).then(|| dir.to_owned())
}

/// 相对路径是否位于目录 `dir` 之下；按路径段比较，`src` 不匹配 `src2`。
fn under(relative: &str, dir: &str) -> bool {
    relative
        .strip_prefix(dir)
        .is_some_and(|rest| rest.starts_with('/'))
}

#[cfg(windows)]
fn with_forward_separators(path: &str) -> std::borrow::Cow<'_, str> {
    if path.contains('\\') {
        std::borrow::Cow::Owned(path.replace('\\', "/"))
    } else {
        std::borrow::Cow::Borrowed(path)
    }
}

#[cfg(not(windows))]
fn with_forward_separators(path: &str) -> std::borrow::Cow<'_, str> {
    std::borrow::Cow::Borrowed(path)
}
