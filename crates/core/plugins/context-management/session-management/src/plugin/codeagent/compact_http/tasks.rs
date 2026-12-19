//! 网络断开只会丢弃回复通道；本代次持有任务与未能安全结算的令牌。
use super::{CompactHttp, LOG_TARGET, Reply, failure, unavailable};
use core_contracts::{CancellationToken, SessionId};
use core_runtime_services::http_server::RequestPrincipal;
use core_wire::requests::session::SessionSummarizeBody;
use futures_util::FutureExt;
use session_state_contracts::{
    AcquireRequest, AcquireTarget, AcquiredWork, StateError, WorkToken, compact::compact_intent,
};
use std::{
    io,
    panic::AssertUnwindSafe,
    sync::{Arc, Mutex},
};
use tokio::{sync::oneshot, task::JoinHandle};

/// 退役时先停止领取，再请求本代所有执行任务安全退出。
pub(super) struct Tasks {
    /// 已启动但还没有回收的任务，None 表示停止受理。
    handles: Mutex<Option<Vec<JoinHandle<()>>>>,
    /// 结果未知的令牌保持 Running，不能让后续工作越过它。
    blocked: Mutex<Vec<WorkToken>>,
    /// 代次退出信号，单向桥接到本次命令的取消源。
    stop: CancellationToken,
}

impl Tasks {
    /// 为本次插件激活创建独立的任务集合。
    pub(super) fn new() -> Self {
        Self {
            handles: Mutex::new(Some(Vec::new())),
            blocked: Mutex::default(),
            stop: CancellationToken::new(),
        }
    }

    /// 不等待 HTTP 客户端；退役必须等最后一次安全释放或报告隔离。
    pub(super) async fn shutdown(&self) -> io::Result<()> {
        let handles = self.handles.lock().unwrap().take().unwrap_or_default();
        self.stop.cancel();
        let mut failed = false;
        for handle in handles {
            if let Err(error) = handle.await {
                failed = true;
                tracing::error!(target: LOG_TARGET, panic = error.is_panic(), "compact_task_failed");
            }
        }
        if failed || !self.blocked.lock().unwrap().is_empty() {
            return Err(io::Error::other("unresolved compact command"));
        }
        Ok(())
    }

    /// 保留无法核实结果的领取凭据，避免自动重放。
    fn quarantine(&self, token: WorkToken) {
        tracing::error!(target: LOG_TARGET, work_id = token.work_id(), "compact_command_requires_review");
        self.blocked.lock().unwrap().push(token);
    }
}

impl CompactHttp {
    /// 收到请求后把领取、执行和结算一起移交给本代次任务。
    pub(super) async fn dispatch(
        self: Arc<Self>,
        sid: SessionId,
        user: RequestPrincipal,
        body: SessionSummarizeBody,
        v1: bool,
    ) -> Reply {
        let (sender, receiver) = oneshot::channel();
        {
            let mut tasks = self.tasks.handles.lock().unwrap();
            let handles = tasks.as_mut().ok_or_else(unavailable)?;
            handles.retain(|job| !job.is_finished());
            let http = self.clone();
            handles.push(tokio::spawn(async move {
                let mut reply = Some(sender);
                let future = http.run(sid, &user, body, v1, &mut reply);
                let outcome = core_runtime_services::llm::with_model_route_principal(
                    Some(user.clone()),
                    future,
                )
                .await;
                if let Some(channel) = reply {
                    let _ = channel.send(outcome);
                } else if outcome.is_err() {
                    tracing::warn!(target: LOG_TARGET, "compact_v1_failed");
                }
            }));
        }
        receiver.await.map_err(|_| unavailable())?
    }

    /// 必须原子领取匹配的队首，在任务内完成确认，业务完成前不归还令牌。
    async fn run(
        &self,
        sid: SessionId,
        user: &RequestPrincipal,
        body: SessionSummarizeBody,
        v1: bool,
        reply: &mut Option<oneshot::Sender<Reply>>,
    ) -> Reply {
        if self.tasks.stop.is_cancelled() {
            return Err(unavailable());
        }
        let principal = match user {
            RequestPrincipal::Launcher => "launcher".into(),
            RequestPrincipal::Device { owner_id } => format!("device:{owner_id}"),
        };
        let acquire = AcquireRequest {
            session_id: sid.clone(),
            owner: "compact".into(),
            principal,
            target: AcquireTarget::Command {
                name: "compact".into(),
                intent: compact_intent(&body),
            },
        };
        let mut items = self
            .state
            .call(|state, _| state.api.acquire(acquire))
            .map_err(|_| unavailable())?
            .map_err(acquire_error)?;
        let item = items
            .pop()
            .ok_or_else(|| acquire_error(StateError::NotReady))?;
        let result = AssertUnwindSafe(self.execute(&sid, &item, body, v1, reply))
            .catch_unwind()
            .await;
        match result {
            Ok(outcome) => {
                self.release(item.work_token)?;
                outcome
            }
            Err(_) => {
                self.tasks.quarantine(item.work_token);
                Err(unavailable())
            }
        }
    }

    /// 记录操作关联，确认接管；v1 在确认之后即可回执，v2 还需等待摘要读取。
    async fn execute(
        &self,
        sid: &SessionId,
        item: &AcquiredWork,
        body: SessionSummarizeBody,
        v1: bool,
        reply: &mut Option<oneshot::Sender<Reply>>,
    ) -> Reply {
        let mut request = super::summarize_request(body);
        request.cancellation = item.cancellation_token.clone();
        let cancelled = || self.tasks.stop.is_cancelled() || item.cancellation_token.is_cancelled();
        if cancelled() {
            return Err(failure(409, "conflict", "compaction was cancelled"));
        }
        if let Some(log) = &self.recovery {
            log.0
                .start_command(sid, &item.id, &request.operation_id)
                .map_err(|_| unavailable())?;
        }
        self.state
            .call(|state, _| state.api.consume(&[&item.work_token]))
            .map_err(|_| unavailable())?
            .map_err(acquire_error)?;
        if cancelled() {
            return Err(failure(409, "conflict", "compaction was cancelled"));
        }
        if v1 && let Some(sender) = reply.take() {
            let _ = sender.send(Ok(None));
        }
        let execute = self.summarize(sid, request, v1);
        tokio::pin!(execute);
        tokio::select! {
            outcome = &mut execute => outcome,
            _ = self.tasks.stop.cancelled() => {
                item.cancellation_token.cancel();
                execute.await
            }
        }
    }

    /// 服务拒绝时保留真实凭据。闭包没有被调用时也不能提前丢弃令牌。
    fn release(&self, token: WorkToken) -> Result<(), Box<core_wire::ErrorResponse>> {
        let mut held = Some(token);
        match self
            .state
            .call(|state, _| state.api.release(held.take().expect("one release")))
        {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(error)) => self.tasks.quarantine(error.token),
            Err(_) => {
                if let Some(token) = held {
                    self.tasks.quarantine(token);
                }
            }
        }
        Err(unavailable())
    }
}

/// 会话已验证存在；找不到可领取命令与尚未就绪都表示执行时机冲突。
fn acquire_error(error: StateError) -> Box<core_wire::ErrorResponse> {
    match error {
        StateError::Forbidden => failure(403, "permission_denied", "access denied"),
        StateError::Unavailable | StateError::Closing => unavailable(),
        _ => failure(409, "conflict", "matching compact command is not ready"),
    }
}
