//! 续跑的前缀复用：只复用成功结果，首个对不上就关闭前缀。
//!
//! 判定依据是"派发提示词 + 子代理选项 + 运行入参"三者一起；任何一项不同都算
//! 另一笔委托。前缀语义保证不会把后续代理错配到旧结果。

use serde_json::Value;

use crate::workflow::runs::journal::JournalEvent;

/// 一次委托的指纹。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AgentFingerprint {
    /// 派发提示词。
    pub prompt: String,
    /// 子代理选项的规范化 JSON。
    pub options_json: String,
    /// 运行入参的规范化 JSON。
    pub run_args_json: String,
}

impl AgentFingerprint {
    /// 用三个组成部分构造指纹。
    pub fn new(
        prompt: impl Into<String>,
        options_json: impl Into<String>,
        run_args_json: impl Into<String>,
    ) -> Self {
        Self {
            prompt: prompt.into(),
            options_json: options_json.into(),
            run_args_json: run_args_json.into(),
        }
    }
}

/// 一条可复用的旧结果。
#[derive(Clone, Debug, PartialEq)]
pub struct ReusableResult {
    /// 当时的委托指纹。
    pub fingerprint: AgentFingerprint,
    /// 当时的成功返回值。
    pub value: Value,
}

/// 计算可复用的前缀长度。
///
/// `previous` 只应包含成功结果；失败、跳过、取消的结果在调用前剔除。返回值为
/// 从 0 开始连续匹配的条数，后续全部真实执行。
pub fn reusable_prefix(previous: &[ReusableResult], next: &[AgentFingerprint]) -> usize {
    previous
        .iter()
        .zip(next.iter())
        .take_while(|(previous, next)| previous.fingerprint == **next)
        .count()
}

/// 从运行归档里收集可复用的成功结果，按发生顺序。
pub fn reusable_from_journal(events: &[JournalEvent]) -> Vec<ReusableResult> {
    events
        .iter()
        .filter_map(|event| match event {
            JournalEvent::AgentSucceeded {
                prompt,
                options_json,
                run_args_json,
                result,
                ..
            } => Some(ReusableResult {
                fingerprint: AgentFingerprint::new(
                    prompt.clone(),
                    options_json.clone(),
                    run_args_json.clone(),
                ),
                value: result.clone(),
            }),
            _ => None,
        })
        .collect()
}
