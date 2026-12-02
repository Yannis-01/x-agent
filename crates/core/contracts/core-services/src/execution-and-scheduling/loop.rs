//! 单 Run 的句柄与工厂接口，执行、观测和结算数据由 `core-contracts` 提供。

use core_contracts::execution_and_scheduling::{
    AbortResult, LoopCreateError, LoopInput, LoopReport, LoopSnapshot, LoopStatus, RunId,
};

/// 一个 Run 绑定一个句柄，执行期间允许并发观察与取消。
pub trait LoopHandle: Send + Sync {
    /// 驱动该句柄一次，返回前完成必要的 Turn 结算与清理。
    fn run(&self) -> impl std::future::Future<Output = LoopReport> + Send;
    /// 返回创建句柄时绑定的 Run 标识。
    fn run_id(&self) -> &RunId;
    /// 读取句柄当前状态，适用于执行中的查询。
    fn status(&self) -> LoopStatus;
    /// 同时读取身份、状态和轮数，未统计轮数的实现默认返回零。
    fn snapshot(&self) -> LoopSnapshot {
        LoopSnapshot {
            run_id: self.run_id().clone(),
            status: self.status(),
            turn_count: 0,
        }
    }
    /// 请求中断正在运行的 Loop，调用方仍须等待 run 返回。
    fn abort(&self) -> AbortResult;
}
/// 为即将启动的 Run 分配独立句柄，创建失败时还没有进入执行阶段。
pub trait LoopFactory: Send + Sync {
    type Handle: LoopHandle;
    /// 绑定输入与取消信号，执行由返回句柄的 run 方法单独启动。
    fn create(&self, input: LoopInput) -> Result<Self::Handle, LoopCreateError>;
}
