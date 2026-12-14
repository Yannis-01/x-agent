//! 放行之前完成的权限检查结论，以及它在工具运行时与调用方之间的交接。
//!
//! 工具运行时在交出准备结果之前完成权限检查，并以调用编号为键把结论登记到这里；
//! 调用方（AgentKernel 的工具适配层）在放行之前按同一个调用编号读取结论。
//! 这张表只在进程内传递结论，不保存业务历史，也不替代用户审批。

use std::collections::BTreeMap;
use std::sync::Mutex;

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
    /// 检查过程本身出错或有所需策略缺席：此时不得执行。
    Unavailable,
}

/// 进程内的权限结论登记表：按调用编号保存，直到调用方取走。
#[derive(Default)]
pub struct VerdictRegistry {
    verdicts: Mutex<BTreeMap<String, PermissionVerdict>>,
}

impl VerdictRegistry {
    /// Creates an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// 登记一次调用的权限结论；同一调用重复登记时保留首次结论。
    pub fn record(&self, call_id: &str, verdict: PermissionVerdict) {
        if let Ok(mut map) = self.verdicts.lock() {
            map.entry(call_id.to_owned()).or_insert(verdict);
        }
    }

    /// 取走一次调用的权限结论；取走后不再保留。
    pub fn take(&self, call_id: &str) -> Option<PermissionVerdict> {
        self.verdicts
            .lock()
            .ok()
            .and_then(|mut map| map.remove(call_id))
    }
}

/// 全进程共用的权限结论登记表。
static SHARED: VerdictRegistry = VerdictRegistry {
    verdicts: Mutex::new(BTreeMap::new()),
};

/// 全进程共用的权限结论登记表。
pub fn shared() -> &'static VerdictRegistry {
    &SHARED
}
