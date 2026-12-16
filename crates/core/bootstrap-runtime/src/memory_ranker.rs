//! 记忆插件只选择可信检索已过滤的候选，引用及作用域始终由宿主管理。

use crate::{
    observability::component::{Component, observe},
    wasi_memory::WasiMemory,
    wasi_tool::invocation::{WasiCallError, WasiCallKind, WasiProbeOutcome},
    worker_memory::VerifiedWorkerMemory,
};
use codeagent_plugin_extension_management::CapabilityDecl;
use codeagent_plugin_memory_management::MemoryCandidate;
use codeagent_plugin_sandbox_isolation::wasm_host::WasiProbeExecution;
use core_contracts::CallContext;
use external_wire::worker::InvokeRequest;
use serde::{Deserialize, Serialize};
use std::{
    sync::Arc,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

#[cfg(test)]
#[path = "../tests/unit/memory_ranker/tests.rs"]
mod tests;

const CAPABILITY: &str = "memory.rank";
const MAX_REPLY_BYTES: usize = 128;

#[derive(Clone)]
pub(crate) enum MemoryRanker {
    Wasi(Arc<WasiMemory>),
    Worker(Arc<VerifiedWorkerMemory>),
}

impl MemoryRanker {
    pub(crate) fn package_digest(&self) -> [u8; 32] {
        match self {
            Self::Wasi(ranker) => ranker.package_digest(),
            Self::Worker(ranker) => ranker.package_digest(),
        }
    }

    pub(crate) async fn rank(
        &self,
        context: &CallContext,
        query: &str,
        hits: &[MemoryCandidate],
    ) -> Option<Vec<usize>> {
        let request = request(context, query, hits, matches!(self, Self::Worker(_)))?;
        let count = hits.len();
        let outcome = |result: &Option<Vec<usize>>| match result {
            Some(_) => "completed",
            None => "fallback",
        };
        match self {
            Self::Wasi(ranker) => {
                let ranker = Arc::clone(ranker);
                let invocation = context.clone();
                observe(
                    Component::WasiMemory,
                    async move {
                        blocking_within(context, move || {
                            ranker.rank(&invocation, request, count, WasiCallKind::Business)
                        })
                        .await?
                        .ok()
                    },
                    outcome,
                )
                .await
            }
            Self::Worker(ranker) => {
                observe(
                    Component::WorkerMemory,
                    ranker.rank(context, request, count),
                    outcome,
                )
                .await
            }
        }
    }
}

pub(crate) async fn probe_wasi(
    ranker: Arc<WasiMemory>,
    context: &CallContext,
    hits: &[MemoryCandidate],
) -> WasiProbeOutcome {
    let Some(request) = request(context, "probe", hits, false) else {
        return WasiProbeOutcome::Deferred;
    };
    let count = hits.len();
    let invocation = context.clone();
    let execution = WasiProbeExecution::default();
    let kind = WasiCallKind::Probe(execution.clone());
    let running_ranker = Arc::clone(&ranker);
    match blocking_within(context, move || {
        running_ranker.rank(&invocation, request, count, kind)
    })
    .await
    {
        Some(Ok(_)) => WasiProbeOutcome::Healthy,
        Some(Err(error)) => error.probe_outcome(),
        None => WasiCallError::probe_wait_ended(context, &execution, || ranker.policy_active())
            .probe_outcome(),
    }
}

/// 排队、阻塞和结果交付共用检索时限。未启动的任务可撤销，已启动的任务仍持有取消作用域。
pub(crate) async fn blocking_within<T: Send + 'static>(
    context: &CallContext,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    if !is_active(context) {
        return None;
    }
    let job_context = context.clone();
    let span = tracing::Span::current();
    let mut job =
        tokio::task::spawn_blocking(move || is_active(&job_context).then(|| span.in_scope(work)));
    tokio::select! {
        biased;
        () = crate::worker_route::cancelled(context) => {},
        () = tokio::time::sleep_until(context.deadline.into()) => {},
        result = &mut job => return result.ok().flatten().filter(|_| is_active(context)),
    }
    job.abort();
    None
}

fn is_active(context: &CallContext) -> bool {
    !context.is_cancelled() && Instant::now() < context.deadline
}

pub(crate) fn capability() -> CapabilityDecl {
    CapabilityDecl {
        capability_type: "memory".into(),
        name: CAPABILITY.into(),
        service_version: 1,
    }
}

fn request(
    context: &CallContext,
    query: &str,
    hits: &[MemoryCandidate],
    worker_ipc: bool,
) -> Option<InvokeRequest> {
    if hits.is_empty() || context.is_cancelled() {
        return None;
    }
    let deadline = SystemTime::now()
        .checked_add(context.deadline.checked_duration_since(Instant::now())?)?
        .duration_since(UNIX_EPOCH)
        .ok()?;
    let mut nonce = [0; 32];
    getrandom::fill(&mut nonce).ok()?;
    // 禁止将可信检索使用的标识、权限或引用带进插件协议。
    Some(InvokeRequest {
        request_id: format!("memory-rank-{}", hex::encode(&nonce[..16])),
        capability: CAPABILITY.into(),
        input: serde_json::to_vec(&RankRequest {
            query,
            snippets: hits.iter().map(|hit| hit.snippet.as_str()).collect(),
        })
        .ok()?,
        deadline_unix_ms: i64::try_from(deadline.as_millis()).ok()?,
        // WASI 由宿主取消，保留已发布的 v1 信封。只有 Worker IPC 需要令牌。
        cancellation_token: if worker_ipc {
            hex::encode(&nonce[16..])
        } else {
            String::new()
        },
        ..Default::default()
    })
}

pub(crate) fn indices(output: &[u8], count: usize) -> Option<Vec<usize>> {
    if output.len() > MAX_REPLY_BYTES {
        return None;
    }
    let response: RankResponse = serde_json::from_slice(output).ok()?;
    let mut seen = vec![false; count];
    for &index in &response.indices {
        if std::mem::replace(seen.get_mut(index)?, true) {
            return None;
        }
    }
    Some(response.indices)
}

#[derive(Serialize)]
struct RankRequest<'a> {
    query: &'a str,
    snippets: Vec<&'a str>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RankResponse {
    indices: Vec<usize>,
}
