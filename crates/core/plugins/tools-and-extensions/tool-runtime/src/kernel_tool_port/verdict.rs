//! Permission verdict attached to the opaque runtime preparation.

/// 工具运行时在放行之前得出的权限检查结论。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PermissionVerdict {
    /// 可以执行，无需用户确认。
    Allow,
    /// 不可以执行；`reason` 是拒绝原因。
    Deny {
        /// 拒绝原因。
        reason: String,
    },
    /// 需要用户确认后才能执行；`reasons` 是需要确认的原因。
    Ask {
        /// 需要确认的原因。
        reasons: Vec<String>,
    },
    /// 本次调用暂不执行；不是权限拒绝，也不是用户审批请求。
    Deferred {
        /// 推迟执行的原因。
        reason: String,
    },
    /// 检查过程本身出错或有所需策略缺席：此时不得执行。
    Unavailable,
}
