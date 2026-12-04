//! Cordis 推理入口。调用身份及工作区授权由可信宿主提供。
//!
//! 契约由 `model-access-contracts` 发布；这里只保留原引用路径，保证发布方和消费方
//! 使用同一个服务类型，Cordis 按 Rust 类型而不是服务名查找服务。
//!
//! 传入工作区时须提供与主体、工作区一致的模型可见范围；已接纳的 Core Turn
//! 由调度器直接提供经核验的本轮运行时。

pub use model_access_contracts::{LlmRuntimeBinder, LlmRuntimeService};
