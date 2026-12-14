//! 任务运行时端口的对象安全、桩实现可用性与值类型形状。
//!
//! 这里钉住三类对外契约：端口能经 `Arc<dyn TaskRuntimePort>` 调用（否则插件无法把
//! 实现放进服务槽）；不可用的实现以 `TaskError::Unavailable` 拒绝全部请求（否则派发
//! 层无法判断“降级同步还是不降级”）；`TaskId` 在线上是裸字符串，任务编号与子代理
//! 标识互不混用。

use std::path::PathBuf;
use std::sync::Arc;

use agent_coordination_contracts::ports::{
    CancelHook, CancelOrigin, OutputRef, TaskError, TaskHandle, TaskId, TaskKind, TaskProgress,
    TaskRegistration, TaskRegistrationReceipt, TaskRuntimePort, TaskStatus, TaskTerminalResult,
    TaskTerminalStatus, ToolCallRef,
};
use core_contracts::SessionId;

/// 任务运行时缺席时的桩：拒绝一切请求，与插件在任务运行时缺席时注入的实现同形。
struct Disabled;

impl TaskRuntimePort for Disabled {
    fn is_available(&self) -> bool {
        false
    }

    fn register(
        &self,
        _registration: TaskRegistration,
        _cancel: Option<CancelHook>,
    ) -> Result<TaskRegistrationReceipt, TaskError> {
        Err(TaskError::Unavailable)
    }

    fn progress(
        &self,
        _handle: &TaskHandle,
        _progress: TaskProgress,
    ) -> Result<TaskStatus, TaskError> {
        Err(TaskError::Unavailable)
    }

    fn finish(
        &self,
        _handle: &TaskHandle,
        _result: TaskTerminalResult,
    ) -> Result<TaskStatus, TaskError> {
        Err(TaskError::Unavailable)
    }

    fn stop(&self, _task_id: &TaskId, _origin: CancelOrigin) -> Result<TaskStatus, TaskError> {
        Err(TaskError::Unavailable)
    }
}

#[test]
fn a_disabled_task_runtime_is_discoverable_and_refuses_work() {
    let port: Arc<dyn agent_coordination_contracts::TaskRuntimePort> = Arc::new(Disabled);
    assert!(!port.is_available());
    assert_eq!(
        port.register(TaskRegistration::default(), None)
            .unwrap_err(),
        TaskError::Unavailable
    );

    let handle = TaskHandle {
        task_id: TaskId::from("task-1"),
    };
    assert_eq!(
        port.progress(
            &handle,
            TaskProgress {
                round: 1,
                last_tool: None,
            },
        )
        .unwrap_err(),
        TaskError::Unavailable
    );
    assert_eq!(
        port.finish(
            &handle,
            TaskTerminalResult {
                status: TaskTerminalStatus::Completed,
                summary: None,
                usage: None,
            },
        )
        .unwrap_err(),
        TaskError::Unavailable
    );
    assert_eq!(
        port.stop(&handle.task_id, CancelOrigin::User).unwrap_err(),
        TaskError::Unavailable
    );
}

#[test]
fn a_registration_receipt_carries_the_handle_and_the_optional_output() {
    // 登记回执同时给出句柄与输出位置：输出不再经独立方法获取，且允许没有输出文件。
    let receipt = TaskRegistrationReceipt {
        handle: TaskHandle {
            task_id: TaskId::new("task-1"),
        },
        output: Some(OutputRef {
            path: PathBuf::from("task-1.out"),
        }),
    };
    assert_eq!(receipt.handle.task_id.as_str(), "task-1");
    assert_eq!(
        receipt.output.expect("an output reference").path,
        PathBuf::from("task-1.out")
    );

    let without_output = TaskRegistrationReceipt {
        handle: TaskHandle {
            task_id: TaskId::new("task-2"),
        },
        output: None,
    };
    assert!(without_output.output.is_none());
}

#[test]
fn task_errors_display_a_human_readable_sentence() {
    assert_eq!(
        TaskError::Unavailable.to_string(),
        "the task runtime is unavailable"
    );
    assert_eq!(
        TaskError::NotFound {
            task_id: "task-1".into(),
        }
        .to_string(),
        "task task-1 was not found"
    );
}

#[test]
fn a_task_id_round_trips_as_a_bare_string() {
    let task_id = TaskId::new("task-1");
    assert_eq!(task_id.as_str(), "task-1");
    assert_eq!(task_id.to_string(), "task-1");

    let json = serde_json::to_value(&task_id).unwrap();
    assert_eq!(json, serde_json::json!("task-1"));
    let restored: TaskId = serde_json::from_value(json).unwrap();
    assert_eq!(restored, task_id);

    assert_eq!(TaskId::from("task-2").as_str(), "task-2");
    assert_eq!(TaskId::from(String::from("task-3")).as_str(), "task-3");
    assert!(TaskId::from("task-1") < TaskId::from("task-2"));
}

#[test]
fn a_task_registration_round_trips_with_its_ownership_fields() {
    let registration = TaskRegistration {
        kind: TaskKind::LocalWorkflow,
        description: "review".into(),
        task_id: Some(TaskId::from("agent-1")),
        root_session_id: SessionId::from("session-root"),
        owner_session_id: SessionId::from("session-owner"),
        parent_session_id: Some(SessionId::from("session-parent")),
        tool_call: Some(ToolCallRef {
            tool_use_id: "call-1".into(),
            task_type: Some("agent".into()),
            turn_id: Some(core_contracts::TurnId::from("turn-1")),
            attributes: {
                let mut attributes = serde_json::Map::new();
                attributes.insert("agent_type".into(), serde_json::json!("explorer"));
                attributes
            },
        }),
        attributes: {
            let mut attributes = serde_json::Map::new();
            attributes.insert("agent_type".into(), serde_json::json!("explorer"));
            attributes.insert("origin".into(), serde_json::json!("dispatch"));
            attributes
        },
        counts_as_subagent: true,
        foreground: false,
    };

    let json = serde_json::to_value(&registration).unwrap();
    assert_eq!(json["kind"], "local_workflow");
    assert_eq!(
        json["task_id"], "agent-1",
        "the producer-specified id travels with the registration: {json}"
    );
    assert_eq!(json["root_session_id"], "session-root");
    assert_eq!(json["owner_session_id"], "session-owner");
    assert!(json["parent_session_id"].is_string());
    assert_eq!(json["tool_call"]["tool_use_id"], "call-1");
    assert_eq!(
        json["attributes"]["agent_type"], "explorer",
        "producer attributes travel with the registration: {json}"
    );
    assert_eq!(json["attributes"]["origin"], "dispatch");
    assert_eq!(json["counts_as_subagent"], true);
    assert_eq!(
        json["foreground"], false,
        "a background registration is not a foreground one"
    );

    let restored: TaskRegistration = serde_json::from_value(json).unwrap();
    assert_eq!(restored, registration);
}

#[test]
fn task_registration_defaults_are_usable_by_stubs() {
    let registration = TaskRegistration::default();
    assert_eq!(registration.kind, TaskKind::LocalAgent);
    assert_eq!(TaskKind::default(), TaskKind::LocalAgent);
    assert!(registration.description.is_empty());
    assert_eq!(registration.root_session_id, SessionId::default());
    assert_eq!(registration.owner_session_id, SessionId::default());
    assert!(registration.parent_session_id.is_none());
    assert!(registration.tool_call.is_none());
    assert!(
        registration.task_id.is_none(),
        "a default registration lets the registry allocate the id"
    );
    assert!(
        !registration.foreground,
        "a default registration is a background one"
    );
    assert!(
        registration.attributes.is_empty(),
        "a default registration forwards no producer attributes"
    );
    assert!(!registration.counts_as_subagent);
}

#[test]
fn task_kinds_statuses_and_cancel_origins_serialize_as_snake_case() {
    let cases = [
        (TaskKind::LocalAgent, "local_agent"),
        (TaskKind::LocalWorkflow, "local_workflow"),
    ];
    for (kind, expected) in cases {
        assert_eq!(serde_json::to_value(kind).unwrap(), expected);
    }

    // 只有登记簿真的会给出的四个状态：没有 `pending`（登记即运行中），也没有 `stalled`
    // （停滞是判活派生出来的内部标记）。
    let cases = [
        (TaskStatus::Running, "running"),
        (TaskStatus::Completed, "completed"),
        (TaskStatus::Failed, "failed"),
        (TaskStatus::Stopped, "stopped"),
    ];
    for (status, expected) in cases {
        assert_eq!(serde_json::to_value(status).unwrap(), expected);
    }

    // 终止只走 `stop`，结算里没有 `stopped`。
    let cases = [
        (TaskTerminalStatus::Completed, "completed"),
        (TaskTerminalStatus::Failed, "failed"),
    ];
    for (status, expected) in cases {
        assert_eq!(serde_json::to_value(status).unwrap(), expected);
    }

    let cases = [
        (CancelOrigin::Parent, "parent"),
        (CancelOrigin::User, "user"),
        (CancelOrigin::Shutdown, "shutdown"),
        (CancelOrigin::Crash, "crash"),
    ];
    for (origin, expected) in cases {
        assert_eq!(serde_json::to_value(origin).unwrap(), expected);
    }
}
