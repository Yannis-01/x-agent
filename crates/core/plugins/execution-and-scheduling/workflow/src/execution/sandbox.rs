//! 脚本执行：在 Boa 沙箱里跑一段已通过合同校验的脚本，经端口同步派发子代理。
//!
//! 设计要点：
//! - 脚本被包进一个 async 函数执行，因此允许顶层 `await`；
//! - `agent()` 由宿主创建 Promise，工作线程调用 [`AgentDispatcher`]，主线程在
//!   事件循环里把结果解回 Promise；`parallel` 先同时创建各分支的代理调用，再等
//!   全部完成，因此分支内的派发是真并发；
//! - `parallel` / `pipeline` 单分支失败得到 `null`，`sequential` 同语义；
//! - `phase` / `log` 由宿主记录，供运行快照使用；`subWorkflow` 暂未实现。

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};

use boa_engine::{
    Context, JsError, JsNativeError, JsResult, JsString, JsValue, NativeFunction, Source,
    builtins::promise::ResolvingFunctions, js_string, object::builtins::JsPromise,
};
use serde_json::Value;

use crate::workflow::execution::admission::{Admission, Quota};
use crate::workflow::execution::schema;
use crate::workflow::runs::resume::{AgentFingerprint, ReusableResult};
use crate::workflow::runs::state::AgentStatus;

/// 一次派发在脚本侧留下的记录。
#[derive(Clone, Debug, PartialEq)]
pub struct AgentRecord {
    /// 派发提示词。
    pub prompt: String,
    /// 派发选项的规范化 JSON。
    pub options_json: String,
    /// 终态：完成或失败。
    pub status: AgentStatus,
    /// 失败原因；成功时为 `None`。
    pub error: Option<String>,
    /// 成功返回值；失败时为 `None`。
    pub value: Option<Value>,
    /// 是否为续跑复用，未派发。
    pub reused: bool,
}

/// 一次阶段变化。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PhaseEvent {
    /// 进入一个阶段。
    Entered(String),
    /// 完成一个阶段。
    Completed(String),
}

/// 嵌套执行一段脚本的请求。
#[derive(Clone, Debug, PartialEq)]
pub struct SubWorkflowRequest {
    /// 被引用脚本的路径。
    pub script_path: String,
    /// 传给子运行的入参。
    pub args: Value,
}

/// 嵌套执行端口；真实实现读脚本、走同一套运行器，测试用假实现。
pub trait SubWorkflowRunner: Send + Sync {
    /// 执行一次子运行并返回结果。
    fn run(&self, request: SubWorkflowRequest) -> Result<Value, String>;
}

/// 执行配置。
#[derive(Clone, Default)]
pub struct ExecutionConfig {
    /// 运行级配额。
    pub quota: Quota,
    /// 当前运行深度；主运行为 0，子运行为 1。
    pub depth: u32,
    /// 嵌套执行端口；未配置时 `subWorkflow` 直接报错。
    pub sub_workflows: Option<Arc<dyn SubWorkflowRunner>>,
    /// `args` 只读入参的 JSON 文本；默认为空串（脚本看到 `null`）。
    pub args_json: String,
    /// 续跑可复用的前缀；按代理调用顺序逐个比对。
    pub reuse: Vec<ReusableResult>,
    /// 本次运行的调用方身份；子代理派发与任务登记都用它。
    pub caller: Option<CallerIdentity>,
}

/// 发起这次运行的调用方身份。
///
/// 工具入口取宿主铸造的可信调用方，HTTP 入口退化为"会话即父身份"。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CallerIdentity {
    /// 发起运行的会话。
    pub session_id: String,
    /// 发起运行的代理；HTTP 入口用会话标识代替。
    pub agent_id: String,
}

impl CallerIdentity {
    /// 用会话与代理标识构造调用方身份。
    pub fn new(session_id: impl Into<String>, agent_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            agent_id: agent_id.into(),
        }
    }
}

/// 派发一次子代理的请求；选项是脚本传入的原始 JSON。
#[derive(Clone, Debug, PartialEq)]
pub struct AgentRequest {
    /// 派发提示词。
    pub prompt: String,
    /// 子代理选项的 JSON 值；未传时为 `Null`。
    pub options: Value,
    /// 本次运行的调用方身份。
    pub caller: Option<CallerIdentity>,
}

/// 子代理派发端口；由装配方接到真实子代理服务，测试用假实现。
///
/// 实现必须是 `Send + Sync`：每次派发在独立线程上执行，以便多个代理真正并发。
pub trait AgentDispatcher: Send + Sync {
    /// 同步派发一次子代理，返回交回脚本的 JSON 结果。
    fn dispatch(&self, request: AgentRequest) -> Result<Value, String>;
}

/// 一次脚本执行的结果。
#[derive(Clone, Debug, PartialEq)]
pub struct ExecutionOutcome {
    /// 脚本返回值（已转成 JSON）。
    pub result: Value,
    /// `log()` 追加的日志。
    pub logs: Vec<String>,
    /// 执行期间派生的代理数。
    pub agent_calls: usize,
    /// 每个代理的终态记录，按结算顺序。
    pub agents: Vec<AgentRecord>,
    /// 阶段进入/完成事件，按发生顺序。
    pub phase_events: Vec<PhaseEvent>,
}

/// 执行失败的原因。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExecutionError {
    /// 脚本执行或解析失败；只保留固定说明。
    Script(String),
    /// 脚本没有收敛：仍有未结算的代理或未完成的 Promise。
    NotSettled,
}

impl std::fmt::Display for ExecutionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Script(message) => write!(formatter, "workflow script failed: {message}"),
            Self::NotSettled => formatter.write_str("workflow script did not settle"),
        }
    }
}

impl std::error::Error for ExecutionError {}

/// 等待结算的一次派发。
enum Pending {
    /// 子代理派发。
    Agent {
        /// Promise 的结算函数。
        resolvers: ResolvingFunctions,
        /// 派发提示词，用于运行记录。
        prompt: String,
        /// 派发选项的规范化 JSON。
        options_json: String,
    },
    /// 嵌套子运行。
    SubWorkflow {
        /// Promise 的结算函数。
        resolvers: ResolvingFunctions,
    },
}

/// 宿主侧的运行态：派发端口、准入台账、待结算 Promise 与日志。
struct Host {
    dispatcher: Arc<dyn AgentDispatcher>,
    admission: Arc<Admission>,
    depth: u32,
    sub_workflows: Option<Arc<dyn SubWorkflowRunner>>,
    args_json: String,
    reuse: Vec<ReusableResult>,
    caller: Option<CallerIdentity>,
    reuse_index: usize,
    reuse_exhausted: bool,
    next_id: u64,
    pending: HashMap<u64, Pending>,
    agents: Vec<AgentRecord>,
    phase_events: Vec<PhaseEvent>,
    sender: Sender<(u64, Result<Value, String>)>,
    receiver: Receiver<(u64, Result<Value, String>)>,
    logs: Vec<String>,
    agent_calls: usize,
    current_phase: String,
}

thread_local! {
    /// 当前线程的宿主运行态；脚本执行期间才存在。
    static HOST: RefCell<Option<Host>> = const { RefCell::new(None) };
}

/// 脚本前缀：Promise 结果与工作流原语。
const PRELUDE: &str = r#"
globalThis.__workflowDone = false;
globalThis.__workflowResult = null;
globalThis.__workflowError = null;
globalThis.args = JSON.parse(__argsJson());
function agent(prompt, options) {
  const text = __agent(String(prompt), JSON.stringify(options === undefined ? null : options));
  return text.then((json) => JSON.parse(json));
}
function subWorkflow(scriptPath, args) {
  const path = typeof scriptPath === 'string' ? scriptPath : (scriptPath && scriptPath.scriptPath);
  return __subWorkflow(String(path), JSON.stringify(args === undefined ? null : args)).then((json) => JSON.parse(json));
}
async function parallel(branches) {
  const list = Array.isArray(branches) ? branches : Array.prototype.slice.call(arguments);
  return Promise.all(list.map(async (branch) => {
    try { return await branch(); } catch (error) { return null; }
  }));
}
async function sequential(steps) {
  const list = Array.isArray(steps) ? steps : Array.prototype.slice.call(arguments);
  const out = [];
  for (const step of list) {
    try { out.push(await step()); } catch (error) { out.push(null); }
  }
  return out;
}
async function pipeline(items, ...stages) {
  return Promise.all(items.map(async (item, index) => {
    let value = item;
    for (const stage of stages) {
      try { value = await stage(value, item, index); } catch (error) { return null; }
    }
    return value;
  }));
}
function phase(title, body) {
  const previous = __phase(String(title));
  if (typeof body === 'function') {
    const out = body();
    if (out && typeof out.then === 'function') {
      return out.finally(() => __phaseRestore(previous));
    }
    __phaseRestore(previous);
    return out;
  }
  return previous;
}
function log(message) { __log(String(message)); }
"#;

/// 执行一段脚本；调用前必须已通过静态合同校验。
pub fn execute(
    source: &str,
    dispatcher: Arc<dyn AgentDispatcher>,
) -> Result<ExecutionOutcome, ExecutionError> {
    execute_with_config(source, dispatcher, ExecutionConfig::default())
}

/// 按显式配额执行一段脚本。
pub fn execute_with_quota(
    source: &str,
    dispatcher: Arc<dyn AgentDispatcher>,
    quota: Quota,
) -> Result<ExecutionOutcome, ExecutionError> {
    execute_with_config(
        source,
        dispatcher,
        ExecutionConfig {
            quota,
            ..ExecutionConfig::default()
        },
    )
}

/// 按完整配置执行一段脚本。
pub fn execute_with_config(
    source: &str,
    dispatcher: Arc<dyn AgentDispatcher>,
    config: ExecutionConfig,
) -> Result<ExecutionOutcome, ExecutionError> {
    let (sender, receiver) = mpsc::channel();
    HOST.with(|host| {
        *host.borrow_mut() = Some(Host {
            dispatcher,
            admission: Admission::new(config.quota),
            depth: config.depth,
            sub_workflows: config.sub_workflows,
            args_json: config.args_json,
            reuse: config.reuse,
            caller: config.caller,
            reuse_index: 0,
            reuse_exhausted: false,
            next_id: 0,
            pending: HashMap::new(),
            agents: Vec::new(),
            phase_events: Vec::new(),
            sender,
            receiver,
            logs: Vec::new(),
            agent_calls: 0,
            current_phase: String::new(),
        });
    });
    let outcome = run_in_context(source);
    HOST.with(|host| *host.borrow_mut() = None);
    outcome
}

/// 建上下文、装原语、跑脚本并驱动事件循环。
fn run_in_context(source: &str) -> Result<ExecutionOutcome, ExecutionError> {
    let mut context = Context::default();
    register(&mut context)?;
    let body = strip_export(source);
    let program = format!(
        "{PRELUDE}\n(async () => {{ {body} }})().then((value) => {{ globalThis.__workflowResult = JSON.stringify(value === undefined ? null : value); globalThis.__workflowDone = true; }}, (error) => {{ globalThis.__workflowError = String(error); globalThis.__workflowDone = true; }});"
    );
    context
        .eval(Source::from_bytes(program.as_bytes()))
        .map_err(|error| ExecutionError::Script(error.to_string()))?;
    drive(&mut context)?;
    collect(&mut context)
}

/// 注册宿主原语。
fn register(context: &mut Context) -> Result<(), ExecutionError> {
    for (name, length, function) in [
        ("__agent", 2_usize, native(agent_native)),
        ("__argsJson", 0, native(args_native)),
        ("__subWorkflow", 2, native(subworkflow_native)),
        ("__log", 1, native(log_native)),
        ("__phase", 1, native(phase_native)),
        ("__phaseRestore", 1, native(phase_restore_native)),
    ] {
        context
            .register_global_builtin_callable(JsString::from(name), length, function)
            .map_err(|error| ExecutionError::Script(error.to_string()))?;
    }
    Ok(())
}

/// 把 `fn` 包成 [`NativeFunction`]，集中一处避免重复写法。
fn native(function: fn(&JsValue, &[JsValue], &mut Context) -> JsResult<JsValue>) -> NativeFunction {
    NativeFunction::from_fn_ptr(function)
}

/// `agent(prompt, options_json)`：建 Promise、起线程派发、返回 Promise。
fn agent_native(_this: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let prompt = string_argument(args, 0);
    let options_text = string_argument(args, 1);
    let options: Value = if options_text.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&options_text).unwrap_or(Value::Null)
    };
    let schema = match options.get("schema") {
        Some(schema) if !schema.is_object() => {
            return Err(JsError::from_native(
                JsNativeError::typ().with_message("agent schema must be an object"),
            ));
        }
        Some(schema) => Some(schema.clone()),
        None => None,
    };
    let options_json = serde_json::to_string(&options).unwrap_or_else(|_| "null".to_owned());
    let reusable = HOST.with(|host| {
        let mut host = host.borrow_mut();
        let host = host.as_mut()?;
        if host.reuse_exhausted {
            return None;
        }
        let entry = host.reuse.get(host.reuse_index)?;
        host.reuse_index += 1;
        let fingerprint =
            AgentFingerprint::new(prompt.clone(), options_json.clone(), host.args_json.clone());
        if entry.fingerprint == fingerprint {
            Some(entry.value.clone())
        } else {
            host.reuse_exhausted = true;
            None
        }
    });
    if let Some(value) = reusable {
        record_agent(
            &prompt,
            &options_json,
            AgentStatus::Completed,
            None,
            Some(value.clone()),
            true,
        );
        let text = serde_json::to_string(&value).map_err(|error| {
            JsError::from_native(JsNativeError::typ().with_message(error.to_string()))
        })?;
        let promise = JsPromise::resolve(JsString::from(text), context)?;
        return Ok(promise.into());
    }
    let admission = HOST.with(|host| {
        host.borrow()
            .as_ref()
            .map(|host| Arc::clone(&host.admission))
    });
    let Some(admission) = admission else {
        return Err(JsError::from_native(
            JsNativeError::typ().with_message("workflow host is not installed"),
        ));
    };
    if let Err(limit) = admission.register() {
        return Err(JsError::from_native(JsNativeError::range().with_message(
            format!("workflow agent limit {} reached", limit.limit),
        )));
    }
    let (promise, resolvers) = JsPromise::new_pending(context);
    let caller = HOST.with(|host| host.borrow().as_ref().and_then(|host| host.caller.clone()));
    let request = AgentRequest {
        prompt,
        options,
        caller,
    };
    let spawned = HOST.with(|host| {
        let mut host = host.borrow_mut();
        let Some(host) = host.as_mut() else {
            return None;
        };
        let id = host.next_id;
        host.next_id += 1;
        host.pending.insert(
            id,
            Pending::Agent {
                resolvers,
                prompt: request.prompt.clone(),
                options_json: options_json.clone(),
            },
        );
        host.agent_calls += 1;
        let dispatcher = Arc::clone(&host.dispatcher);
        let sender = host.sender.clone();
        let admission = Arc::clone(&admission);
        Some(std::thread::spawn(move || {
            // 并发位在 worker 线程上等待，避免阻塞 Boa 主线程。
            let _permit = admission.acquire();
            let outcome = dispatcher.dispatch(request);
            let outcome = match (schema, outcome) {
                (Some(schema), Ok(value)) => schema::validate(&schema, &value)
                    .map(|_| value)
                    .map_err(|error| {
                        format!("schema violation at {}: {}", error.path, error.detail)
                    }),
                (_, outcome) => outcome,
            };
            let _ = sender.send((id, outcome));
        }))
    });
    // 宿主未安装时直接失败，避免脚本永远挂起。
    if spawned.is_none() {
        return Err(JsError::from_native(
            JsNativeError::typ().with_message("workflow host is not installed"),
        ));
    }
    Ok(promise.into())
}

/// `__argsJson()`：返回只读入参的 JSON 文本。
fn args_native(_this: &JsValue, _args: &[JsValue], _context: &mut Context) -> JsResult<JsValue> {
    let args = HOST.with(|host| {
        host.borrow()
            .as_ref()
            .map(|host| host.args_json.clone())
            .filter(|args| !args.is_empty())
            .unwrap_or_else(|| "null".to_owned())
    });
    Ok(JsString::from(args).into())
}

/// `__subWorkflow(path, args_json)`：派生一次子运行（仅一层）。
fn subworkflow_native(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let script_path = string_argument(args, 0);
    let args_text = string_argument(args, 1);
    let args: Value = if args_text.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&args_text).unwrap_or(Value::Null)
    };
    let runner = HOST.with(|host| {
        let host = host.borrow();
        let host = host.as_ref()?;
        if host.depth >= 1 {
            return None;
        }
        host.sub_workflows.as_ref().map(Arc::clone)
    });
    let Some(runner) = runner else {
        return Err(JsError::from_native(JsNativeError::range().with_message(
            "nested workflows are not allowed or not configured here",
        )));
    };
    let (promise, resolvers) = JsPromise::new_pending(context);
    let request = SubWorkflowRequest { script_path, args };
    HOST.with(|host| {
        let mut host = host.borrow_mut();
        let Some(host) = host.as_mut() else {
            return;
        };
        let id = host.next_id;
        host.next_id += 1;
        host.pending.insert(id, Pending::SubWorkflow { resolvers });
        let sender = host.sender.clone();
        std::thread::spawn(move || {
            let outcome = runner.run(request);
            let _ = sender.send((id, outcome));
        });
    });
    Ok(promise.into())
}

/// `log(message)`：追加一条运行日志。
fn log_native(_this: &JsValue, args: &[JsValue], _context: &mut Context) -> JsResult<JsValue> {
    let message = string_argument(args, 0);
    HOST.with(|host| {
        if let Some(host) = host.borrow_mut().as_mut() {
            host.logs.push(message);
        }
    });
    Ok(JsValue::undefined())
}

/// `__phase(title)`：设置当前阶段并返回上一个阶段。
fn phase_native(_this: &JsValue, args: &[JsValue], _context: &mut Context) -> JsResult<JsValue> {
    let title = string_argument(args, 0);
    let previous = HOST.with(|host| {
        let mut host = host.borrow_mut();
        let Some(host) = host.as_mut() else {
            return String::new();
        };
        let previous = host.current_phase.clone();
        if !title.is_empty() && title != previous {
            host.phase_events.push(PhaseEvent::Entered(title.clone()));
        }
        host.current_phase = title;
        previous
    });
    Ok(JsString::from(previous).into())
}

/// `__phaseRestore(previous)`：恢复上一个阶段。
fn phase_restore_native(
    _this: &JsValue,
    args: &[JsValue],
    _context: &mut Context,
) -> JsResult<JsValue> {
    let previous = string_argument(args, 0);
    HOST.with(|host| {
        if let Some(host) = host.borrow_mut().as_mut() {
            if !host.current_phase.is_empty() {
                host.phase_events
                    .push(PhaseEvent::Completed(host.current_phase.clone()));
            }
            host.current_phase = previous;
        }
    });
    Ok(JsValue::undefined())
}

/// 读一个字符串参数；缺失或非字符串时返回空串。
fn string_argument(args: &[JsValue], index: usize) -> String {
    args.get(index)
        .and_then(JsValue::as_string)
        .map(|text| text.to_std_string_escaped())
        .unwrap_or_default()
}

/// 驱动事件循环：跑微任务、把已完成的派发解回 Promise，直到脚本收敛。
fn drive(context: &mut Context) -> Result<(), ExecutionError> {
    loop {
        context
            .run_jobs()
            .map_err(|error| ExecutionError::Script(error.to_string()))?;
        if workflow_done(context)? {
            return Ok(());
        }
        let has_pending = HOST.with(|host| {
            host.borrow()
                .as_ref()
                .is_some_and(|host| !host.pending.is_empty())
        });
        if !has_pending {
            return Err(ExecutionError::NotSettled);
        }
        let received = HOST.with(|host| {
            host.borrow()
                .as_ref()
                .and_then(|host| host.receiver.recv().ok())
        });
        let Some((id, outcome)) = received else {
            return Err(ExecutionError::NotSettled);
        };
        resolve(context, id, outcome)?;
    }
}

/// 把一次派发结果结算到对应的 Promise。
fn resolve(
    context: &mut Context,
    id: u64,
    outcome: Result<Value, String>,
) -> Result<(), ExecutionError> {
    let pending = HOST.with(|host| {
        host.borrow_mut()
            .as_mut()
            .and_then(|host| host.pending.remove(&id))
    });
    let Some(pending) = pending else {
        return Ok(());
    };
    match (pending, outcome) {
        (
            Pending::Agent {
                resolvers,
                prompt,
                options_json,
            },
            Ok(value),
        ) => {
            record_agent(
                &prompt,
                &options_json,
                AgentStatus::Completed,
                None,
                Some(value.clone()),
                false,
            );
            resolve_value(resolvers, value, context)
        }
        (
            Pending::Agent {
                resolvers,
                prompt,
                options_json,
            },
            Err(error),
        ) => {
            record_agent(
                &prompt,
                &options_json,
                AgentStatus::Failed,
                Some(error.clone()),
                None,
                false,
            );
            reject(resolvers, error, context)
        }
        (Pending::SubWorkflow { resolvers }, Ok(value)) => resolve_value(resolvers, value, context),
        (Pending::SubWorkflow { resolvers }, Err(error)) => reject(resolvers, error, context),
    }
}

/// 用 JSON 文本兑现一个 Promise。
fn resolve_value(
    resolvers: ResolvingFunctions,
    value: Value,
    context: &mut Context,
) -> Result<(), ExecutionError> {
    let text =
        serde_json::to_string(&value).map_err(|error| ExecutionError::Script(error.to_string()))?;
    resolvers
        .resolve
        .call(
            &JsValue::undefined(),
            &[JsString::from(text).into()],
            context,
        )
        .map(|_| ())
        .map_err(|error| ExecutionError::Script(error.to_string()))
}

/// 拒绝一个 Promise。
fn reject(
    resolvers: ResolvingFunctions,
    error: String,
    context: &mut Context,
) -> Result<(), ExecutionError> {
    resolvers
        .reject
        .call(
            &JsValue::undefined(),
            &[JsString::from(error).into()],
            context,
        )
        .map(|_| ())
        .map_err(|error| ExecutionError::Script(error.to_string()))
}

/// 把一次派发的终态追加到本次运行的代理记录。
fn record_agent(
    prompt: &str,
    options_json: &str,
    status: AgentStatus,
    error: Option<String>,
    value: Option<Value>,
    reused: bool,
) {
    HOST.with(|host| {
        if let Some(host) = host.borrow_mut().as_mut() {
            host.agents.push(AgentRecord {
                prompt: prompt.to_owned(),
                options_json: options_json.to_owned(),
                status,
                error,
                value,
                reused,
            });
        }
    });
}

/// 读全局收敛标记。
fn workflow_done(context: &mut Context) -> Result<bool, ExecutionError> {
    let value = context
        .global_object()
        .get(js_string!("__workflowDone"), context)
        .map_err(|error| ExecutionError::Script(error.to_string()))?;
    Ok(value.to_boolean())
}

/// 读回脚本结果与日志。
fn collect(context: &mut Context) -> Result<ExecutionOutcome, ExecutionError> {
    let global = context.global_object();
    let error = global
        .get(js_string!("__workflowError"), context)
        .map_err(|error| ExecutionError::Script(error.to_string()))?;
    if !error.is_undefined() && !error.is_null() {
        return Err(ExecutionError::Script(
            error
                .to_string(context)
                .map_err(|error| ExecutionError::Script(error.to_string()))?
                .to_std_string_escaped(),
        ));
    }
    let result = global
        .get(js_string!("__workflowResult"), context)
        .map_err(|error| ExecutionError::Script(error.to_string()))?;
    let text = result
        .as_string()
        .map(|text| text.to_std_string_escaped())
        .unwrap_or_else(|| "null".to_owned());
    let result: Value =
        serde_json::from_str(&text).map_err(|error| ExecutionError::Script(error.to_string()))?;
    let (logs, agent_calls, agents, phase_events) = HOST.with(|host| {
        let host = host.borrow();
        let host = host.as_ref();
        (
            host.map(|host| host.logs.clone()).unwrap_or_default(),
            host.map(|host| host.agent_calls).unwrap_or_default(),
            host.map(|host| host.agents.clone()).unwrap_or_default(),
            host.map(|host| host.phase_events.clone())
                .unwrap_or_default(),
        )
    });
    Ok(ExecutionOutcome {
        result,
        logs,
        agent_calls,
        agents,
        phase_events,
    })
}

/// 去掉脚本第一条语句前的 `export` 关键字（校验已保证它属于 meta）。
fn strip_export(source: &str) -> String {
    match source.find("export ") {
        Some(position) => {
            let mut stripped = String::with_capacity(source.len());
            stripped.push_str(&source[..position]);
            stripped.push_str(&source[position + "export ".len()..]);
            stripped
        }
        None => source.to_owned(),
    }
}
