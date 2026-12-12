mod web_start;
pub use web_start::WEB_START;
/// V2 契约目录收录的Web 服务启动操作。
pub const CONTRACTS: &[&crate::SdkContract] = &[&WEB_START];
