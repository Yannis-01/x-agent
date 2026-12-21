//! Loop 扩展在指定边界串行运行。

use crate::v2::loop_runtime::LoopContext;
use agent_runtime_contracts::execution_and_scheduling::{Phase, PhaseResult};
use futures_util::future::BoxFuture;

/// 钩子的生命周期绑定本次上下文借用，错误消息由引擎附加阶段分类。
pub type HookFuture<'a, T> = BoxFuture<'a, Result<T, String>>;

/// 按优先级和注册顺序串行调用；前一模块写入的数据可供后续模块读取。
pub trait LoopExtension: Send + Sync {
    /// 数值较小者先执行，相同值沿用注册先后。
    fn priority(&self) -> i32 {
        0
    }
    /// 主输入写入成功或已核实恢复后调用。
    fn input_accepted<'a>(&'a self, _: &'a LoopContext, _: bool) -> HookFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    /// 在轮次附件收集前登记本轮身份。
    fn before_turn_collect<'a>(&'a self, _: &'a LoopContext) -> HookFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    /// 附件收集后核对实际落盘的输入，失败时禁止进入上下文装配。
    fn after_turn_collect<'a>(&'a self, _: &'a LoopContext) -> HookFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    /// 在本轮业务开始前准备工作数据。
    fn turn_start<'a>(&'a self, _: &'a mut LoopContext) -> HookFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    /// 在调用阶段服务前调整输入，或请求停止。
    fn before<'a>(&'a self, _: Phase, _: &'a mut LoopContext) -> HookFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    /// 读取阶段的实际执行结果，补充输出或记录扩展错误。
    fn after<'a>(&'a self, _: Phase, _: PhaseResult, _: &'a mut LoopContext) -> HookFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    /// 结算已开启的 Turn，业务失败或中断也会经过此钩子。
    fn finalize<'a>(&'a self, _: &'a mut LoopContext) -> HookFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    /// 在轮次业务结束后、最终结算前读取本轮结果和错误。
    fn turn_end<'a>(&'a self, _: &'a mut LoopContext) -> HookFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}
