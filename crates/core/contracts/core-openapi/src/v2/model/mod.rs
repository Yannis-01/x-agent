mod model_quota;
pub use model_quota::MODEL_QUOTA;
mod models_workspace;
pub use models_workspace::MODELS_WORKSPACE;
/// V2 契约目录收录的模型额度与工作区模型状态操作。
pub const CONTRACTS: &[&crate::SdkContract] = &[&MODEL_QUOTA, &MODELS_WORKSPACE];
