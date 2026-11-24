//! 按持久化职责组织存储层测试。

mod backup;
mod checkpoint_approval;
mod domain;
mod events;
mod invocation_dispatch;
mod invocation_recovery;
mod memory;
mod read_connections;
mod recovery;
mod schema;
mod snapshots;

use crate::*;
