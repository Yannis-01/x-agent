//! 按持久化职责组织存储层测试。

#[path = "tests/backup.rs"]
mod backup;
#[path = "tests/checkpoint_approval.rs"]
mod checkpoint_approval;
#[path = "tests/domain.rs"]
mod domain;
#[path = "tests/event_delivery_scope.rs"]
mod event_delivery_scope;
#[path = "tests/events.rs"]
mod events;
#[path = "tests/invocation_dispatch.rs"]
mod invocation_dispatch;
#[path = "tests/invocation_recovery.rs"]
mod invocation_recovery;
#[path = "tests/memory.rs"]
mod memory;
#[path = "tests/read_connections.rs"]
mod read_connections;
#[path = "tests/recovery.rs"]
mod recovery;
#[path = "tests/schema.rs"]
mod schema;
#[path = "tests/snapshots.rs"]
mod snapshots;

use crate::storage::*;
