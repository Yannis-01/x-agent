//! 冷启动和在线切换共享合成请求及回执验证。

use super::WasiSnapshot;
use crate::wasi_tool::invocation::WasiProbeOutcome;
use core_contracts::CallContext;
use std::time::{Duration, Instant};

impl WasiSnapshot {
    pub(super) async fn probe(&self) -> WasiProbeOutcome {
        // 探测只给签名组件合成输入，避免健康验证访问真实 Session 数据。
        let mut context = CallContext::new(
            "wasi-readiness".into(),
            "wasi-readiness".into(),
            Instant::now() + Duration::from_secs(1),
            "wasi-readiness".into(),
        );
        context.session_id = Some("wasi-readiness".into());
        context.turn_id = Some("wasi-readiness".into());
        context.workspace_id = Some("wasi-readiness".into());
        self.tools.probe(&context).await
    }
}
