//! AgentKernel 唯一 Loop 状态机与执行服务（p5）。
//!
//! 语义正本：`loop_and_state.md` 第 3.1 主 Loop、3.3 工具批次、3.4 取消插队、
//! 3.5 预算终态与第 5 章状态机；`commit_and_recovery.md` 3.2 门、3.4 屏障、
//! 3.6 恢复矩阵。每个 Run 由唯一 LoopDriver 串行推进：装配 → 屏障 → 模型 →
//! 原子提交回复 → 工具准备/裁决/提交门/执行/结果 → 下一模型或唯一终态。
//!
//! 强制不变量：提交门先于执行；屏障先于下一模型；旧 fence 写入 StaleRun；
//! OutcomeUnknown 不盲重跑；工具结果未提交不得发下一模型。

mod context;
mod driver;
mod events;
mod hooks;
mod kernel;
mod spawn;
mod view;

pub use context::DefaultContextAssembler;
pub use events::{EventLog, MemoryEventSink};
pub use hooks::{
    LoopHookDecision, LoopHookSnapshot, LoopHooks, LoopHostContext, LoopHostContexts, NoopLoopHooks,
};
pub use kernel::{AgentKernel, KernelHandle, KernelPorts, run_id_for};
pub use spawn::{LoopSpawner, ThreadSpawner};
