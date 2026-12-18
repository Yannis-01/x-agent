//! 小模型调用的思考控制：一段直出的短文本（标题、改写提示词）不该把输出预算花在推理上。
//!
//! 控制经 `RequestOverrides` 的调用作用域传入，只覆盖这一次调用，不改变会话里其他模型调用的
//! 思考设置。按 [`ThinkingControl::ALL`] 的顺序降级：模型不能关闭思考时网关在生成之前就以
//! `Validation` 拒绝，这时换下一种；仍被拒绝则不做控制、沿用模型默认。被拒绝的请求不占用
//! 输出预算与调用时限。

use model_access_contracts::inference::ThinkingConfig;
use model_providers_contracts::model_defaults::RequestOverrides;

/// 一次小模型调用的思考控制，按降级顺序排列。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ThinkingControl {
    /// 关闭思考：模型支持时最省输出预算。
    Disabled,
    /// 不能关闭思考的模型改用最低推理强度。
    LowEffort,
    /// 前两种都被拒绝时不做控制，沿用模型默认。
    Default,
}

impl ThinkingControl {
    /// 尝试顺序。
    pub(crate) const ALL: [Self; 3_usize] = [Self::Disabled, Self::LowEffort, Self::Default];

    /// 这次调用的覆盖值。
    pub(crate) fn overrides(self) -> RequestOverrides {
        match self {
            Self::Disabled => RequestOverrides {
                thinking: Some(ThinkingConfig::Disabled),
                ..RequestOverrides::default()
            },
            Self::LowEffort => RequestOverrides {
                reasoning_effort: Some("low".to_owned()),
                ..RequestOverrides::default()
            },
            Self::Default => RequestOverrides::default(),
        }
    }

    /// 日志里使用的名字。
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::LowEffort => "low_effort",
            Self::Default => "default",
        }
    }
}
