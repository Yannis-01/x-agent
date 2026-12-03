//! 应用层执行器适配。
//!
//! 生命周期实现位于 adapter 模块，根模块保留稳定的公开导出。

pub use crate::plugin::executor as plugin;
mod save_note_verifier;
mod worker_candidate;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod worker_migration;
mod worker_process;
mod worker_resources;
pub(crate) mod worker_termination;

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod unix_worker;
#[cfg(windows)]
mod windows_worker;

pub use core_runtime_services::worker_host::remote::{
    MigratedWorkerState, WorkerStateMigration, WorkerStateSnapshot,
};
pub use plugin::{ExecutorPlugin, ExecutorService};
pub use save_note_verifier::{SAVE_NOTE_CAPABILITY, SaveNoteVerifier};
pub use worker_candidate::*;
pub use worker_process::*;
pub use worker_resources::{WorkerProcessObservation, WorkerProcessResources};
pub use worker_termination::WorkerTermination;

// 测试模块独立保存，避免把运行时代码与回归用例混在同一文件。
