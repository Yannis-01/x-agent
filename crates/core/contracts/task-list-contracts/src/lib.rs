//! Task list contracts: the shared record shape and the port that the
//! model-facing task tools (`TaskCreate`/`TaskGet`/`TaskList`/`TaskUpdate`)
//! use to read and change a session's task list.
//!
//! The task list is the heavy track of the two-track task model. `TodoWrite`
//! is the lightweight track and needs no port: it replaces one in-memory list
//! per agent or session. This contract therefore covers only the persisted,
//! dependency-aware task list, and nothing about background jobs, which live
//! in `task-jobs-contracts`.
//!
//! As with the other business plugin contracts, the provider (the
//! `tool_task_list` plugin) and its direct consumers are both inside Core, so
//! the contract stays next to the plugin instead of in CodeAgentContracts.

mod hooks;
mod services;
mod tasks;
mod track;

pub use hooks::*;
pub use services::*;
pub use tasks::*;
pub use track::*;
