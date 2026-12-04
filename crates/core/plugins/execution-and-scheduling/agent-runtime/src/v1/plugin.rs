//! 持久 Turn 依赖的 V1 Cordis 适配器，由 `crate::v1` 的业务模块对外导出。
//! `factory` 负责激活与代次控制（导出 `AgentRuntimePlugin`），其余模块按业务职责拆分。

mod factory;

pub mod agent_loop;
pub mod application;
pub mod effects;
pub mod recovery;

pub use factory::{Activation, AgentRuntimePlugin};
