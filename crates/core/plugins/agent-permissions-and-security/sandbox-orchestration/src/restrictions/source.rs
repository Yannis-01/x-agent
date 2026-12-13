//! 限制来源的接口：一个来源只回答“我贡献哪些限制”。

use permission_contracts::directory_scope::SessionDirectoryScope;
use sandbox_execution_contracts::Restrictions;

/// 整理限制时可以看到的全部信息。
#[derive(Debug, PartialEq, Eq)]
pub struct RestrictionContext<'a> {
    /// 会话在沙箱里的目录范围。
    pub scope: &'a SessionDirectoryScope,
    /// 用户配置的沙箱规则。
    pub settings: &'a crate::settings::SandboxSettings,
}

/// 一类限制的来源。增加一类来源只需要增加一个来源文件。
pub trait RestrictionSource: Send + Sync {
    /// 这个来源贡献的限制。
    fn contribute(&self, context: &RestrictionContext<'_>) -> Restrictions;
}