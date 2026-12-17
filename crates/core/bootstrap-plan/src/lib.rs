//! Core bootstrap 的装配计划。
//!
//! 默认计划声明、宿主条目合并与排序、分段执行器集中在本 crate。运行时 crate
//! 依赖这里的数据与执行器，按声明顺序完成挂载。

pub mod assembly_plan;
pub mod default_plan;
pub mod host_mount;
pub mod plan_executor;

pub use assembly_plan::{
    AssemblyPlanError, CORE_SERVICE, CORE_SERVICES_ID, DEFAULT_PLUGINS_ID, DEFAULT_SERVICE,
    EDGE_ID, ScheduledEntry, is_default_plugin, schedule, take_replacement,
};
pub use core_assembly::{AssemblyPlan, Batch, PlanEntry, PlanError};
pub use default_plan::{context_compaction_segment, plan, session_http_segment};
pub use host_mount::{AssemblyContext, HostMount, HostMountEntry};
pub use plan_executor::{
    MountAction, MountActions, SegmentRuntime, action, execute, select_actions,
};
