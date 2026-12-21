//! 脚本执行的集成测试：返回值、代理派发、并发、顺序、日志与错误。

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use codeagent_plugin_execution_plans::workflow::execution::sandbox::{
    AgentDispatcher, AgentRequest, execute,
};
use serde_json::Value;

const META: &str =
    "export const meta = { name: 'demo', description: '演示', phases: [{ title: '执行' }] }\n";

/// 假派发端口：记录请求、模拟耗时并统计最大并发。
struct FakeDispatcher {
    calls: Mutex<Vec<AgentRequest>>,
    running: AtomicUsize,
    max_concurrent: AtomicUsize,
    delay: Duration,
    fail: bool,
}

impl FakeDispatcher {
    fn new(delay: Duration, fail: bool) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            running: AtomicUsize::new(0),
            max_concurrent: AtomicUsize::new(0),
            delay,
            fail,
        })
    }

    fn calls(&self) -> Vec<AgentRequest> {
        self.calls.lock().expect("lock calls").clone()
    }

    fn max_concurrent(&self) -> usize {
        self.max_concurrent.load(Ordering::SeqCst)
    }
}

impl AgentDispatcher for FakeDispatcher {
    fn dispatch(&self, request: AgentRequest) -> Result<Value, String> {
        self.calls.lock().expect("lock calls").push(request.clone());
        let current = self.running.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_concurrent.fetch_max(current, Ordering::SeqCst);
        std::thread::sleep(self.delay);
        self.running.fetch_sub(1, Ordering::SeqCst);
        if self.fail {
            return Err("dispatch failed".to_owned());
        }
        Ok(Value::String(request.prompt))
    }
}

fn run(
    body: &str,
) -> (
    Arc<FakeDispatcher>,
    Result<
        codeagent_plugin_execution_plans::workflow::execution::sandbox::ExecutionOutcome,
        codeagent_plugin_execution_plans::workflow::execution::sandbox::ExecutionError,
    >,
) {
    let dispatcher = FakeDispatcher::new(Duration::ZERO, false);
    let source = format!("{META}{body}");
    let outcome = execute(&source, dispatcher.clone());
    (dispatcher, outcome)
}

#[test]
fn returns_the_script_value() {
    let (_dispatcher, outcome) = run("return { ok: true, count: 2 }");
    let outcome = outcome.expect("script result");
    assert_eq!(
        outcome.result,
        serde_json::json!({ "ok": true, "count": 2 })
    );
    assert_eq!(outcome.agent_calls, 0);
}

#[test]
fn agent_result_is_returned_to_the_script() {
    let (dispatcher, outcome) = run("const value = await agent('hello'); return value");
    let outcome = outcome.expect("script result");
    assert_eq!(outcome.result, Value::String("hello".to_owned()));
    assert_eq!(dispatcher.calls().len(), 1);
    assert_eq!(dispatcher.calls()[0].prompt, "hello");
}

#[test]
fn parallel_dispatches_concurrently() {
    let dispatcher = FakeDispatcher::new(Duration::from_millis(80), false);
    let source = format!(
        "{META}const values = await parallel([() => agent('a'), () => agent('b')]); return values"
    );
    let outcome = execute(&source, dispatcher.clone()).expect("parallel script");
    assert_eq!(
        outcome.result,
        serde_json::json!(["a", "b"]),
        "each branch returns its own result"
    );
    assert!(
        dispatcher.max_concurrent() >= 2,
        "parallel branches must dispatch concurrently, saw {}",
        dispatcher.max_concurrent()
    );
}

#[test]
fn sequential_preserves_call_order() {
    let dispatcher = FakeDispatcher::new(Duration::ZERO, false);
    let source =
        format!("{META}await sequential([() => agent('first'), () => agent('second')]); return 1");
    execute(&source, dispatcher.clone()).expect("sequential script");
    let prompts: Vec<_> = dispatcher
        .calls()
        .into_iter()
        .map(|call| call.prompt)
        .collect();
    assert_eq!(prompts, ["first", "second"]);
}

#[test]
fn logs_are_captured() {
    let (_dispatcher, outcome) = run("log('第一步'); log('第二步'); return 1");
    let outcome = outcome.expect("script result");
    assert_eq!(outcome.logs, ["第一步", "第二步"]);
}

#[test]
fn agent_error_can_be_caught() {
    let dispatcher = FakeDispatcher::new(Duration::ZERO, true);
    let source = format!(
        "{META}try {{ await agent('boom'); return 'unexpected'; }} catch (error) {{ return 'caught'; }}"
    );
    let outcome = execute(&source, dispatcher).expect("script result");
    assert_eq!(outcome.result, Value::String("caught".to_owned()));
}

#[test]
fn parallel_turns_failures_into_null() {
    let dispatcher = FakeDispatcher::new(Duration::ZERO, true);
    let source = format!(
        "{META}const values = await parallel([() => agent('a'), () => agent('b')]); return values"
    );
    let outcome = execute(&source, dispatcher).expect("script result");
    assert_eq!(outcome.result, serde_json::json!([null, null]));
}
