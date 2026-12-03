//! context-dtb 的数据结构与错误类型。

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DynamicTurnConfig {
    pub initial_budget: u32,
    pub additional_budget: u32,
    pub enabled: bool,
}
