//! 工具运行时测试替身，供各测试目标共用；本目录不放 `#[test]`。
//!
//! 替身实现 `ToolRuntimeService` 需要的后端接口。与真实运行时有一处有意的差别：
//! 真实运行时的 `prepare` 在返回待执行调用之前就让调用等待放行，替身的 `prepare`
//! 立即返回，放行完全由测试通过 `invoke` 之后的信号控制。
//!
//! 只实现了工具调用路径（准备、查询执行模式和执行）；其余操作一旦被调用就直接 panic。

// 每个测试目标各自引入这个文件，一个目标只会用到其中一部分能力。
#![allow(dead_code)]

use cordis_plugin_sdk::{
    InjectSpec, PluginRunContext, Runtime, ServicePublication, sdk::FunctionPlugin,
};
use std::{
    collections::BTreeMap,
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use tool_execution_contracts::*;

/// 替身里可并行工具的名字。
pub const FAST: &str = "fast";
/// 替身里另一个可并行工具的名字。
pub const SLOW: &str = "slow";
/// 替身里独占工具的名字。
pub const SOLO: &str = "solo";
/// 替身里按调用参数给出不同执行模式的工具的名字。
pub const MIXED: &str = "mixed";

/// 调用参数里指定执行模式的字段名；只有 `mixed` 工具读取它。
const MODE_ARGUMENT: &str = "mode";
/// `mode` 参数的这个取值表示这次调用必须独占执行。
const EXCLUSIVE_ARGUMENT: &str = "exclusive";

/// 替身提供的一个工具：名字、默认执行模式，以及是否按调用参数决定模式。
#[derive(Clone, Copy)]
struct ToolSpec {
    /// 工具的规范化名字。
    name: &'static str,
    /// 调用参数没有指定模式时使用的执行模式。
    default_mode: ToolExecutionMode,
    /// 为真时按调用参数里的 `mode` 字段决定执行模式。
    mode_per_call: bool,
}

/// 替身提供的工具。
const TOOLS: [ToolSpec; 4] = [
    ToolSpec {
        name: FAST,
        default_mode: ToolExecutionMode::Parallel,
        mode_per_call: false,
    },
    ToolSpec {
        name: SLOW,
        default_mode: ToolExecutionMode::Parallel,
        mode_per_call: false,
    },
    ToolSpec {
        name: SOLO,
        default_mode: ToolExecutionMode::Exclusive,
        mode_per_call: false,
    },
    ToolSpec {
        name: MIXED,
        default_mode: ToolExecutionMode::Parallel,
        mode_per_call: true,
    },
];

/// 一次工具调用的身份：模型给出的调用标识、工具名和参数。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallRecord {
    /// 模型给出的调用标识。
    pub id: String,
    /// 被调用的工具名。
    pub name: String,
    /// 模型给出的调用参数。
    pub arguments: serde_json::Value,
}

/// 工具调用在替身里的经过。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallEvent {
    /// 替身收到了一次 `prepare` 并返回了待执行的调用。
    Prepared,
    /// 替身在一次 `prepare` 里直接返回了已经确定的结果，这个调用不再经过 `invoke`。
    Settled,
    /// 替身收到了一次 `invoke`；这时它的准备已经返回，工具体可能还没有开始执行。
    Invoked,
    /// 替身收到了一次 `invoke`，工具体开始执行。
    Started,
    /// 工具体执行结束，替身即将返回结果。
    Ended,
}

/// 一次调用收到的调用背景里与事件归属有关的字段。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallOrigin {
    pub session_id: Option<String>,
    pub turn_id: Option<String>,
    pub agent_instance_id: Option<String>,
    pub tool_message_id: Option<String>,
}

/// 替身默认给出的成功文字：工具名加上调用标识。
fn default_text(call: &CallRecord) -> String {
    format!("{}:{}", call.name, call.id)
}

/// 替身返回给 Loop 的准备凭据的绑定部分；`invoke` 和 `execution_mode` 靠它找回原始调用。
#[derive(Clone)]
struct Binding {
    /// 这次准备对应的调用。
    call: CallRecord,
    /// 为真表示这份凭据已经被执行过；同一个凭据只能执行一次，克隆的凭据指向同一次调用。
    invoked: Arc<AtomicBool>,
}

/// 替身的共享状态：事件日志、放行信号和各项按调用或全局的设置。
struct State {
    /// 事件日志：每一项是一次调用经过，按发生顺序。
    events: Mutex<Vec<(String, CallEvent, Option<String>)>>,
    /// 每个调用各自的放行信号，按调用标识索引。
    gates: Mutex<BTreeMap<String, Arc<tokio::sync::Notify>>>,
    /// 测试为每个调用指定的失败说明，按调用标识索引；没有指定的调用成功并返回默认文字。
    failures: Mutex<BTreeMap<String, String>>,
    /// 测试指定在准备阶段就被拒绝的调用，按调用标识索引，值是拒绝原因。
    rejected: Mutex<BTreeMap<String, String>>,
    /// 为真时后端对每次 `prepare` 都返回“运行时不可用”的错误。
    ///
    /// 这是运行时后端对这一次调用返回不可用，只影响这一个调用。它与“服务被撤下”不是
    /// 同一种情况：服务被撤下后 Loop 查找服务就失败，根本不会发起调用（见
    /// [`PublishedTools::withdraw`]）。
    unavailable: AtomicBool,
    /// 替身收到 `prepare` 的次数；后端返回不可用时准备请求同样会被计数。
    preparations: std::sync::atomic::AtomicUsize,
    /// 为真时 `execution_mode` 对所有调用返回错误，模拟模式查询出错。
    mode_query_fails: AtomicBool,
    /// 被停住的准备，按调用标识索引；为真表示这次准备停在“已记录、尚未返回”处。
    preparation_holds: Mutex<BTreeMap<String, Arc<AtomicBool>>>,
    /// 停住的准备等待的继续信号，按调用标识索引。
    preparation_resumes: Mutex<BTreeMap<String, Arc<tokio::sync::Notify>>>,
    /// 被停住的执行，按调用标识索引；为真表示这次执行停在“已收到、尚未开始”处。
    invoke_holds: Mutex<BTreeMap<String, Arc<AtomicBool>>>,
    /// 停住的执行等待的继续信号，按调用标识索引。
    invoke_resumes: Mutex<BTreeMap<String, Arc<tokio::sync::Notify>>>,
    /// 每个调用收到的调用背景，按调用标识索引。
    origins: Mutex<BTreeMap<String, CallOrigin>>,

    /// 执行时不响应取消令牌的调用，按调用标识索引；为真表示这次执行只等待放行。
    cancellation_ignored: Mutex<BTreeMap<String, Arc<AtomicBool>>>,
}

/// 工具运行时替身；克隆共享同一份状态。
#[derive(Clone)]
pub struct FakeToolRuntime {
    /// 替身的共享状态。
    state: Arc<State>,
}

impl Default for FakeToolRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeToolRuntime {
    /// 创建不含任何待执行调用的替身。
    pub fn new() -> Self {
        Self {
            state: Arc::new(State {
                events: Mutex::new(Vec::new()),
                gates: Mutex::new(BTreeMap::new()),
                failures: Mutex::new(BTreeMap::new()),
                rejected: Mutex::new(BTreeMap::new()),
                unavailable: AtomicBool::new(false),
                preparations: std::sync::atomic::AtomicUsize::new(0),
                mode_query_fails: AtomicBool::new(false),
                preparation_holds: Mutex::new(BTreeMap::new()),
                preparation_resumes: Mutex::new(BTreeMap::new()),
                invoke_holds: Mutex::new(BTreeMap::new()),
                invoke_resumes: Mutex::new(BTreeMap::new()),
                cancellation_ignored: Mutex::new(BTreeMap::new()),
                origins: Mutex::new(BTreeMap::new()),
            }),
        }
    }

    /// 按发生顺序返回调用经过；每一项是调用标识和它的经过。
    pub fn events(&self) -> Vec<(String, CallEvent)> {
        self.state
            .events
            .lock()
            .unwrap()
            .iter()
            .map(|(id, event, _)| (id.clone(), *event))
            .collect()
    }

    /// 准备、调用和异步放行后各自观察到的活动 span。
    pub fn observed_spans(&self) -> Vec<Option<String>> {
        self.state
            .events
            .lock()
            .unwrap()
            .iter()
            .map(|(_, _, span)| span.clone())
            .collect()
    }

    /// 返回已准备的调用标识，按准备发生的顺序。
    pub fn prepared_ids(&self) -> Vec<String> {
        self.ids_of(CallEvent::Prepared)
    }

    /// 返回已开始的调用标识，按开始发生的顺序。
    pub fn started_ids(&self) -> Vec<String> {
        self.ids_of(CallEvent::Started)
    }

    /// 返回已结束的调用标识，按结束发生的顺序。
    pub fn ended_ids(&self) -> Vec<String> {
        self.ids_of(CallEvent::Ended)
    }

    /// 返回某个调用收到的调用背景。
    pub fn origin(&self, id: &str) -> Option<CallOrigin> {
        self.state.origins.lock().unwrap().get(id).cloned()
    }

    /// 返回已收到执行的调用标识，按发生的顺序；一个调用收到执行，说明它的准备已经返回。
    pub fn invoked_ids(&self) -> Vec<String> {
        self.ids_of(CallEvent::Invoked)
    }

    /// 返回替身收到 `prepare` 的次数，包括后端返回不可用的那些准备请求。
    pub fn preparations(&self) -> usize {
        self.state.preparations.load(Ordering::SeqCst)
    }

    /// 返回一个调用在替身里的全部经过，按发生顺序。
    pub fn events_of(&self, id: &str) -> Vec<CallEvent> {
        self.events()
            .into_iter()
            .filter(|(seen, _)| seen == id)
            .map(|(_, kind)| kind)
            .collect()
    }

    /// 返回某种经过的调用标识序列。
    fn ids_of(&self, event: CallEvent) -> Vec<String> {
        self.events()
            .into_iter()
            .filter(|(_, kind)| *kind == event)
            .map(|(id, _)| id)
            .collect()
    }

    /// 放行一个调用；该调用尚未开始时，放行在它开始等待之后生效。
    pub fn release(&self, id: &str) {
        self.gate(id).notify_one();
    }

    /// 让一个调用在准备阶段就被拒绝，拒绝原因由测试指定；工具体不会执行。
    pub fn reject_during_preparation(&self, id: &str, reason: &str) {
        self.state
            .rejected
            .lock()
            .unwrap()
            .insert(id.to_owned(), reason.to_owned());
    }

    /// 让一个调用在放行之后执行失败，说明由测试指定；没有指定的调用成功并返回默认文字。
    pub fn fail_call(&self, id: &str, detail: &str) {
        self.state
            .failures
            .lock()
            .unwrap()
            .insert(id.to_owned(), detail.to_owned());
    }

    /// 让之后的 `prepare` 整体返回“运行时不可用”。
    pub fn fail_preparation(&self) {
        self.state.unavailable.store(true, Ordering::SeqCst);
    }

    /// 让之后所有调用的 `execution_mode` 返回错误。
    pub fn fail_mode_query(&self) {
        self.state.mode_query_fails.store(true, Ordering::SeqCst);
    }

    /// 让一个调用的准备停在“已记录、尚未返回”处，直到测试放行这次准备。
    ///
    /// 用来稳定地制造“调用已经准备好、还没有开始执行”的时点：此时另一个调用可以已经
    /// 准备好，而整批还没有开始执行。
    pub fn hold_preparation(&self, id: &str) {
        self.preparation_gate(id).store(true, Ordering::SeqCst);
    }

    /// 放行一次被停住的准备。
    pub fn resume_preparation(&self, id: &str) {
        self.preparation_gate(id).store(false, Ordering::SeqCst);
        self.preparation_signal(id).notify_one();
    }

    /// 让一个调用的执行停在“已收到 `invoke`、尚未开始”处，直到测试放行这次执行。
    ///
    /// 用来稳定地制造“整批的准备都已返回、还没有任何调用开始执行”的时点：调用已经交给
    /// 替身执行，但替身还没有记录“已开始”，工具体没有运行。
    pub fn hold_invocation(&self, id: &str) {
        self.invocation_gate(id).store(true, Ordering::SeqCst);
    }

    /// 让一个调用的执行不响应运行的取消令牌：它只等待 [`Self::release`]，不放行就一直
    /// 不返回。
    ///
    /// 用来证明循环在运行被取消后自己放弃等待，而不是靠工具运行时自行按取消结算。
    pub fn ignore_cancellation(&self, id: &str) {
        self.cancellation_flag(id).store(true, Ordering::SeqCst);
    }

    /// 取一个调用“执行时不响应取消”的标记；该调用还没有标记时新建一个。
    fn cancellation_flag(&self, id: &str) -> Arc<AtomicBool> {
        Arc::clone(
            self.state
                .cancellation_ignored
                .lock()
                .unwrap()
                .entry(id.to_owned())
                .or_default(),
        )
    }

    /// 放行一次被停住的执行。
    pub fn resume_invocation(&self, id: &str) {
        self.invocation_gate(id).store(false, Ordering::SeqCst);
        self.invocation_signal(id).notify_one();
    }

    /// 取一个调用“执行是否被停住”的标记；该调用还没有标记时新建一个。
    fn invocation_gate(&self, id: &str) -> Arc<AtomicBool> {
        Arc::clone(
            self.state
                .invoke_holds
                .lock()
                .unwrap()
                .entry(id.to_owned())
                .or_default(),
        )
    }

    /// 取一个调用“执行可以继续”的信号；该调用还没有信号时新建一个。
    fn invocation_signal(&self, id: &str) -> Arc<tokio::sync::Notify> {
        Arc::clone(
            self.state
                .invoke_resumes
                .lock()
                .unwrap()
                .entry(id.to_owned())
                .or_default(),
        )
    }

    /// 一次执行被停住时，等到测试放行它。
    async fn wait_for_invocation_resume(&self, id: &str) {
        let signal = self.invocation_signal(id);
        loop {
            // 先创建等待再读取标记：放行发生在读取之后时，通知不会丢失。
            let notified = signal.notified();
            if !self.invocation_gate(id).load(Ordering::SeqCst) {
                return;
            }
            notified.await;
        }
    }

    /// 取一个调用“准备是否被停住”的标记；该调用还没有标记时新建一个。
    fn preparation_gate(&self, id: &str) -> Arc<AtomicBool> {
        Arc::clone(
            self.state
                .preparation_holds
                .lock()
                .unwrap()
                .entry(id.to_owned())
                .or_default(),
        )
    }

    /// 取一个调用“准备可以继续”的信号；该调用还没有信号时新建一个。
    fn preparation_signal(&self, id: &str) -> Arc<tokio::sync::Notify> {
        Arc::clone(
            self.state
                .preparation_resumes
                .lock()
                .unwrap()
                .entry(id.to_owned())
                .or_default(),
        )
    }

    /// 一次准备被停住时，等到测试放行它。
    async fn wait_for_preparation_resume(&self, id: &str) {
        let signal = self.preparation_signal(id);
        loop {
            // 先重新读取标记再等待：放行发生在读取之后时，通知不会丢失。
            let notified = signal.notified();
            if !self.preparation_gate(id).load(Ordering::SeqCst) {
                return;
            }
            notified.await;
        }
    }

    /// 取一个调用的放行信号；该调用还没有信号时新建一个。
    fn gate(&self, id: &str) -> Arc<tokio::sync::Notify> {
        Arc::clone(
            self.state
                .gates
                .lock()
                .unwrap()
                .entry(id.to_owned())
                .or_default(),
        )
    }

    /// 记录一次调用经过。
    fn record(&self, id: &str, event: CallEvent) {
        self.state.events.lock().unwrap().push((
            id.to_owned(),
            event,
            agent_observation::current_context().map(|ctx| ctx.span_id().to_owned()),
        ));
    }
}

/// 把替身包装成可以发布到 Cordis 的工具运行时服务。
pub fn tool_runtime_service(fake: &FakeToolRuntime) -> ToolRuntimeService {
    ToolRuntimeService::new(Arc::new(fake.clone()))
}

/// 已发布的工具运行时服务；测试可以通过它撤下这个服务。
#[derive(Clone)]
pub struct PublishedTools {
    /// 发布句柄；清空服务的值需要可变引用，而测试要在运行期间调用它，所以放在锁里。
    publication: Arc<Mutex<Option<ServicePublication<ToolRuntimeService>>>>,
}

impl PublishedTools {
    /// 撤下已经发布的工具运行时服务。
    ///
    /// 做法是保留发布句柄并清空它的值。撤下之后 Loop 查找服务失败，不会再发起服务调用：
    /// 这与让后端对某一次调用返回不可用是两种不同的情况。这里不等待正在进行的调用，
    /// 所以可以在批次进行中使用。
    pub fn withdraw(&self) {
        let mut publication = self.publication.lock().unwrap();
        let taken = publication.take();
        taken.unwrap().set(None).unwrap();
    }
}

/// 把替身作为工具运行时服务发布到宿主。
pub async fn publish_tools(runtime: &Runtime, fake: &FakeToolRuntime) {
    publish_withdrawable_tools(runtime, fake).await;
}

/// 把替身作为工具运行时服务发布到宿主，并返回可以撤下它的句柄。
pub async fn publish_withdrawable_tools(
    runtime: &Runtime,
    fake: &FakeToolRuntime,
) -> PublishedTools {
    let (send, receive) = tokio::sync::oneshot::channel();
    let send = Mutex::new(Some(send));
    runtime
        .context()
        .plugin(
            FunctionPlugin::new(
                "test.tool-runtime-provider",
                move |ctx: PluginRunContext, service: Arc<ToolRuntimeService>| {
                    let publication = ctx.provide(service).unwrap();
                    send.lock()
                        .unwrap()
                        .take()
                        .unwrap()
                        .send(publication)
                        .ok()
                        .unwrap();
                    async { Ok::<_, Infallible>(()) }
                },
            )
            .inject(InjectSpec::none()),
            tool_runtime_service(fake),
        )
        .await
        .unwrap();
    let publication = receive.await.unwrap();
    PublishedTools {
        publication: Arc::new(Mutex::new(Some(publication))),
    }
}

/// 解析一个调用的执行模式：`mixed` 工具按调用参数决定，其余工具使用注册时声明的模式。
fn resolve_mode(spec: ToolSpec, arguments: &serde_json::Value) -> ToolExecutionMode {
    if !spec.mode_per_call {
        return spec.default_mode;
    }
    let exclusive = arguments
        .get(MODE_ARGUMENT)
        .and_then(serde_json::Value::as_str)
        == Some(EXCLUSIVE_ARGUMENT);
    if exclusive {
        ToolExecutionMode::Exclusive
    } else {
        ToolExecutionMode::Parallel
    }
}

/// 按工具名找到替身提供的工具。
fn tool_spec(name: &ToolName) -> Option<ToolSpec> {
    TOOLS
        .iter()
        .copied()
        .find(|tool| tool.name == name.as_str())
}

/// 由一次调用记录构造契约里的工具调用。
fn tool_call(call: &CallRecord) -> ToolCall {
    ToolCall {
        call_id: core_contracts::ToolCallId::new(call.id.clone()),
        name: ToolName::new(call.name.clone()).unwrap(),
        arguments: call.arguments.clone(),
    }
}

/// 由一次调用构造工具调用的终态结果。
fn invocation_result(
    call: &CallRecord,
    access: &ToolAccessPolicy,
    outcome: Result<ToolOutcome, ToolRuntimeError>,
    execution: ToolExecutionState,
) -> Arc<ToolInvocationResult> {
    Arc::new(ToolInvocationResult::new(
        Arc::new(tool_call(call)),
        access.caller().reference(),
        Some(Arc::new(call.arguments.clone())),
        None,
        outcome,
        execution,
    ))
}

/// 准备凭据的下一个编号；每份凭据各不相同。
fn next_generation() -> usize {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    NEXT.fetch_add(1, Ordering::SeqCst)
}

/// 一次准备在替身里的展示信息；Loop 不读取它，这里只填上契约要求的必填字段。
fn tool_info(call: &CallRecord) -> Arc<ToolInfo> {
    Arc::new(ToolInfo {
        scope: ToolAuthority::new().root_scope(),
        schema: ToolSchema {
            name: ToolName::new(call.name.clone()).unwrap(),
            description: "test tool".into(),
            input_schema: serde_json::json!({ "type": "object" }),
        },
        aliases: Vec::new(),
        source: ToolSourceId::new("test").unwrap(),
        owner: ToolRegistrationOwner::new(),
        generation: next_generation() as u64,
        display_order: 0,
        required_capabilities: Vec::new(),
        effect: ToolEffect::ReadOnly,
        subject_path: None,
    })
}

impl FakeToolRuntime {
    /// 运行已取消时返回取消结局；与真实运行时一致，已取消时工具体不会执行。
    fn cancelled_outcome(
        request: &core_contracts::CallContext,
    ) -> Option<Result<ToolOutcome, ToolRuntimeError>> {
        request
            .cancellation_token
            .is_cancelled()
            .then_some(Err(ToolRuntimeError::Cancelled))
    }

    /// 测试为这个调用指定的结局；没有指定时成功并返回默认文字。
    fn configured_outcome(&self, call: &CallRecord) -> Result<ToolOutcome, ToolRuntimeError> {
        match self.state.failures.lock().unwrap().get(&call.id).cloned() {
            None => Ok(ToolOutcome::Completed(ToolResult::text(default_text(call)))),
            Some(detail) => Err(ToolRuntimeError::Execution { detail }),
        }
    }
}

impl ToolGateway for FakeToolRuntime {
    /// 准备一次调用：立即返回待执行的调用，或者一个在准备阶段就已确定的结果。
    fn prepare<'a>(
        &'a self,
        call: ToolCall,
        context: ToolCallContext,
    ) -> ToolPreparationFuture<'a> {
        Box::pin(async move {
            // 与实际网关一致，延迟策略需在准备阶段解析，不能直接读取未解析的 access。
            let context = if context.resolved().is_none() {
                let authority = ToolAuthority::new();
                let session = context
                    .request()
                    .session_id
                    .clone()
                    .expect("deferred access requires session");
                let caller = authority.caller("test-agent".into(), session, vec![])?;
                let policy = ToolAccessPolicy::new(
                    caller,
                    authority.root_scope(),
                    Some([call.name.clone()].into()),
                    Default::default(),
                )?;
                context.with_access(policy)
            } else {
                context
            };
            self.state.preparations.fetch_add(1, Ordering::SeqCst);
            if self.state.unavailable.load(Ordering::SeqCst) {
                return Err(ToolRuntimeError::Unavailable);
            }
            let record = CallRecord {
                id: call.call_id.to_string(),
                name: call.name.as_str().to_owned(),
                arguments: call.arguments.clone(),
            };
            self.record(&record.id, CallEvent::Prepared);
            self.state.origins.lock().unwrap().insert(
                record.id.clone(),
                CallOrigin {
                    session_id: context
                        .request()
                        .session_id
                        .clone()
                        .map(|id| id.to_string()),
                    turn_id: context.request().turn_id.clone().map(|id| id.to_string()),
                    agent_instance_id: context.request().agent_instance_id.clone(),
                    tool_message_id: context.request().tool_message_id.clone(),
                },
            );
            // 测试可以停住这次准备，制造“已经准备好、还没有交给 Loop”的时点。
            if self.preparation_gate(&record.id).load(Ordering::SeqCst) {
                self.wait_for_preparation_resume(&record.id).await;
            }
            // 与真实运行时一致：运行已取消时准备直接结束，调用没有启动，工具体不会执行。
            if let Some(outcome) = Self::cancelled_outcome(context.request()) {
                self.record(&record.id, CallEvent::Settled);
                return Ok(ToolPreparation::Finished(invocation_result(
                    &record,
                    context.access(),
                    outcome,
                    ToolExecutionState::NotStarted,
                )));
            }
            let rejection = self.state.rejected.lock().unwrap().get(&record.id).cloned();
            if let Some(reason) = rejection {
                self.record(&record.id, CallEvent::Settled);
                return Ok(ToolPreparation::Finished(invocation_result(
                    &record,
                    context.access(),
                    Ok(ToolOutcome::Denied { reason, code: None }),
                    ToolExecutionState::NotStarted,
                )));
            }
            // 替身不认识的工具与真实运行时一致：准备阶段就结束，没有待执行的调用。
            let mode = match tool_spec(&call.name) {
                Some(spec) => resolve_mode(spec, &record.arguments),
                None => {
                    self.record(&record.id, CallEvent::Settled);
                    return Ok(ToolPreparation::Finished(invocation_result(
                        &record,
                        context.access(),
                        Err(ToolRuntimeError::NotFound { name: call.name }),
                        ToolExecutionState::NotStarted,
                    )));
                }
            };
            let data = Arc::new(ToolPreparedData::new(
                Arc::new(call),
                Arc::new(record.arguments.clone()),
                context,
                tool_info(&record),
                mode,
            ));
            let binding = Binding {
                call: record,
                invoked: Arc::new(AtomicBool::new(false)),
            };
            Ok(ToolPreparation::Ready(ToolPreparedCall::new(data, binding)))
        })
    }

    /// 查询一次准备调用的执行模式；测试可以让它出错。
    fn execution_mode(
        &self,
        prepared: &ToolPreparedCall,
    ) -> Result<ToolExecutionMode, ToolRuntimeError> {
        if self.state.mode_query_fails.load(Ordering::SeqCst) {
            return Err(ToolRuntimeError::Unavailable);
        }
        if prepared.binding::<Binding>().is_none() {
            return Err(ToolRuntimeError::InvalidPreparation);
        }
        Ok(prepared.data().mode())
    }

    /// 执行一次已准备的调用：等待测试放行，然后返回测试指定的结局。
    fn invoke<'a>(
        &'a self,
        prepared: ToolPreparedCall,
    ) -> ToolRuntimeFuture<'a, Arc<ToolInvocationResult>> {
        Box::pin(async move {
            let Some(binding) = prepared.binding::<Binding>().cloned() else {
                return Err(ToolRuntimeError::InvalidPreparation);
            };
            // 与契约一致：同一个凭据只能执行一次。
            if binding.invoked.swap(true, Ordering::SeqCst) {
                return Err(ToolRuntimeError::InvalidPreparation);
            }
            let call = binding.call;
            let request = prepared.data().context().request().clone();
            let access = prepared.data().context().access().clone();
            self.record(&call.id, CallEvent::Invoked);
            // 测试可以停住这次执行，制造“整批的准备都已返回、还没有任何调用开始执行”的时点。
            if self.invocation_gate(&call.id).load(Ordering::SeqCst) {
                self.wait_for_invocation_resume(&call.id).await;
            }
            // 与真实运行时一致：放行之前先读取运行的取消令牌，已取消时工具体不执行。
            // 测试指定不响应取消的调用是例外：它只等待放行。
            let ignores_cancellation = self.cancellation_flag(&call.id).load(Ordering::SeqCst);
            let cancelled = (!ignores_cancellation)
                .then(|| Self::cancelled_outcome(&request))
                .flatten();
            if let Some(outcome) = cancelled {
                return Ok(invocation_result(
                    &call,
                    &access,
                    outcome,
                    ToolExecutionState::NotStarted,
                ));
            }
            self.record(&call.id, CallEvent::Started);
            let gate = self.gate(&call.id);
            if ignores_cancellation {
                gate.notified().await;
            } else {
                tokio::select! {
                    biased;
                    () = request.cancellation_token.cancelled() => (),
                    () = gate.notified() => (),
                }
            }
            let outcome = match Self::cancelled_outcome(&request) {
                Some(outcome) if !ignores_cancellation => outcome,
                _ => self.configured_outcome(&call),
            };
            self.record(&call.id, CallEvent::Ended);
            Ok(invocation_result(
                &call,
                &access,
                outcome,
                ToolExecutionState::Returned,
            ))
        })
    }

    /// 替身不产生派发前的拒绝结果；Loop 不调用这个入口。
    fn reject<'a>(
        &'a self,
        _: ToolCall,
        _: ToolCallContext,
        error: ToolRuntimeError,
    ) -> ToolRuntimeFuture<'a, Arc<ToolInvocationResult>> {
        Box::pin(async move { Err(error) })
    }
}

impl ToolCatalog for FakeToolRuntime {
    fn register(
        &self,
        _: &ScopeKey,
        _: ToolDefinition,
        _: ToolRegistrationOptions,
    ) -> Result<ToolRegistration, ToolRuntimeError> {
        unreachable!("the agent loop never registers a tool")
    }

    fn unregister(&self, _: &ToolRegistration) -> Result<bool, ToolRuntimeError> {
        unreachable!("the agent loop never unregisters a tool")
    }

    fn schemas(&self, _: &ToolSchemaQuery) -> Result<ToolSchemaSnapshot, ToolRuntimeError> {
        unreachable!("tool schemas are provided by the context service")
    }

    fn lookup(
        &self,
        _: &ToolName,
        _: &ToolAccessPolicy,
    ) -> Result<Option<ToolInfo>, ToolRuntimeError> {
        unreachable!("the agent loop never looks up a tool")
    }
}

impl ToolRuntimeBackend for FakeToolRuntime {
    fn drain_registration<'a>(&'a self, _: &'a ToolRegistration) -> ToolRuntimeFuture<'a, ()> {
        unreachable!("the agent loop never drains a registration")
    }

    fn register_guard(
        &self,
        _: ToolGuardBinding,
    ) -> Result<ToolGuardRegistration, ToolRuntimeError> {
        unreachable!("the agent loop never registers a guard")
    }

    fn unregister_guard(&self, _: &ToolGuardRegistration) -> Result<bool, ToolRuntimeError> {
        unreachable!("the agent loop never unregisters a guard")
    }

    fn register_after(
        &self,
        _: ToolAfterBinding,
    ) -> Result<ToolAfterRegistration, ToolRuntimeError> {
        unreachable!("the agent loop never registers an after policy")
    }

    fn unregister_after(&self, _: &ToolAfterRegistration) -> Result<bool, ToolRuntimeError> {
        unreachable!("the agent loop never unregisters an after policy")
    }

    fn drain_after<'a>(&'a self, _: &'a ToolAfterRegistration) -> ToolRuntimeFuture<'a, ()> {
        unreachable!("the agent loop never drains an after policy")
    }

    fn register_rewrite(
        &self,
        _: ToolInputRewriteBinding,
    ) -> Result<ToolInputRewriteRegistration, ToolRuntimeError> {
        unreachable!("the agent loop never registers a rewrite")
    }

    fn unregister_rewrite(
        &self,
        _: &ToolInputRewriteRegistration,
    ) -> Result<bool, ToolRuntimeError> {
        unreachable!("the agent loop never unregisters a rewrite")
    }

    fn register_execution(
        &self,
        _: ToolExecutionBinding,
    ) -> Result<ToolExecutionRegistration, ToolRuntimeError> {
        unreachable!("the agent loop never registers an execution extension")
    }

    fn unregister_execution(
        &self,
        _: &ToolExecutionRegistration,
    ) -> Result<bool, ToolRuntimeError> {
        unreachable!("the agent loop never unregisters an execution extension")
    }

    fn drain_execution<'a>(
        &'a self,
        _: &'a ToolExecutionRegistration,
    ) -> ToolRuntimeFuture<'a, ()> {
        unreachable!("the agent loop never drains an execution extension")
    }

    fn register_ask(&self, _: ToolAskBinding) -> Result<ToolAskRegistration, ToolRuntimeError> {
        unreachable!("the agent loop never registers an ask handler")
    }

    fn unregister_ask(&self, _: &ToolAskRegistration) -> Result<bool, ToolRuntimeError> {
        unreachable!("the agent loop never unregisters an ask handler")
    }

    fn register_before(
        &self,
        _: ToolBeforeBinding,
    ) -> Result<ToolBeforeRegistration, ToolRuntimeError> {
        unreachable!("the agent loop never registers a before policy")
    }

    fn unregister_before(&self, _: &ToolBeforeRegistration) -> Result<bool, ToolRuntimeError> {
        unreachable!("the agent loop never unregisters a before policy")
    }
}
