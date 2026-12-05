//! 验证 Loop 模块的诊断输出走结构化日志：事件以固定 target 发出，级别和事件名符合约定。

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::{LoopFactory, LoopHandle};
use codeagent_plugin_agent_runtime::{DefaultLoopFactory, LOG_TARGET};
use cordis_plugin_sdk::{InjectSpec, Runtime};
use std::sync::{Mutex, OnceLock};
use tracing_subscriber::{Layer, layer::SubscriberExt};

#[path = "support/loop_services.rs"]
mod loop_services;
use loop_services::{final_answer_model, loop_context, model_context};

/// 一条被捕获的日志事件：级别、target、事件名和全部字段。
#[derive(Debug, PartialEq, Eq, Clone)]
struct Event {
    /// 事件级别。
    level: tracing::Level,
    /// 事件 target。
    target: String,
    /// 事件名，即宏的消息文本。
    name: String,
    /// 事件的全部字段，按记录顺序排列；值为 `Debug` 格式的文本。
    fields: Vec<(String, String)>,
}

/// 本测试二进制内捕获到的全部事件；由 [`SERIAL`] 保证同一时刻只有一个用例在读写。
static EVENTS: Mutex<Vec<Event>> = Mutex::new(Vec::new());

/// 把经过的事件追加到 [`EVENTS`] 的最小 layer。
struct Capture;

impl<S: tracing::Subscriber> Layer<S> for Capture {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let mut visitor = Fields(Vec::new());
        event.record(&mut visitor);
        EVENTS.lock().unwrap().push(Event {
            level: *event.metadata().level(),
            target: event.metadata().target().to_owned(),
            name: visitor
                .0
                .iter()
                .find(|(key, _)| key == "message")
                .map(|(_, value)| value.clone())
                .unwrap_or_default(),
            fields: visitor.0,
        });
    }
}

/// 按记录顺序收集事件的全部字段。
struct Fields(Vec<(String, String)>);

impl tracing::field::Visit for Fields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.push((field.name().to_owned(), format!("{value:?}")));
    }
}

/// 为本测试二进制安装捕获 subscriber，整个进程只安装一次。
///
/// Loop 内部会让出执行并在其他任务中继续运行，线程作用域的默认 subscriber 无法覆盖这些位置，
/// 所以这里安装进程级 subscriber；每个测试文件是独立二进制，不影响其他测试。
fn install_capture() {
    static INSTALLED: OnceLock<()> = OnceLock::new();
    INSTALLED.get_or_init(|| {
        tracing::subscriber::set_global_default(tracing_subscriber::registry().with(Capture))
            .expect("the capture subscriber is installed once per test binary");
    });
}

/// 串行化本文件内依赖 [`EVENTS`] 的用例：全局 subscriber 被所有用例共享，
/// 并行运行会让各用例读到彼此的事件。
///
/// 用异步互斥锁：等待的用例会让出工作线程，而不是阻塞它。
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 取走到目前为止捕获到的全部事件，并把缓冲区清空。
fn take_events() -> Vec<Event> {
    std::mem::take(&mut *EVENTS.lock().unwrap())
}

/// 取走捕获到的全部事件的字段列表，事件顺序与发出顺序一致。
fn take_fields() -> Vec<Vec<(String, String)>> {
    take_events()
        .into_iter()
        .map(|event| event.fields)
        .collect()
}

/// 构造一次最小的 Run 输入。
fn input() -> LoopInput {
    LoopInput {
        runtime_id: "rt".into(),
        session_id: "s".into(),
        agent_instance_id: "a".into(),
        submission_id: "sub".into(),
        run_id: "r".into(),
        agent_context: Default::default(),
        prompt: Prompt::text("hello"),
        cancellation: Default::default(),
    }
}

/// SDV for Loop 模型请求阶段的诊断日志
///
/// # Brief
/// 1. 用只返回最终答复的模型运行一次 Run，模型不请求任何工具。
/// 2. 断言事件按阶段顺序发出：每个阶段前后各一条，随后是分片日志和 Run 结束日志。
#[tokio::test]
async fn sdv_loop_runtime_log_emits_structured_events() {
    install_capture();
    let _serial = SERIAL.lock().await;
    let (_runtime, plugin_ctx) = model_context(final_answer_model()).await;
    let handle = DefaultLoopFactory::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap();

    let report = handle.run().await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    let events = take_events();
    let names: Vec<&str> = events.iter().map(|event| event.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "phase_started",
            "phase_finished",
            "phase_started",
            "model_chunk",
            "phase_finished",
            "phase_started",
            "phase_finished",
            "loop_finished",
        ]
    );
    for event in &events {
        assert_eq!(event.target, LOG_TARGET);
        assert_eq!(event.level, tracing::Level::DEBUG);
    }
}

/// SDV for 阶段日志携带阶段名、阶段结果和当前轮次
///
/// # Brief
/// 1. 用只返回最终答复的模型运行一次 Run。
/// 2. 断言每条阶段日志都带有阶段名、轮次标识和轮次摘要；结束日志另带阶段结果。
#[tokio::test]
async fn sdv_loop_runtime_log_phase_events_carry_phase_result_and_current_turn() {
    install_capture();
    let _serial = SERIAL.lock().await;
    let (_runtime, plugin_ctx) = model_context(final_answer_model()).await;
    let handle = DefaultLoopFactory::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap();

    handle.run().await;

    let fields: Vec<Vec<(String, String)>> = take_fields();
    let by_name = |name: &str| -> Vec<&Vec<(String, String)>> {
        fields
            .iter()
            .filter(|event| {
                event
                    .iter()
                    .any(|(key, value)| key == "message" && value == name)
            })
            .collect()
    };
    let started = by_name("phase_started");
    let finished = by_name("phase_finished");
    assert_eq!(started.len(), 3);
    assert_eq!(finished.len(), 3);

    let phases = ["ContextAssembly", "ModelRequest", "ToolExecution"];
    for (events, phase) in started.iter().zip(phases) {
        assert!(events.contains(&("phase".to_owned(), phase.to_owned())));
        assert!(events.contains(&("turn_id".to_owned(), "r/1".to_owned())));
        assert!(events.iter().any(|(key, _)| key == "current_turn"));
        assert!(!events.iter().any(|(key, _)| key == "result"));
    }
    let results = [
        ("ContextAssembly", "Some(Completed)"),
        ("ModelRequest", "Some(Completed)"),
        ("ToolExecution", "Some(NotExecuted)"),
    ];
    for (events, (phase, result)) in finished.iter().zip(results) {
        assert!(events.contains(&("phase".to_owned(), phase.to_owned())));
        assert!(events.contains(&("result".to_owned(), result.to_owned())));
        assert!(events.iter().any(|(key, _)| key == "current_turn"));
    }
}

/// SDV for Loop 查找模型服务失败时的诊断日志
///
/// # Brief
/// 1. 用未声明 `LlmRuntimeService` 的宿主上下文运行一次 Run。
/// 2. 断言捕获到一条 `warn` 级别的查找失败事件，且它出现在 Run 结束事件之前。
#[tokio::test]
async fn sdv_loop_runtime_log_warns_when_model_service_lookup_fails() {
    install_capture();
    let _serial = SERIAL.lock().await;
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (plugin_ctx, _fiber) = loop_context(&runtime, InjectSpec::none()).await;
    let handle = DefaultLoopFactory::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap();

    let report = handle.run().await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    let events = take_events();
    let names: Vec<(&str, tracing::Level)> = events
        .iter()
        .map(|event| (event.name.as_str(), event.level))
        .collect();
    let warn = names
        .iter()
        .position(|(name, _)| *name == "llm_runtime_service_lookup_failed")
        .expect("lookup failure is logged");
    assert_eq!(names[warn].1, tracing::Level::WARN);
    let finish = names
        .iter()
        .position(|(name, _)| *name == "loop_finished")
        .expect("run completion is logged");
    assert!(warn < finish, "the failure is logged before the run ends");
}
