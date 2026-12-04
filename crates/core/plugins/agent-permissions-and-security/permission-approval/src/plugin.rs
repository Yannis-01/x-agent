//! 审批插件的 Cordis 适配入口：插件实现和工厂。
pub mod factory;
pub mod permission_approval;
pub use factory::{Activation, Factory};
