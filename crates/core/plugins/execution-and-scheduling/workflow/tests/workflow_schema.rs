//! 结构化返回（`schema`）的集成测试：最小 Schema 校验与执行器集成。

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use codeagent_plugin_execution_plans::workflow::execution::sandbox::{
    AgentDispatcher, AgentRequest, execute,
};
use codeagent_plugin_execution_plans::workflow::execution::schema::{SchemaError, validate};
use serde_json::{Value, json};

const META: &str =
    "export const meta = { name: 'demo', description: '演示', phases: [{ title: '执行' }] }\n";

struct FakeDispatcher {
    response: Value,
    calls: AtomicUsize,
}

impl FakeDispatcher {
    fn new(response: Value) -> Arc<Self> {
        Arc::new(Self {
            response,
            calls: AtomicUsize::new(0),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl AgentDispatcher for FakeDispatcher {
    fn dispatch(&self, _request: AgentRequest) -> Result<Value, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.response.clone())
    }
}

#[test]
fn schema_accepts_required_fields_and_nested_items() {
    let schema = json!({
        "type": "object",
        "required": ["summary", "items"],
        "properties": {
            "summary": { "type": "string" },
            "items": { "type": "array", "items": { "type": "object", "required": ["name"] } }
        }
    });
    let valid = json!({ "summary": "ok", "items": [{ "name": "a" }] });
    assert_eq!(validate(&schema, &valid), Ok(()));
}

#[test]
fn schema_rejects_missing_required_and_wrong_types() {
    let schema = json!({
        "type": "object",
        "required": ["summary"],
        "properties": { "summary": { "type": "string" } }
    });
    let missing = json!({});
    assert!(matches!(
        validate(&schema, &missing),
        Err(SchemaError { .. })
    ));
    let wrong = json!({ "summary": 1 });
    assert!(validate(&schema, &wrong).is_err());
    assert!(validate(&json!({ "type": "array" }), &wrong).is_err());
}

#[test]
fn schema_rejects_enum_mismatch_and_non_object_schema() {
    let schema = json!({ "enum": ["a", "b"] });
    assert!(validate(&schema, &json!("c")).is_err());
    assert!(validate(&json!(42), &json!("a")).is_err());
}

#[test]
fn schema_bound_agent_passes_the_object() {
    let dispatcher = FakeDispatcher::new(json!({ "summary": "ok" }));
    let source = format!(
        "{META}const value = await agent('a', {{ schema: {{ type: 'object', required: ['summary'], properties: {{ summary: {{ type: 'string' }} }} }} }}); return value.summary"
    );
    let outcome = execute(&source, dispatcher.clone()).expect("script result");
    assert_eq!(outcome.result, Value::String("ok".to_owned()));
    assert_eq!(dispatcher.calls(), 1);
}

#[test]
fn schema_violation_rejects_the_promise() {
    let dispatcher = FakeDispatcher::new(Value::String("not an object".to_owned()));
    let source = format!(
        "{META}try {{ await agent('a', {{ schema: {{ type: 'object' }} }}); return 'unexpected'; }} catch (error) {{ return 'violated'; }}"
    );
    let outcome = execute(&source, dispatcher).expect("script result");
    assert_eq!(outcome.result, Value::String("violated".to_owned()));
}

#[test]
fn invalid_schema_throws_before_dispatch() {
    let dispatcher = FakeDispatcher::new(json!({}));
    let source = format!(
        "{META}try {{ await agent('a', {{ schema: 42 }}); return 'unexpected'; }} catch (error) {{ return 'bad schema'; }}"
    );
    let outcome = execute(&source, dispatcher.clone()).expect("script result");
    assert_eq!(outcome.result, Value::String("bad schema".to_owned()));
    assert_eq!(dispatcher.calls(), 0, "invalid schema must not dispatch");
}

#[test]
fn parallel_schema_violation_becomes_null() {
    let dispatcher = FakeDispatcher::new(Value::String("wrong".to_owned()));
    let source = format!(
        "{META}const values = await parallel([() => agent('a', {{ schema: {{ type: 'object' }} }})]); return values"
    );
    let outcome = execute(&source, dispatcher).expect("script result");
    assert_eq!(outcome.result, json!([null]));
}

#[test]
fn schema_violation_is_recorded_as_agent_failure() {
    let dispatcher = FakeDispatcher::new(Value::String("wrong".to_owned()));
    let source = format!(
        "{META}try {{ await agent('a', {{ schema: {{ type: 'object' }} }}); }} catch (error) {{ }} return 1"
    );
    let outcome = execute(&source, dispatcher).expect("script result");
    assert_eq!(outcome.agents.len(), 1);
    assert!(outcome.agents[0].status.is_terminal());
}
