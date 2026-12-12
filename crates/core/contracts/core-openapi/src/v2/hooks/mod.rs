mod hooks_list;
pub use hooks_list::HOOKS_LIST;
/// V2 契约目录收录的Hook 配置查询操作。
pub const CONTRACTS: &[&crate::SdkContract] = &[&HOOKS_LIST];
