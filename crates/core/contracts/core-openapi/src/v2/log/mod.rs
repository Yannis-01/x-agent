mod log_upload;
pub use log_upload::LOG_UPLOAD;
/// V2 契约目录收录的会话运行日志上传操作。
pub const CONTRACTS: &[&crate::Contract] = &[&LOG_UPLOAD];
