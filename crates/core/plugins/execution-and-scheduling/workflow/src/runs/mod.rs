//! 运行层：状态、产物与运行编排。
//!
//! - [`state`](runs::state)：运行/代理/阶段状态机；
//! - [`journal`](runs::journal) / [`snapshot`](runs::snapshot)：归档与快照；
//! - [`acceptance`](runs::acceptance)：受理与两个端口；
//! - [`runner`](runs::runner)：受理 → 执行 → 产物；
//! - [`progress`](runs::progress) / [`control`](runs::control) / [`resume`](runs::resume)：
//!   进度聚合、控制动作与续跑复用。

pub mod acceptance;
pub mod control;
pub mod journal;
pub mod progress;
pub mod resume;
pub mod runner;
pub mod snapshot;
pub mod state;
