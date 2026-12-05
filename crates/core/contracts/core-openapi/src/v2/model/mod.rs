mod model_quota;
pub use model_quota::MODEL_QUOTA;
mod models_workspace;
pub use models_workspace::MODELS_WORKSPACE;
pub const CONTRACTS: &[&crate::Contract] = &[&MODEL_QUOTA, &MODELS_WORKSPACE];
