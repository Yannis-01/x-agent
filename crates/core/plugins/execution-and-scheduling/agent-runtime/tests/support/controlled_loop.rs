//! 受控假 Loop：每次 Run 把自己的输入交给测试，并停在 `run` 里，等测试决定它何时、以什么结果结束。
//!
//! 记录完成时机的 Loop 句柄在这里共用：Runtime 的调度测试（排队、中止、代次、续推）都需要
//! "Run 何时结束由测试说了算"，否则无法把实例稳定地停在某个阶段。

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::{LoopFactory, LoopHandle};
use codeagent_plugin_agent_runtime::{
    AgentRuntimeController,
    v2::runtime::{InputObserver, RuntimeLoopFactory},
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use tokio::sync::{mpsc, oneshot};

use super::ContextTestContext;

/// 交给测试的一次 Run：它的输入，和让这次 Run 结束的通道。
pub struct Driver {
    /// 这次 Run 交给 Loop 的输入。
    pub input: LoopInput,
    /// 在 worker 的 Loop 子任务中读到的作用域。
    pub observation: Option<agent_observation::Context>,
    /// 这次 Run 的 Loop 句柄上 `abort` 被调用的次数。
    pub aborts: Arc<AtomicUsize>,
    /// 测试把它置为真后，句柄对外报告 `Interrupting`，用于检验只读采样。
    pub interrupting: Arc<AtomicBool>,
    /// 测试把它置为真后，句柄对外报告 `Idle`，相当于 `run()` 返回之前句柄已经回到空闲：
    /// 真实的句柄在交出报告之前就这样做，此后到 Runtime 结算之前读到它的查询会采样到空闲
    /// （Runtime 不把这个空闲写回状态机，见 `AgentInstance::snapshot_view`）。
    pub idle: Arc<AtomicBool>,
    /// 发送一份 Loop 报告让这次 Run 结束。
    pub reply: oneshot::Sender<LoopReport>,
}
impl Driver {
    /// 一份身份与这次 Run 一致、正常完成的报告；测试可以修改后再发送。
    pub fn report(&self) -> LoopReport {
        let i = &self.input;
        LoopReport::completed(
            i.runtime_id.clone(),
            i.session_id.clone(),
            i.agent_instance_id.clone(),
            i.submission_id.clone(),
            i.run_id.clone(),
        )
    }
    /// 让这次 Run 按正常完成结束。
    pub fn complete(self) {
        let report = self.report();
        self.reply.send(report).unwrap();
    }
}

/// 创建受控假 Loop 的工厂。
pub struct ControlledFactory {
    /// 显式报告首项已由受控执行器接管。
    observer: Option<Arc<dyn InputObserver>>,
    tx: mpsc::UnboundedSender<Driver>,
}

/// 受控假 Loop 的句柄：把输入交给测试后，等待测试给出的报告。
pub struct Controlled {
    /// 显式报告首项已由受控执行器接管。
    observer: Option<Arc<dyn InputObserver>>,
    input: LoopInput,
    tx: mpsc::UnboundedSender<Driver>,
    aborts: Arc<AtomicUsize>,
    interrupting: Arc<AtomicBool>,
    idle: Arc<AtomicBool>,
}
impl RuntimeLoopFactory for ControlledFactory {
    /// 将接管回调传给本次受控执行。
    fn with_input_observer(mut self, observer: Arc<dyn InputObserver>) -> Self {
        self.observer = Some(observer);
        self
    }
}

impl LoopFactory for ControlledFactory {
    type Handle = Controlled;
    fn create(&self, input: LoopInput) -> Result<Self::Handle, LoopCreateError> {
        if input.prompt.text == "create-fails" {
            return Err(LoopCreateError {
                reason: "factory failure".into(),
            });
        }
        Ok(Controlled {
            observer: self.observer.clone(),
            input,
            tx: self.tx.clone(),
            aborts: Arc::default(),
            interrupting: Arc::new(AtomicBool::new(false)),
            idle: Arc::new(AtomicBool::new(false)),
        })
    }
}
impl LoopHandle for Controlled {
    fn run_id(&self) -> &RunId {
        &self.input.run_id
    }
    fn status(&self) -> LoopStatus {
        if self.idle.load(Ordering::SeqCst) {
            LoopStatus::Idle
        } else if self.interrupting.load(Ordering::SeqCst) || self.input.cancellation.is_cancelled()
        {
            LoopStatus::Interrupting
        } else {
            LoopStatus::Running
        }
    }
    fn abort(&self) -> AbortResult {
        assert!(self.input.cancellation.is_cancelled());
        self.aborts.fetch_add(1, Ordering::SeqCst);
        AbortResult::Accepted
    }
    async fn run(&self) -> LoopReport {
        let input = &self.input;
        self.observer
            .as_ref()
            .unwrap()
            .confirm_first(&input.session_id, &input.run_id, &input.submission_id)
            .unwrap();
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Driver {
                input: self.input.clone(),
                observation: agent_observation::current_context(),
                aborts: self.aborts.clone(),
                interrupting: self.interrupting.clone(),
                idle: self.idle.clone(),
                reply,
            })
            .ok()
            .unwrap();
        rx.await
            .expect("deliberately dropped reply simulates a panicking loop")
    }
}

/// 在给定的代次上下文上装配一个使用受控假 Loop 的 Runtime。
///
/// 返回 Runtime 和每次 Run 的控制通道：测试从通道里取出一个 `Driver`，就是一次 Run 已经开始。
pub fn controlled(
    test_context: &ContextTestContext,
    config: RuntimeConfig,
) -> (
    AgentRuntimeController<ControlledFactory>,
    mpsc::UnboundedReceiver<Driver>,
) {
    controlled_with_context(test_context.ctx.clone(), config)
}

/// 允许阻塞会话准备，以确定共享创建 future 的实际轮询者。
pub fn controlled_with_context(
    ctx: cordis_plugin_sdk::PluginRunContext,
    config: RuntimeConfig,
) -> (
    AgentRuntimeController<ControlledFactory>,
    mpsc::UnboundedReceiver<Driver>,
) {
    let (tx, rx) = mpsc::unbounded_channel();
    (
        AgentRuntimeController::with_delegates(
            ctx,
            config,
            ControlledFactory { tx, observer: None },
        )
        .unwrap(),
        rx,
    )
}
