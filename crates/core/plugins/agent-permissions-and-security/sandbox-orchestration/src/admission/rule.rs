//! 准入规则的接口：一条规则只回答“与我有关吗，结论是什么”。


/// 一次准入判断的输入。
#[derive(Debug, PartialEq, Eq)]
pub struct AdmissionInput<'a> {
    /// 调用是否已被取消。
    pub cancelled: bool,
    /// 这个会话的沙箱配置。
    pub settings: &'a crate::settings::SandboxSettings,
    /// 当前平台是否支持沙箱。
    pub platform_supported: bool,
    /// 要执行的命令文本。
    pub command: &'a str,
}

/// 一条准入规则给出的结论。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdmissionVerdict {
    /// 调用已取消。
    Cancelled,
    /// 不进沙箱，由命令工具自己执行。
    Host(HostReason),
    /// 本机没有可以使用的沙箱。
    Unavailable,
    /// 进入沙箱。
    Sandboxed,
}

/// 不进沙箱的原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostReason {
    /// 沙箱被关闭。
    Disabled,
    /// 命令命中了排除列表。
    ExcludedCommand,
}

/// 一条准入规则。规则按固定顺序排列，第一条给出结论的规则生效。
pub trait AdmissionRule: Send + Sync {
    /// 与这条规则有关时返回结论，否则返回 `None`，交给下一条规则。
    fn evaluate(&self, input: &AdmissionInput<'_>) -> Option<AdmissionVerdict>;
}