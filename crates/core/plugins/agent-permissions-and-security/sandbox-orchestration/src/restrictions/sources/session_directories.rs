//! 会话的目录范围：工作目录、额外目录和带路径的允许规则写明的目录。
use super::super::source::{RestrictionContext, RestrictionSource};
use sandbox_execution_contracts::{FileRestrictions, Restrictions};

/// 会话可以读写的目录进入可读写路径，只读的目录进入只读路径。
pub struct SessionDirectories;

impl RestrictionSource for SessionDirectories {
    fn contribute(&self, context: &RestrictionContext<'_>) -> Restrictions {
        let mut read_write = context.scope.read_write_roots.clone();
        read_write.push(context.scope.working_directory.clone());
        Restrictions {
            filesystem: FileRestrictions {
                read_write,
                read_only: context.scope.read_only_roots.clone(),
                deny_read: Vec::new(),
                deny_write: Vec::new(),
            },
            network: Default::default(),
        }
    }
}