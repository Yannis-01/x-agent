//! 把各个来源的限制合并成统一参数里的限制。
//!
//! 合并遵守三条规则：禁止读取的路径优先于允许读取的路径；可读写路径和
//! 只读路径分别取各来源的并集；网络限制只来自一个来源。

mod source;
mod sources;

pub use source::{RestrictionContext, RestrictionSource};
use sandbox_execution_contracts::{FileRestrictions, Restrictions};
use sources::{SandboxFilesystem, SandboxNetwork, SessionDirectories};
use std::{path::Path, sync::Arc};

/// 收集所有来源的限制并合并。
pub struct RestrictionComposer {
    sources: Vec<Arc<dyn RestrictionSource>>,
}

impl Default for RestrictionComposer {
    fn default() -> Self {
        Self::new()
    }
}

impl RestrictionComposer {
    /// 内置的限制来源。
    pub fn new() -> Self {
        Self {
            sources: vec![
                Arc::new(SessionDirectories),
                Arc::new(SandboxFilesystem),
                Arc::new(SandboxNetwork),
            ],
        }
    }

    /// 合并结果。
    pub fn compose(&self, context: &RestrictionContext<'_>) -> Restrictions {
        let mut filesystem = FileRestrictions::default();
        let mut network = None;
        for source in &self.sources {
            let contributed = source.contribute(context);
            filesystem.read_write.extend(contributed.filesystem.read_write);
            filesystem.read_only.extend(contributed.filesystem.read_only);
            filesystem.deny_read.extend(contributed.filesystem.deny_read);
            filesystem.deny_write.extend(contributed.filesystem.deny_write);
            if contributed.network != sandbox_execution_contracts::NetworkRestrictions::default() {
                network = Some(contributed.network);
            }
        }
        sort_and_dedup(&mut filesystem.read_write);
        sort_and_dedup(&mut filesystem.read_only);
        sort_and_dedup(&mut filesystem.deny_read);
        sort_and_dedup(&mut filesystem.deny_write);
        // 禁止读取优先：落在禁止读取范围内的允许路径不再允许。
        filesystem.read_only.retain(|path| !is_within(path, &filesystem.deny_read));
        filesystem.read_write.retain(|path| !is_within(path, &filesystem.deny_read));
        filesystem.read_only.retain(|path| !filesystem.read_write.contains(path));
        Restrictions {
            filesystem,
            network: network.unwrap_or_default(),
        }
    }
}

fn sort_and_dedup(paths: &mut Vec<std::path::PathBuf>) {
    paths.sort();
    paths.dedup();
}

/// `path` 是否落在 `denied` 中的某个目录之内。
fn is_within(path: &Path, denied: &[std::path::PathBuf]) -> bool {
    denied.iter().any(|root| path == root || path.starts_with(root))
}

#[cfg(test)]
#[path = "../../tests/unit/restrictions/mod.rs"]
mod tests;