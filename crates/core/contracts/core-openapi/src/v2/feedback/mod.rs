mod feedback_get_data;
pub use feedback_get_data::FEEDBACK_GET_DATA;
/// V2 契约目录收录的客户端反馈数据采集操作。
pub const CONTRACTS: &[&crate::SdkContract] = &[&FEEDBACK_GET_DATA];
