//! 验证审批续期与维护切换不依赖活跃 Turn。
use super::*;
use crate::approval::renewal::{Renewal, RenewalInput};
use codeagent_plugin_authorization_and_approval::{ApprovalHttpError, RenewalHttpBackend};
use codeagent_plugin_session_management::storage::{ApprovalRenewalReceipt, SqliteStore};
use tokio::sync::Notify;

/// 只在真实进入续期时通知测试方，等待维护或停机信号后退出。
struct RenewalProbe {
    /// 标记续期操作已经开始。
    started: Notify,
}

impl DispatchRuntime for RenewalProbe {
    /// 模拟在途续期，确保每次恢复都得到新的接纳信号。
    async fn renew(
        &self,
        _: &ServerState,
        _: Renewal,
        _: KernelLimits,
        mut stop: watch::Receiver<bool>,
    ) -> Result<ApprovalRenewalReceipt, TurnRunnerError> {
        assert!(!*stop.borrow());
        self.started.notify_one();
        stop.changed().await.unwrap();
        assert!(*stop.borrow());
        Err(TurnRunnerError::Shutdown)
    }
}

/// 创建不需要访问真实模型的续期请求。
fn request() -> Renewal {
    Renewal {
        previous_approval_id: "test".into(),
        input: RenewalInput {
            request_id: "request".into(),
            idempotency_key: "key".into(),
            turn_state_version: 1,
        },
    }
}

/// 维护和停机都必须唤醒在途续期，暂停期间的请求不能交给执行器。
#[tokio::test]
async fn renewal_drains_rejects_while_paused_and_resumes() {
    let state = ServerState::with_storage(SqliteStore::open_in_memory().unwrap());
    let control = MaintenanceDispatch::new();
    let (stop, signal) = watch::channel(false);
    let probe = RenewalProbe {
        started: Notify::new(),
    };
    let key = CheckpointSealKey::new([0; 32]);
    let settings = SchedulerSettings {
        limits: KernelLimits::new(1024, 1024, 0),
        drain_timeout: Duration::from_secs(1),
    };
    let worker = supervise(
        state.clone(),
        Some(&control),
        settings,
        Some(&key),
        signal,
        &probe,
    );
    let client = async {
        let (first, ()) = tokio::join!(state.submit_renewal(request()), async {
            probe.started.notified().await;
            control.begin_drain().unwrap().await.unwrap().unwrap();
        });
        assert!(matches!(first, Err(ApprovalHttpError::OutcomeUnknown)));
        assert!(matches!(
            state.submit_renewal(request()).await,
            Err(ApprovalHttpError::Conflict)
        ));
        control.resume().await.unwrap();
        let (last, ()) = tokio::join!(state.submit_renewal(request()), async {
            probe.started.notified().await;
            stop.send(true).unwrap();
        });
        assert!(matches!(last, Err(ApprovalHttpError::OutcomeUnknown)));
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        let (result, ()) = tokio::join!(biased; worker, client);
        result.unwrap();
    })
    .await
    .unwrap();
}
