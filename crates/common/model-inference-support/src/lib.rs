//! 模型编解码库和传输共享的协议辅助逻辑及兼容类型。
mod error;
mod managed_provider;
pub mod observation;
pub mod sse;
pub mod tools;
mod wire;

pub use error::*;
pub use managed_provider::managed_model_provider;
pub use wire::*;
