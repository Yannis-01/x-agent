//! 待审批计数查询的测试替身：记录调用会话、按顺序返回预设结果，可选的 gate 用于
//! 控制异步监听器在查询中途暂停，验证计数与状态迁移之间的竞态。

use cordis_plugin_sdk::{InjectSpec, PluginRunContext, Runtime, sdk::FunctionPlugin};
use permission_contracts::{
    BoxFuture, CountPendingPermissionAsks, PendingAsksError, PendingPermissionAsksService,
};
use std::{
    collections::VecDeque,
    convert::Infallible,
    sync::{Arc, Mutex},
};
use tokio::sync::{Notify, mpsc};

/// 按会话统计待审批请求的替身。
#[derive(Clone)]
pub struct FakePendingAsks {
    /// 调用记录、预设结果与可选的暂停点。
    inner: Arc<Inner>,
}

/// 替身共享状态。
struct Inner {
    /// 每次查询收到的会话 ID，按调用顺序记录。
    calls: Mutex<Vec<String>>,
    /// 按调用顺序返回的结果；用尽后返回 `Unavailable`。
    responses: Mutex<VecDeque<Result<usize, PendingAsksError>>>,
    /// 每次查询进入时通知测试；接收端由构造方持有。
    entered: mpsc::UnboundedSender<String>,
    /// 设置后每次查询在返回前等待一次放行。
    gate: Option<Arc<Notify>>,
}

impl FakePendingAsks {
    /// 创建替身；返回的接收端在每次查询进入时收到会话 ID。
    pub fn counts(
        values: impl IntoIterator<Item = usize>,
    ) -> (Self, mpsc::UnboundedReceiver<String>) {
        Self::results(values.into_iter().map(Ok))
    }

    /// 创建替身；查询按顺序返回给定结果，用尽后返回 `Unavailable`。
    pub fn results(
        values: impl IntoIterator<Item = Result<usize, PendingAsksError>>,
    ) -> (Self, mpsc::UnboundedReceiver<String>) {
        let (entered, receiver) = mpsc::unbounded_channel();
        (
            Self {
                inner: Arc::new(Inner {
                    calls: Mutex::new(Vec::new()),
                    responses: Mutex::new(values.into_iter().collect()),
                    entered,
                    gate: None,
                }),
            },
            receiver,
        )
    }

    /// 创建带暂停点的替身：查询进入后先通知测试并等待放行，再返回预设结果。
    pub fn gated_counts(
        values: impl IntoIterator<Item = usize>,
    ) -> (Self, mpsc::UnboundedReceiver<String>, Arc<Notify>) {
        let (entered, receiver) = mpsc::unbounded_channel();
        let gate = Arc::new(Notify::new());
        (
            Self {
                inner: Arc::new(Inner {
                    calls: Mutex::new(Vec::new()),
                    responses: Mutex::new(values.into_iter().map(Ok).collect()),
                    entered,
                    gate: Some(Arc::clone(&gate)),
                }),
            },
            receiver,
            gate,
        )
    }

    /// 按调用顺序返回收到的会话 ID。
    pub fn calls(&self) -> Vec<String> {
        self.inner.calls.lock().unwrap().clone()
    }
}

impl CountPendingPermissionAsks for FakePendingAsks {
    fn count_pending_permission_asks(
        &self,
        session_id: String,
    ) -> BoxFuture<'_, Result<usize, PendingAsksError>> {
        let inner = Arc::clone(&self.inner);
        Box::pin(async move {
            inner.calls.lock().unwrap().push(session_id.clone());
            let _ = inner.entered.send(session_id);
            if let Some(gate) = &inner.gate {
                gate.notified().await;
            }
            inner.responses.lock().unwrap().pop_front().unwrap_or(Err(
                PendingAsksError::Unavailable("no scripted response".into()),
            ))
        })
    }
}

/// 在宿主根上下文发布待审批计数替身，供其他插件按声明取得。
pub async fn publish_pending_asks(runtime: &Runtime, backend: FakePendingAsks) {
    runtime
        .context()
        .plugin(
            FunctionPlugin::new(
                "test.pending-asks",
                |ctx: PluginRunContext, service: Arc<PendingPermissionAsksService>| async move {
                    ctx.provide(service).unwrap();
                    Ok::<_, Infallible>(())
                },
            )
            .inject(InjectSpec::none()),
            PendingPermissionAsksService::new(Arc::new(backend)),
        )
        .await
        .unwrap();
}
