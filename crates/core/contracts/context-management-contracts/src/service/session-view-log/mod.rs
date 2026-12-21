//! 会话当前视图日志的只读契约：按视图顺序暴露槽位元数据并按需加载消息正文。

pub mod service;

pub use service::*;
