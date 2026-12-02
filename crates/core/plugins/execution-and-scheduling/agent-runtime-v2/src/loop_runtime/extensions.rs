//! Loop 扩展在指定边界串行运行，中断后的资源清理由独立监听器并行完成。

use super::LoopContext;
use core_contracts::RunId;
use futures_util::future::BoxFuture;

/// 钩子的生命周期绑定本次上下文借用，错误消息由引擎附加阶段分类。
pub type HookFuture<'a, T> = BoxFuture<'a, Result<T, String>>;

use core_contracts::execution_and_scheduling::{Continuation, LoopEvent, Phase, PhaseResult};
/// 按优先级和注册顺序串行调用；前一模块写入的数据可供后续模块读取。
pub trait LoopExtension: Send + Sync {
    /// 数值较小者先执行，相同值沿用注册先后。
    fn priority(&self) -> i32 {
        0
    }
    /// 在本轮业务开始前准备工作数据或登记资源。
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
    /// 在归档前读取已结算的本轮成功状态及错误。
    fn turn_end<'a>(&'a self, _: &'a mut LoopContext) -> HookFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    /// 观察执行边界，只读访问对应上下文。
    fn event<'a>(&'a self, _: LoopEvent, _: &'a LoopContext) -> HookFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    /// TurnEnd 后建议是否续推，引擎还会检查取消和预算。
    fn continuation<'a>(&'a self, _: &'a mut LoopContext) -> HookFuture<'a, Continuation> {
        Box::pin(async { Ok(Continuation::default()) })
    }
}

/// 负责确认本 Run 占用的资源已经释放，失败会阻止实例复用活动槽。
pub trait CleanupListener: Send + Sync {
    /// 等待当前监听器的清理工作结束，再返回该 Run 的清理结果。
    fn cleanup<'a>(&'a self, run_id: &'a RunId) -> HookFuture<'a, ()>;
}
