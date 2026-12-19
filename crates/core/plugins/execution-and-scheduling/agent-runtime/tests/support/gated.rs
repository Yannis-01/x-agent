//! 受控 Loop：记录每个 Run 拿到的实例快照，并用闸门决定 Run 何时结束。

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::*;
use codeagent_plugin_agent_runtime::{
    AgentRuntimeController,
    v2::runtime::{InputObserver, RuntimeLoopFactory},
};
use cordis_plugin_sdk::PluginRunContext;
use core_contracts::SessionId;
use std::sync::{Arc, Mutex};

use super::context_test_context;

/// Run 的闸门：打开后 `run` 立即返回。
///
/// 用 `watch` 而不是 `Notify`：`Notify` 的 `notify_waiters` 在两次等待之间发出会丢信号，
/// 测试里就表现为随机挂起。
pub struct Gate {
    open: tokio::sync::watch::Sender<bool>,
    started: tokio::sync::watch::Sender<bool>,
}

impl Gate {
    /// 一扇关闭的闸门：Run 会挂在 `run` 里，直到 [`Gate::open_now`]。
    pub fn closed() -> Arc<Self> {
        Arc::new(Self {
            open: tokio::sync::watch::channel(false).0,
            started: tokio::sync::watch::channel(false).0,
        })
    }

    /// 放行所有挂起的 Run。
    ///
    /// 用 `send_replace` 而不是 `send`：`send` 在没有订阅者时返回错误并丢弃这次更新，
    /// 而闸门通常是在 Run 订阅之前就打开的。
    pub fn open_now(&self) {
        self.open.send_replace(true);
    }

    /// 等闸门打开。
    pub async fn wait(&self) {
        let mut receiver = self.open.subscribe();
        if *receiver.borrow() {
            return;
        }
        let _ = receiver.wait_for(|open| *open).await;
    }

    /// 等至少一个 Run 进入 Loop。
    pub async fn wait_started(&self) {
        let mut receiver = self.started.subscribe();
        if *receiver.borrow() {
            return;
        }
        let _ = receiver.wait_for(|started| *started).await;
    }
}

/// 记录 Run 输入，并把闸门交给 Run。
pub struct Recorder {
    /// 显式报告首项已由受控执行器接管。
    observer: Option<Arc<dyn InputObserver>>,
    inputs: Arc<Mutex<Vec<LoopInput>>>,
    gate: Arc<Gate>,
}

/// 一个 Run 的句柄：输入快照 + 闸门。
pub struct RecordedLoop {
    /// 显式报告首项已由受控执行器接管。
    observer: Option<Arc<dyn InputObserver>>,
    input: LoopInput,
    gate: Arc<Gate>,
}

impl LoopHandle for RecordedLoop {
    async fn run(&self) -> LoopReport {
        let input = &self.input;
        self.observer
            .as_ref()
            .unwrap()
            .confirm_first(&input.session_id, &input.run_id, &input.submission_id)
            .unwrap();
        self.gate.wait().await;
        let i = &self.input;
        LoopReport::completed(
            i.runtime_id.clone(),
            i.session_id.clone(),
            i.agent_instance_id.clone(),
            i.submission_id.clone(),
            i.run_id.clone(),
        )
    }

    fn run_id(&self) -> &RunId {
        &self.input.run_id
    }

    fn status(&self) -> LoopStatus {
        LoopStatus::Running
    }

    fn abort(&self) -> AbortResult {
        self.gate.open_now();
        AbortResult::Accepted
    }
}

impl RuntimeLoopFactory for Recorder {
    /// 将接管回调传给本次受控执行。
    fn with_input_observer(mut self, observer: Arc<dyn InputObserver>) -> Self {
        self.observer = Some(observer);
        self
    }
}

impl LoopFactory for Recorder {
    type Handle = RecordedLoop;

    fn create(&self, input: LoopInput) -> Result<Self::Handle, LoopCreateError> {
        self.inputs.lock().unwrap().push(input.clone());
        self.gate.started.send_replace(true);
        Ok(RecordedLoop {
            observer: self.observer.clone(),
            input,
            gate: self.gate.clone(),
        })
    }
}

/// 一个会话的测试夹具：控制器、记录的输入与闸门。
///
/// `host` 必须随夹具存活：它持有插件代次上下文，宿主被回收会让代次取消，
/// 实例的 worker 随即退出，等待中的输入就再也拿不到终态。
pub struct Fixture {
    pub runtime: AgentRuntimeController<Recorder>,
    pub ctx: PluginRunContext,
    pub inputs: Arc<Mutex<Vec<LoopInput>>>,
    pub gate: Arc<Gate>,
    pub host: cordis_plugin_sdk::Runtime,
}

impl Fixture {
    /// 创建夹具；`open` 为真时 Run 立即完成，否则挂在闸门上。
    pub async fn start(open: bool) -> Self {
        let test_context = context_test_context().await;
        let inputs = Arc::new(Mutex::new(Vec::new()));
        let gate = Gate::closed();
        if open {
            gate.open_now();
        }
        let ctx = test_context.ctx.clone();
        let runtime = AgentRuntimeController::with_delegates(
            ctx.clone(),
            RuntimeConfig::default(),
            Recorder {
                observer: None,
                inputs: inputs.clone(),
                gate: gate.clone(),
            },
        )
        .unwrap();
        Self {
            runtime,
            ctx,
            inputs,
            gate,
            host: test_context.host,
        }
    }

    /// 发往固定会话的一条输入。
    pub fn request(&self, text: &str) -> RunAgentRequest {
        RunAgentRequest::new(
            "session".into(),
            Prompt::text(text),
            AgentOptions::new("agent".into(), "assistant"),
        )
    }

    /// 提交并等到这条输入结算。
    pub async fn run_to_completion(&self, request: RunAgentRequest) -> RunAgentReceipt {
        let receipt = self.runtime.run_agent(request).await.unwrap();
        self.handle()
            .wait(receipt.submission_id.clone())
            .await
            .unwrap();
        receipt
    }

    /// 当前会话的实例句柄。
    pub fn handle(&self) -> codeagent_plugin_agent_runtime::AgentHandle<RecordedLoop> {
        self.runtime.get(&SessionId::from("session")).unwrap()
    }

    /// 已经开始的 Run 输入快照。
    pub fn recorded(&self) -> Vec<LoopInput> {
        self.inputs.lock().unwrap().clone()
    }
}
