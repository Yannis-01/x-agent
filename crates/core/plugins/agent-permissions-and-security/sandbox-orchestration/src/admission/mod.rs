//! 准入决策：按固定顺序判断一条命令是否进沙箱。
//!
//! 命中一条规则即得出结论。增加一条准入规则只需要增加一个规则文件并把它
//! 插入列表，不需要改动流程。

mod rule;
mod rules;

pub use rule::{AdmissionInput, AdmissionVerdict};
pub use rules::Platform;
use rules::{Cancelled, Disabled, ExcludedCommand};
use std::sync::Arc;

/// 全部准入规则，按判断顺序排列。
pub struct AdmissionRules {
    rules: Vec<Arc<dyn rule::AdmissionRule>>,
}

impl Default for AdmissionRules {
    fn default() -> Self {
        Self::new()
    }
}

impl AdmissionRules {
    /// 内置的准入规则，顺序固定。
    pub fn new() -> Self {
        Self {
            rules: vec![
                Arc::new(Cancelled),
                Arc::new(Disabled),
                Arc::new(Platform),
                Arc::new(ExcludedCommand),
            ],
        }
    }

    /// 判断一条命令。所有规则都没有结论时，命令进入沙箱。
    pub fn evaluate(&self, input: &AdmissionInput<'_>) -> AdmissionVerdict {
        self.rules
            .iter()
            .find_map(|rule| rule.evaluate(input))
            .unwrap_or(AdmissionVerdict::Sandboxed)
    }
}

#[cfg(test)]
#[path = "../../tests/unit/admission/mod.rs"]
mod tests;