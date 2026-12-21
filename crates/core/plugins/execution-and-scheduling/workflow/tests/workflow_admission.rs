//! 运行级配额与准入的集成测试：总数上限、并发等待与执行器集成。

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use codeagent_plugin_execution_plans::workflow::execution::admission::{
    Admission, AgentLimit, Quota,
};
use codeagent_plugin_execution_plans::workflow::execution::sandbox::{
    AgentDispatcher, AgentRequest, execute_with_quota,
};
use serde_json::Value;

const META: &str =
    "export const meta = { name: 'demo', description: '演示', phases: [{ title: '执行' }] }\n";

/// 假派发端口：统计最大并发并模拟耗时。
struct FakeDispatcher {
    running: AtomicUsize,
    max_concurrent: AtomicUsize,
    delay: Duration,
    calls: Mutex<Vec<String>>,
}

impl FakeDispatcher {
    fn new(delay: Duration) -> Arc<Self> {
        Arc::new(Self {
            running: AtomicUsize::new(0),
            max_concurrent: AtomicUsize::new(0),
            delay,
            calls: Mutex::new(Vec::new()),
        })
    }

    fn max_concurrent(&self) -> usize {
        self.max_concurrent.load(Ordering::SeqCst)
    }

    fn calls(&self) -> usize {
        self.calls.lock().expect("lock calls").len()
    }
}

impl AgentDispatcher for FakeDispatcher {
    fn dispatch(&self, request: AgentRequest) -> Result<Value, String> {
        self.calls
            .lock()
            .expect("lock calls")
            .push(request.prompt.clone());
        let current = self.running.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_concurrent.fetch_max(current, Ordering::SeqCst);
        std::thread::sleep(self.delay);
        self.running.fetch_sub(1, Ordering::SeqCst);
        Ok(Value::String(request.prompt))
    }
}

#[test]
fn default_quota_is_constant_and_clamps_concurrency() {
    let quota = Quota::default();
    assert_eq!(quota.max_agents, 1000);
    assert_eq!(quota.max_concurrency, 10);
    assert_eq!(Quota::new(5, 0).max_concurrency, 1);
}

#[test]
fn agent_limit_rejects_extra_registrations() {
    let admission = Admission::new(Quota::new(1, 10));
    admission.register().expect("first registration");
    assert_eq!(
        admission.register(),
        Err(AgentLimit { limit: 1 }),
        "the total agent limit is a hard cap"
    );
    assert_eq!(admission.issued(), 1);
}

#[test]
fn concurrency_waits_for_a_permit() {
    let admission = Admission::new(Quota::new(10, 1));
    let permit = admission.acquire();
    assert_eq!(admission.running(), 1);

    let waiting = Arc::clone(&admission);
    let acquired = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&acquired);
    let handle = std::thread::spawn(move || {
        let _permit = waiting.acquire();
        flag.store(true, Ordering::SeqCst);
    });
    std::thread::sleep(Duration::from_millis(50));
    assert!(!acquired.load(Ordering::SeqCst), "no permit should be free");
    assert_eq!(admission.running(), 1);

    drop(permit);
    handle.join().expect("waiting thread");
    assert!(acquired.load(Ordering::SeqCst));
    assert_eq!(admission.running(), 0);
}

#[test]
fn executor_caps_parallel_branches_to_the_quota() {
    let dispatcher = FakeDispatcher::new(Duration::from_millis(60));
    let source = format!(
        "{META}const values = await parallel([() => agent('a'), () => agent('b'), () => agent('c')]); return values"
    );
    let outcome =
        execute_with_quota(&source, dispatcher.clone(), Quota::new(10, 1)).expect("script result");
    assert_eq!(outcome.agent_calls, 3);
    assert_eq!(
        dispatcher.max_concurrent(),
        1,
        "a single concurrency permit must serialize the dispatches"
    );
}

#[test]
fn executor_rejects_agents_beyond_the_total_limit() {
    let dispatcher = FakeDispatcher::new(Duration::ZERO);
    let source = format!(
        "{META}await agent('a'); try {{ await agent('b'); return 'unexpected'; }} catch (error) {{ return 'limited'; }}"
    );
    let outcome =
        execute_with_quota(&source, dispatcher.clone(), Quota::new(1, 10)).expect("script result");
    assert_eq!(outcome.result, Value::String("limited".to_owned()));
    assert_eq!(
        dispatcher.calls(),
        1,
        "the second agent must never be dispatched"
    );
}
