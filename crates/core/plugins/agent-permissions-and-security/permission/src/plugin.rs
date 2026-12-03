//! 权限插件的 Cordis 适配入口：插件实现和工厂。
pub mod factory;
pub mod permission_evaluate;
pub use factory::{Activation, Factory};
