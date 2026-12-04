//! 模型编解码库和传输共享的有界输入及兼容类型。
mod error;
mod managed_provider;
pub mod sse;
pub mod tools;
mod wire;

pub use error::*;
pub use managed_provider::managed_model_provider;
pub use wire::*;

pub const MAX_REQUEST_BYTES: usize = 256 * 1024;
