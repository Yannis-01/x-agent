//! 会话管理契约，含上下文装配与压缩。

use std::{future::Future, pin::Pin};

pub mod compact;
pub mod service;

pub use context_management_external_contracts::{
    DecisionAction, context, pending_deps, session, transcript,
};

/// 供进程内异步接口以 trait object 形式使用的返回类型。
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
