//! 审批插件的 Cordis 适配入口：插件实现和工厂。
pub mod factory;
mod approval_feedback;
mod message_attribution;
pub mod permission_approval;
pub mod permission_explanation;
mod public_events;
pub use factory::{Activation, Factory};
