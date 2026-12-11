//! Agent Runtime 的假服务：`FakeRuntime` 实现 `AgentRuntimeApi`，只支持受理输入。
//!
//! goal 在创建、确认替换、恢复目标，或者让预算触顶的目标继续时，向 Runtime 提交一条输入。
//! 假件只回答这一个问题：goal 提交了哪些输入。它按提交的先后记录每个请求，并可以按脚本
//! 拒绝接下来的提交（用来表达 Runtime 返回配置冲突、运行时正在关闭等情况）。
//! 其余操作与 goal 无关，假件不实现它们：被调用时测试直接失败，而不是悄悄通过。
//!
//! 假件可 `Clone`，克隆共享同一份状态。

use std::sync::{Arc, Mutex};

use agent_runtime_contracts::execution_and_scheduling::{
    AbortReceipt, AgentError, AgentSnapshot, RunAgentReceipt, RunAgentRequest, RunDisposition,
    RunId, RuntimeLifecycle, ShutdownMode, SubmissionId, SubmissionReport,
};
use agent_runtime_contracts::services::execution_and_scheduling::{
    AgentRuntimeApi, AgentRuntimeService,
};
use context_management_contracts::{BoxFuture, SessionId};

/// 运行时替身的共享状态。
#[derive(Default)]
struct RuntimeState {
    /// 按提交先后记录的请求。
    requests: Mutex<Vec<RunAgentRequest>>,
    /// 接下来的提交各返回的错误，按调用先后各取一项；脚本用完之后提交成功。
    rejections: Mutex<Vec<AgentError>>,
}

/// Agent Runtime 替身：记录 goal 提交的输入。
#[derive(Clone, Default)]
pub struct FakeRuntime {
    /// 共享状态；克隆只复制这个 `Arc`。
    state: Arc<RuntimeState>,
}

impl FakeRuntime {
    /// 构造一个接受全部提交的空替身。
    pub fn new() -> Self {
        Self::default()
    }

    /// 接下来的 `count` 次提交返回 `error`。
    ///
    /// 用来表达 Runtime 拒绝提交的情况：goal 提交输入时的身份与会话已有的实例不一致
    /// （[`AgentError::AgentOptionsConflict`]）、运行时正在关闭、排队已满等。
    pub fn reject_next_submissions(&self, count: usize, error: AgentError) {
        self.state
            .rejections
            .lock()
            .expect("the fake runtime lock is not poisoned")
            .extend(std::iter::repeat_n(error, count));
    }

    /// 截止目前收到的请求，按提交的先后排列。
    pub fn requests(&self) -> Vec<RunAgentRequest> {
        self.state
            .requests
            .lock()
            .expect("the fake runtime lock is not poisoned")
            .clone()
    }

    /// 把这个替身包装成真实的运行时服务句柄。
    pub fn service(&self) -> Arc<AgentRuntimeService> {
        Arc::new(AgentRuntimeService {
            api: Box::new(self.clone()),
        })
    }
}

/// goal 没有调用的操作：假件不实现它们。
fn unsupported() -> AgentError {
    AgentError::InvalidInput
}

impl AgentRuntimeApi for FakeRuntime {
    /// 受理一条输入：按脚本拒绝，或者记录请求并返回一个“已经开始运行”的回执。
    fn run_agent<'a>(
        &'a self,
        request: RunAgentRequest,
    ) -> BoxFuture<'a, Result<RunAgentReceipt, AgentError>> {
        Box::pin(async move {
            let rejection = self
                .state
                .rejections
                .lock()
                .expect("the fake runtime lock is not poisoned")
                .pop();
            if let Some(error) = rejection {
                return Err(error);
            }
            // 记录之后序号才加一：回执里的提交标识从 1 开始，与请求的序号相同。
            let index = {
                let mut requests = self
                    .state
                    .requests
                    .lock()
                    .expect("the fake runtime lock is not poisoned");
                requests.push(request);
                requests.len()
            };
            Ok(RunAgentReceipt {
                submission_id: SubmissionId::from(format!("submission-{index}")),
                instance_id: Default::default(),
                disposition: RunDisposition::Started {
                    run_id: RunId::default(),
                },
            })
        })
    }

    fn wait_submission<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _submission_id: &'a SubmissionId,
    ) -> BoxFuture<'a, Result<SubmissionReport, AgentError>> {
        Box::pin(async { Err(unsupported()) })
    }

    fn status(&self, _session_id: &SessionId) -> Result<AgentSnapshot, AgentError> {
        Err(unsupported())
    }

    fn list(&self) -> Result<Vec<AgentSnapshot>, AgentError> {
        Err(unsupported())
    }

    fn abort<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<AbortReceipt, AgentError>> {
        Box::pin(async { Err(unsupported()) })
    }

    fn dispose<'a>(&'a self, _session_id: &'a SessionId) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async { Err(unsupported()) })
    }

    fn shutdown<'a>(&'a self, _mode: ShutdownMode) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async { Err(unsupported()) })
    }

    /// 替身没有关闭流程：受理门禁恒为打开。
    fn lifecycle(&self) -> RuntimeLifecycle {
        RuntimeLifecycle::Open
    }
}
