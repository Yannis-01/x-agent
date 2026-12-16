//! 根据执行插件报告的事实做出决定。
//!
//! 这里是业务插件做取舍的唯一位置，只包含已经确定的规则：没有可用的
//! 沙箱时看 `failIfUnavailable`；提权模式不可用时降级，Bash 例外，它只能
//! 在提权模式里运行，所以改在沙箱外执行；不支持的规则不设置。

use crate::settings::SandboxSettings;
use sandbox_execution_contracts::{SandboxAssessment, SandboxDecision, SandboxUnavailable};

/// 业务插件对一次进沙箱的调用给出的处理方式。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// 在沙箱里运行，并去掉无法执行的限制。
    Run(SandboxDecision),
    /// 不进沙箱，由命令工具自己执行。
    Host,
    /// 拒绝执行，并把原因告诉调用方。
    Refuse { reason: String },
}

/// 评估发现本机没有可用的沙箱。
pub fn when_unavailable(settings: &SandboxSettings, reason: &SandboxUnavailable) -> Decision {
    if settings.fail_if_unavailable {
        Decision::Refuse {
            reason: format!(
                "the command was not run: no sandbox is available on this machine ({reason}). \
                 Install the sandbox or set sandbox.failIfUnavailable to false."
            ),
        }
    } else {
        Decision::Host
    }
}

/// 评估发现这个程序需要的模式不可用。
///
/// 只有 Bash 工具会走到这里：它的解释器只能在提权模式里启动。提权模式
/// 不可用时，无论 `failIfUnavailable` 怎么设置，命令都改在沙箱外执行，
/// 因为把它交给非提权模式只会失败。
pub fn when_mode_unavailable() -> Decision {
    Decision::Host
}

/// 评估成功后的决定：总是运行，去掉所选沙箱和实际模式无法执行的限制。
///
/// 需要提权模式而它不可用时，命令改用非提权模式运行，评估结果里已经列出
/// 非提权模式做不到的限制，它们同样被去掉。
pub fn when_assessed(_settings: &SandboxSettings, assessment: &SandboxAssessment) -> Decision {
    let mut dropped = assessment.unsupported.clone();
    dropped.sort();
    dropped.dedup();
    Decision::Run(SandboxDecision { proceed: true, dropped })
}

#[cfg(test)]
#[path = "../tests/unit/decision.rs"]
mod tests;
