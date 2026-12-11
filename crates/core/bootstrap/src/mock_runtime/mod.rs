//! 宿主的 v1 兼容 mock：旧持久 Turn 引擎已从 `agent-runtime` 删除，宿主仍需要的
//! 类型、端口和服务在这里以最小实现占位。行为一律降级为“不可用”，不执行模型、工具
//! 或持久 Turn；等 v2 补齐宿主持久 Turn 后整块替换。

pub mod agent_loop;
pub mod application;
pub mod effects;
pub mod recovery;
