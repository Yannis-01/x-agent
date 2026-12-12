mod log_recording;
pub use log_recording::LOG_RECORDING;
mod log_upload;
pub use log_upload::LOG_UPLOAD;
/// V2 契约目录收录的日志录制查询与上传操作。
pub const CONTRACTS: &[&crate::SdkContract] = &[&LOG_RECORDING, &LOG_UPLOAD];
