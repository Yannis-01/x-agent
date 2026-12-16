//! bypassPermissions 模式：规则为询问时放行；规则拒绝和内置拒绝仍然生效，并且跳过目录检查。
use super::*;
use crate::contracts::permission::*;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

/// TODO(运行环境检查)：设计稿要求 bypass 模式同时满足“非 root 进程、环境变量未禁用、配置未禁用”。
/// 非 root 判断依赖宿主提供的运行环境信息；配置项依赖配置插件的读取方法。这两处接通前按“未禁用”处理。
fn bypass_not_disabled(disabled: &AtomicBool) -> bool {
    // 环境变量开关之外，配置里的 permissions.disableBypassPermissionsMode 由插件启动时读入。
    const DISABLE: &str = "CODEAGENT_DISABLE_BYPASS_PERMISSIONS_MODE";
    let environment = &crate::env_access::ENVIRONMENT;
    environment.declared(DISABLE)
        && matches!(environment.read(DISABLE), Ok(None))
        && !disabled.load(Ordering::SeqCst)
}

/// bypassPermissions 模式。
pub struct BypassPermissionsMode {
    disabled: Arc<AtomicBool>,
}
impl BypassPermissionsMode {
    /// 使用一个可由插件启动时更新的禁用标记创建模式。
    pub fn new(disabled: Arc<AtomicBool>) -> Self {
        Self { disabled }
    }
}
impl PermissionMode for BypassPermissionsMode {
    fn descriptor(&self) -> ModeDescriptor {
        builtin_descriptor(BYPASS_PERMISSIONS_MODE_ID)
    }
    fn is_available<'a>(&'a self, _: &'a SessionSnapshot) -> PermissionFuture<'a, bool> {
        Box::pin(async move { Ok(bypass_not_disabled(&self.disabled)) })
    }
    fn confines_to_working_directories(&self) -> bool {
        // bypass 模式跳过目录检查：规则层没有拒绝的操作不再因为路径在允许目录之外而被改写结果。
        false
    }
    fn evaluate_permission_mode<'a>(
        &'a self,
        eval: &'a Evaluation,
    ) -> PermissionFuture<'a, VoteWithReason> {
        Box::pin(async move {
            Ok(match eval.rule_outcome {
                DecisionVote::Ask => {
                    mode_vote(DecisionVote::Allow, "bypassPermissions mode allows asks")
                }
                other => mode_vote(other, "bypassPermissions mode keeps the rule result"),
            })
        })
    }
    fn on_enter<'a>(
        &'a self,
        transition: &'a ModeTransition,
        state: Value,
    ) -> PermissionFuture<'a, Value> {
        keep_state(transition, state)
    }
    fn on_exit<'a>(
        &'a self,
        transition: &'a ModeTransition,
        state: Value,
    ) -> PermissionFuture<'a, Value> {
        keep_state(transition, state)
    }
}
