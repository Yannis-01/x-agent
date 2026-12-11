mod obs_start;
pub use obs_start::OBS_START;
/// V2 契约目录收录的本地可观测性服务操作。
pub const CONTRACTS: &[&crate::SdkContract] = &[&OBS_START];
