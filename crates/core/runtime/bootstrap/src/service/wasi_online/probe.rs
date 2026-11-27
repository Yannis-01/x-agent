//! 冷启动和在线切换共享合成请求及回执验证。

use super::WasiSnapshot;
use crate::{memory_ranker::probe_wasi, wasi_tool::invocation::WasiProbeOutcome};
use codeagent_plugin_memory_management::MemoryCandidate;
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
        let outcome = self.tools.probe(&context).await;
        if outcome != WasiProbeOutcome::Healthy {
            return outcome;
        }
        let Some(memory) = self.memory.clone() else {
            return WasiProbeOutcome::Healthy;
        };
        // 与真实检索一致，组件只收到受限时间内几条不含内部引用的摘要。
        context.deadline = context
            .deadline
            .min(Instant::now() + Duration::from_millis(100));
        let hits = (0..4)
            .map(|index| MemoryCandidate {
                reference_id: format!("probe-{index}"),
                session_id: None,
                source_type: "probe".into(),
                snippet: format!("probe {index}"),
                rank: 0.0,
            })
            .collect::<Vec<_>>();
        probe_wasi(memory, &context, &hits).await
    }
}
