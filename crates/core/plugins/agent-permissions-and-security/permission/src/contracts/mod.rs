//! 权限与审批插件的协议部分：领域类型、接口、Service 槽和通知事件。
//! 权限与审批属于业务插件，协议和实现放在同一个 crate 里，不单独放进 `crates/core/contracts/`，
//! 也不进入独立契约仓 CodeAgentContracts。
pub mod permission;
pub mod permission_rules;
pub mod services;
pub use permission::*;
pub use permission_rules::*;
