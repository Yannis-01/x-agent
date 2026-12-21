//! 嵌套子运行（`subWorkflow`）的集成测试：一层限制与端口行为。

use std::sync::Arc;
use std::sync::Mutex;

use codeagent_plugin_execution_plans::workflow::execution::admission::Quota;
use codeagent_plugin_execution_plans::workflow::execution::sandbox::{
    AgentDispatcher, AgentRequest, ExecutionConfig, SubWorkflowRequest, SubWorkflowRunner,
    execute_with_config,
};
use serde_json::{Value, json};

const META: &str =
    "export const meta = { name: 'demo', description: '演示', phases: [{ title: '执行' }] }\n";

struct FakeDispatcher;

impl AgentDispatcher for FakeDispatcher {
    fn dispatch(&self, _request: AgentRequest) -> Result<Value, String> {
        Ok(Value::Null)
    }
}

struct FakeRunner {
    requests: Mutex<Vec<SubWorkflowRequest>>,
    result: Result<Value, String>,
}

impl FakeRunner {
    fn new(result: Result<Value, String>) -> Arc<Self> {
        Arc::new(Self {
            requests: Mutex::new(Vec::new()),
            result,
        })
    }

    fn requests(&self) -> Vec<SubWorkflowRequest> {
        self.requests.lock().expect("lock requests").clone()
    }
}

impl SubWorkflowRunner for FakeRunner {
    fn run(&self, request: SubWorkflowRequest) -> Result<Value, String> {
        self.requests
            .lock()
            .expect("lock requests")
            .push(request.clone());
        self.result.clone()
    }
}

fn config(depth: u32, runner: Option<Arc<dyn SubWorkflowRunner>>) -> ExecutionConfig {
    ExecutionConfig {
        quota: Quota::default(),
        depth,
        sub_workflows: runner,
        ..ExecutionConfig::default()
    }
}

#[test]
fn subworkflow_returns_the_child_result() {
    let runner = FakeRunner::new(Ok(json!({ "ok": true })));
    let source =
        format!("{META}const value = await subWorkflow('child.js', {{ x: 1 }}); return value");
    let outcome = execute_with_config(
        &source,
        Arc::new(FakeDispatcher),
        config(0, Some(runner.clone())),
    )
    .expect("script result");
    assert_eq!(outcome.result, json!({ "ok": true }));
    let requests = runner.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].script_path, "child.js");
    assert_eq!(requests[0].args, json!({ "x": 1 }));
}

#[test]
fn subworkflow_is_rejected_when_not_configured() {
    let source = format!(
        "{META}try {{ await subWorkflow('child.js'); return 'unexpected'; }} catch (error) {{ return 'denied'; }}"
    );
    let outcome = execute_with_config(&source, Arc::new(FakeDispatcher), config(0, None))
        .expect("script result");
    assert_eq!(outcome.result, Value::String("denied".to_owned()));
}

#[test]
fn subworkflow_depth_is_limited_to_one_layer() {
    let runner = FakeRunner::new(Ok(Value::Null));
    let source = format!(
        "{META}try {{ await subWorkflow('child.js'); return 'unexpected'; }} catch (error) {{ return 'denied'; }}"
    );
    let outcome = execute_with_config(
        &source,
        Arc::new(FakeDispatcher),
        config(1, Some(runner.clone())),
    )
    .expect("script result");
    assert_eq!(outcome.result, Value::String("denied".to_owned()));
    assert!(runner.requests().is_empty());
}

#[test]
fn subworkflow_failure_rejects_the_promise() {
    let runner = FakeRunner::new(Err("child failed".to_owned()));
    let source = format!(
        "{META}try {{ await subWorkflow('child.js'); return 'unexpected'; }} catch (error) {{ return 'caught'; }}"
    );
    let outcome = execute_with_config(&source, Arc::new(FakeDispatcher), config(0, Some(runner)))
        .expect("script result");
    assert_eq!(outcome.result, Value::String("caught".to_owned()));
}

#[test]
fn subworkflow_accepts_the_object_form() {
    let runner = FakeRunner::new(Ok(json!("child")));
    let source = format!(
        "{META}const value = await subWorkflow({{ scriptPath: 'child.js' }}); return value"
    );
    let outcome = execute_with_config(&source, Arc::new(FakeDispatcher), config(0, Some(runner)))
        .expect("script result");
    assert_eq!(outcome.result, Value::String("child".to_owned()));
}
