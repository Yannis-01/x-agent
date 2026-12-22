//! 内置工作流的集成测试：合同有效、物化可读、服务模板里是 bundled 档。

use std::sync::Arc;

use codeagent_plugin_execution_plans::workflow::api::service::WorkflowService;
use codeagent_plugin_execution_plans::workflow::builtin::{SCRIPTS, materialize};
use codeagent_plugin_execution_plans::workflow::contract::validate;
use codeagent_plugin_execution_plans::workflow::execution::admission::Quota;
use codeagent_plugin_execution_plans::workflow::execution::sandbox::{
    AgentDispatcher, AgentRequest,
};
use codeagent_plugin_execution_plans::workflow::runs::acceptance::{
    RegistrationRequest, RunEventSink, TaskRegistrar,
};
use serde_json::Value;
use workflow_contracts::WorkflowSource;

struct FakeRegistrar;

impl TaskRegistrar for FakeRegistrar {
    fn register(&self, _request: &RegistrationRequest) -> Result<String, String> {
        Ok("task-1".to_owned())
    }
}

struct FakeSink;

impl RunEventSink for FakeSink {
    fn run_started(&self, _run_id: &str, _name: &str, _task_id: &str) {}
}

struct FakeDispatcher;

impl AgentDispatcher for FakeDispatcher {
    fn dispatch(&self, _request: AgentRequest) -> Result<Value, String> {
        Ok(Value::Null)
    }
}

#[test]
fn bundled_scripts_are_valid_and_materialize() {
    let names: Vec<String> = SCRIPTS
        .iter()
        .map(|script| validate(script).expect("bundled script is valid").name)
        .collect();
    assert!(names.contains(&"large-refactor".to_owned()));
    assert!(names.contains(&"deep-verification".to_owned()));

    let directory = materialize().expect("bundled workflows materialize");
    for name in names {
        let path = directory.join(format!("{name}.js"));
        assert!(path.is_file(), "{} must exist", path.display());
    }
}

#[test]
fn service_templates_include_the_bundled_source() {
    let dir = std::env::temp_dir().join(format!("codeagent-wf-builtin-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let service = WorkflowService::new(
        &dir,
        Vec::new(),
        Arc::new(FakeRegistrar),
        Arc::new(FakeSink),
        Arc::new(FakeDispatcher),
        Quota::default(),
        None,
    );
    let templates = service.templates();
    for name in ["large-refactor", "deep-verification"] {
        let template = templates
            .iter()
            .find(|template| template.name == name)
            .unwrap_or_else(|| panic!("{name} template"));
        assert_eq!(template.source, WorkflowSource::Bundled);
    }
    let _ = std::fs::remove_dir_all(&dir);
}
