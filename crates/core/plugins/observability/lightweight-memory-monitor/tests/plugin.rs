//! 插件生命周期套件的入口：启用/关闭采样、边界点、退役、代次隔离与登记被拒绝。
#[path = "plugin/memory_sampling.rs"]
mod memory_sampling;
#[path = "support/mod.rs"]
mod support;
