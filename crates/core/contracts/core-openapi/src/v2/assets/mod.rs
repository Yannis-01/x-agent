mod assets_from_oc_scan;
pub use assets_from_oc_scan::ASSETS_FROM_OC_SCAN;
mod assets_from_oc_migrate;
pub use assets_from_oc_migrate::ASSETS_FROM_OC_MIGRATE;
/// V2 契约目录收录的OpenCode 资产扫描与迁移操作。
pub const CONTRACTS: &[&crate::SdkContract] = &[&ASSETS_FROM_OC_SCAN, &ASSETS_FROM_OC_MIGRATE];
