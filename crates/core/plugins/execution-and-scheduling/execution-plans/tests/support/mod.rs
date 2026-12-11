//! goal 测试的共享辅助：样例目标，以及契约层的假服务。
//!
//! 本目录不放 `#[test]`。每个测试入口用自己的 `#[path]` 引入本模块，因此这里的再导出在单个
//! 测试目标里可能没有使用者；未用到的辅助同样只在部分目标里被引用。这些不是生产代码，
//! 对未使用项统一放行。

#![allow(dead_code, unused_imports)]

#[path = "clock.rs"]
mod clock;
#[path = "end_to_end.rs"]
mod end_to_end;
#[path = "entries.rs"]
mod entries;
#[path = "evaluator.rs"]
mod evaluator;
#[path = "fakes.rs"]
mod fakes;
#[path = "harness.rs"]
mod harness;
#[path = "plugin_harness.rs"]
mod plugin_harness;
#[path = "runtime.rs"]
mod runtime;
#[path = "sample.rs"]
mod sample;
#[path = "session.rs"]
mod session;
#[path = "tool_runtime.rs"]
mod tool_runtime;
pub use clock::*;
pub use end_to_end::*;
pub use entries::*;
pub use evaluator::*;
pub use fakes::*;
pub use harness::*;
pub use plugin_harness::*;
pub use runtime::*;
pub use sample::*;
pub use session::*;
pub use tool_runtime::*;

use std::sync::Arc;

use context_management_contracts::session::service::SessionMetaService;

/// 把会话元数据替身包装成真实的会话元数据服务句柄。
///
/// `api` 与 `lifecycle` 共用同一份替身。
pub fn meta_service(meta: FakeSessionMeta) -> Arc<SessionMetaService> {
    Arc::new(SessionMetaService {
        api: Box::new(meta.clone()),
        lifecycle: Box::new(meta),
    })
}
