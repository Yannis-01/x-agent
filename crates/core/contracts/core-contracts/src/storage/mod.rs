//! 本地数据库、JSONL 和普通文件的公共契约，不依赖具体后端实现。

mod backend;
mod error;
mod types;

pub use backend::*;
pub use error::*;
pub use types::*;
