//! 沙箱配置里的文件规则：允许读取、允许写入和禁止读取的路径。
use super::super::source::{RestrictionContext, RestrictionSource};
use sandbox_execution_contracts::{FileRestrictions, Restrictions};

/// 配置里的路径原样成为限制；它们与其他来源的合并由整理器完成。
pub struct SandboxFilesystem;

impl RestrictionSource for SandboxFilesystem {
    fn contribute(&self, context: &RestrictionContext<'_>) -> Restrictions {
        let settings = context.settings;
        Restrictions {
            filesystem: FileRestrictions {
                read_write: settings.allow_write.clone(),
                read_only: settings.allow_read.clone(),
                deny_read: settings.deny_read.clone(),
                deny_write: Vec::new(),
            },
            network: Default::default(),
        }
    }
}