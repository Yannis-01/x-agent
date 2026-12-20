//! Lifecycle and end-to-end behaviour of the task list plugin on a real
//! runtime: service publication, registration, the two tracks, persistence
//! and teardown.

#[path = "support/fixture.rs"]
mod support;

use codeagent_plugin_tool_task_list::{
    TASK_CREATE_TOOL_NAME, TASK_GET_TOOL_NAME, TASK_LIST_TOOL_NAME, TASK_UPDATE_TOOL_NAME,
    TODO_WRITE_TOOL_NAME,
};
use serde_json::json;
use tool_execution_contracts::{ToolCatalog, ToolRuntimeError, ToolSchemaQuery};

/// Names of every definition visible to the session's caller.
fn registered_names(mounted: &support::Mounted) -> Vec<String> {
    let access = mounted
        .authority
        .caller(
            core_contracts::AgentId::from("agent".to_owned()),
            core_contracts::SessionId::from("s".to_owned()),
            Vec::new(),
        )
        .unwrap();
    let access = tool_execution_contracts::ToolAccessPolicy::new(
        access,
        mounted.authority.root_scope(),
        None,
        std::collections::BTreeSet::new(),
    )
    .unwrap();
    mounted
        .service
        .schemas(&ToolSchemaQuery::new(access))
        .unwrap()
        .into_infos()
        .into_iter()
        .map(|info| info.schema.name.as_str().to_owned())
        .collect()
}

/// The plugin publishes the task list service, and only the enabled track is
/// visible to the model.
#[tokio::test]
async fn plugin_publishes_the_service_and_shows_the_enabled_track() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = support::mount(dir.path()).await.unwrap();
    let service =
        support::lookup_service::<task_list_contracts::TaskListService>(&mounted.runtime.context())
            .unwrap();
    assert_eq!(
        service.list("s").unwrap().len(),
        0,
        "a fresh session has no tasks"
    );
    let names = registered_names(&mounted);
    for name in [
        TASK_CREATE_TOOL_NAME,
        TASK_GET_TOOL_NAME,
        TASK_LIST_TOOL_NAME,
        TASK_UPDATE_TOOL_NAME,
    ] {
        assert!(
            names.iter().any(|registered| registered == name),
            "{name} must be registered"
        );
    }
    assert!(
        !names
            .iter()
            .any(|registered| registered == TODO_WRITE_TOOL_NAME),
        "the TodoWrite track is hidden while the Task track is enabled"
    );
}

/// Withdrawing the plugin unregisters every definition and the service.
#[tokio::test]
async fn retiring_the_plugin_withdraws_its_registrations_and_service() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = support::mount(dir.path()).await.unwrap();
    let context = mounted.runtime.context();
    assert!(support::lookup_service::<task_list_contracts::TaskListService>(&context).is_ok());

    let report = mounted.plugin.dispose().await.unwrap();
    assert!(report.cleanup_failures.is_empty());
    assert!(support::lookup_service::<task_list_contracts::TaskListService>(&context).is_err());
    assert!(
        !registered_names(&mounted)
            .iter()
            .any(|name| name == TASK_CREATE_TOOL_NAME),
        "definitions must be unregistered with the plugin"
    );
}

/// The Task suite round trip: create, update, read back, list.
#[tokio::test]
async fn task_tools_share_one_persisted_list() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = support::mount(dir.path()).await.unwrap();
    let created = mounted
        .call(
            TASK_CREATE_TOOL_NAME,
            json!({"subject": "Write tests", "description": "cover the store"}),
            "s",
            "agent",
        )
        .await
        .unwrap();
    let task = created.structured.as_ref().unwrap()["task"].clone();
    assert_eq!(task["id"], "1");

    let listed = mounted
        .call(TASK_LIST_TOOL_NAME, json!({}), "s", "agent")
        .await
        .unwrap();
    assert_eq!(
        listed.structured.as_ref().unwrap()["tasks"][0]["subject"],
        "Write tests"
    );

    let updated = mounted
        .call(
            TASK_UPDATE_TOOL_NAME,
            json!({"taskId": "1", "status": "in_progress"}),
            "s",
            "agent",
        )
        .await
        .unwrap();
    assert_eq!(
        updated.structured.as_ref().unwrap()["statusChange"]["to"],
        "in_progress"
    );

    let fetched = mounted
        .call(TASK_GET_TOOL_NAME, json!({"taskId": "1"}), "s", "agent")
        .await
        .unwrap();
    assert_eq!(
        fetched.structured.as_ref().unwrap()["task"]["status"],
        "in_progress"
    );
}

/// Sessions are isolated: one session never sees another's tasks.
#[tokio::test]
async fn task_lists_are_isolated_per_session() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = support::mount(dir.path()).await.unwrap();
    mounted
        .call(
            TASK_CREATE_TOOL_NAME,
            json!({"subject": "mine"}),
            "one",
            "agent",
        )
        .await
        .unwrap();
    let other = mounted
        .call(TASK_GET_TOOL_NAME, json!({"taskId": "1"}), "two", "agent")
        .await
        .unwrap();
    assert!(other.structured.as_ref().unwrap()["task"].is_null());
}

/// `TodoWrite` replaces the list and clears it once everything is done.
#[tokio::test]
async fn todo_write_replaces_the_list_and_clears_when_all_done() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = support::mount_with_track(dir.path(), false).await.unwrap();
    let first = mounted
        .call(
            TODO_WRITE_TOOL_NAME,
            json!({"todos": [
                {"content": "one", "status": "pending", "activeForm": "Doing one"}
            ]}),
            "s",
            "agent",
        )
        .await
        .unwrap();
    assert_eq!(
        first.structured.as_ref().unwrap()["newTodos"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let second = mounted
        .call(
            TODO_WRITE_TOOL_NAME,
            json!({"todos": [
                {"content": "one", "status": "completed", "activeForm": "Doing one"},
                {"content": "two", "status": "completed", "activeForm": "Doing two"}
            ]}),
            "s",
            "agent",
        )
        .await
        .unwrap();
    assert_eq!(
        second.structured.as_ref().unwrap()["oldTodos"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

/// Missing tasks are reported as null, not as errors.
#[tokio::test]
async fn task_get_of_a_missing_task_is_null_not_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = support::mount(dir.path()).await.unwrap();
    let result = mounted
        .call(TASK_GET_TOOL_NAME, json!({"taskId": "404"}), "s", "agent")
        .await
        .unwrap();
    assert!(result.structured.as_ref().unwrap()["task"].is_null());
    assert!(!result.is_error);
}

/// Unknown fields are rejected by the schema before the executor runs.
#[tokio::test]
async fn unknown_fields_are_rejected_before_execution() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = support::mount(dir.path()).await.unwrap();
    let error = mounted
        .call(
            TASK_CREATE_TOOL_NAME,
            json!({"subject": "x", "extra": true}),
            "s",
            "agent",
        )
        .await
        .expect_err("unknown fields must be rejected");
    assert!(matches!(error, ToolRuntimeError::InvalidInput { .. }));
}

/// A dependency edge that would close a cycle is refused and reported.
#[tokio::test]
async fn a_cyclic_dependency_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = support::mount(dir.path()).await.unwrap();
    for subject in ["a", "b", "c"] {
        mounted
            .call(
                TASK_CREATE_TOOL_NAME,
                json!({"subject": subject}),
                "s",
                "agent",
            )
            .await
            .unwrap();
    }
    let ok = mounted
        .call(
            TASK_UPDATE_TOOL_NAME,
            json!({"taskId": "1", "addBlocks": ["2"]}),
            "s",
            "agent",
        )
        .await
        .unwrap();
    assert_eq!(ok.structured.as_ref().unwrap()["success"], true);
    let refused = mounted
        .call(
            TASK_UPDATE_TOOL_NAME,
            json!({"taskId": "2", "addBlocks": ["1"]}),
            "s",
            "agent",
        )
        .await
        .unwrap();
    let value = refused.structured.as_ref().unwrap();
    assert_eq!(value["success"], false);
    assert!(value["error"].as_str().unwrap().contains("cycle"));
    assert!(refused.is_error);
}

/// A controlling plugin decides which track the model sees.
#[tokio::test]
async fn a_selector_decides_which_track_the_model_sees() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = support::mount_with_track(dir.path(), false).await.unwrap();
    let names = registered_names(&mounted);
    assert!(names.iter().any(|name| name == TODO_WRITE_TOOL_NAME));
    assert!(!names.iter().any(|name| name == TASK_CREATE_TOOL_NAME));
}

/// The Task suite is the default: without a selector, and when the selector
/// abstains.
#[tokio::test]
async fn the_task_suite_is_the_default_track() {
    let dir = tempfile::tempdir().unwrap();
    let without_service = support::mount(dir.path()).await.unwrap();
    let names = registered_names(&without_service);
    assert!(names.iter().any(|name| name == TASK_CREATE_TOOL_NAME));
    assert!(!names.iter().any(|name| name == TODO_WRITE_TOOL_NAME));

    let abstaining = support::mount_with(dir.path(), Some(None), None)
        .await
        .unwrap();
    let names = registered_names(&abstaining);
    assert!(
        names.iter().any(|name| name == TASK_CREATE_TOOL_NAME),
        "an abstaining selector keeps the default track"
    );
}

/// A selector that names a track wins over `CODEAGENT3_ENABLE_TASKS`.
#[tokio::test]
async fn a_selector_wins_over_the_environment_variable() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = support::mount_with(
        dir.path(),
        Some(Some(task_list_contracts::TaskTrack::TodoWrite)),
        None,
    )
    .await
    .unwrap();
    let names = registered_names(&mounted);
    assert!(names.iter().any(|name| name == TODO_WRITE_TOOL_NAME));
    assert!(!names.iter().any(|name| name == TASK_CREATE_TOOL_NAME));
}

/// `CODEAGENT3_ENABLE_TASKS=0` selects `TodoWrite` when no selector decides.
#[tokio::test]
async fn the_environment_variable_selects_the_track_when_no_selector_decides() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = support::mount_with_env(dir.path(), Some("0"))
        .await
        .unwrap();
    let names = registered_names(&mounted);
    assert!(names.iter().any(|name| name == TODO_WRITE_TOOL_NAME));
    assert!(!names.iter().any(|name| name == TASK_CREATE_TOOL_NAME));

    let enabled = support::mount_with_env(dir.path(), Some("1"))
        .await
        .unwrap();
    let names = registered_names(&enabled);
    assert!(names.iter().any(|name| name == TASK_CREATE_TOOL_NAME));
    assert!(!names.iter().any(|name| name == TODO_WRITE_TOOL_NAME));
}

/// A blocking `TaskCompleted` hook refuses the completion and leaves the task
/// exactly as it was.
#[tokio::test]
async fn a_blocking_completion_hook_refuses_to_complete_the_task() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = support::mount_with_blocking_hook(dir.path(), "TaskCompleted")
        .await
        .unwrap();
    mounted
        .call(
            TASK_CREATE_TOOL_NAME,
            json!({"subject": "Ship it"}),
            "s",
            "agent",
        )
        .await
        .unwrap();
    let refused = mounted
        .call(
            TASK_UPDATE_TOOL_NAME,
            json!({"taskId": "1", "status": "completed"}),
            "s",
            "agent",
        )
        .await
        .unwrap();
    let value = refused.structured.as_ref().unwrap();
    assert_eq!(value["success"], false);
    assert_eq!(value["error"], "verification refused");
    assert!(value["updatedFields"].as_array().unwrap().is_empty());
    assert!(refused.is_error);

    let fetched = mounted
        .call(TASK_GET_TOOL_NAME, json!({"taskId": "1"}), "s", "agent")
        .await
        .unwrap();
    assert_eq!(
        fetched.structured.as_ref().unwrap()["task"]["status"],
        "pending"
    );
}

/// A blocking `TaskCreated` hook rolls the creation back: the task is deleted
/// and the id is never handed to the model.
#[tokio::test]
async fn a_blocking_creation_hook_rolls_the_creation_back() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = support::mount_with_blocking_hook(dir.path(), "TaskCreated")
        .await
        .unwrap();
    let error = mounted
        .call(
            TASK_CREATE_TOOL_NAME,
            json!({"subject": "Rejected at creation"}),
            "s",
            "agent",
        )
        .await
        .unwrap();
    assert!(error.is_error, "a blocking TaskCreated hook fails the call");
    assert!(
        error.content.contains("verification refused"),
        "the blocking reason reaches the model: {}",
        error.content
    );

    let listed = mounted
        .call(TASK_LIST_TOOL_NAME, json!({}), "s", "agent")
        .await
        .unwrap();
    assert!(
        listed.structured.as_ref().unwrap()["tasks"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

/// Recorded `todo.updated` events of a mounted plugin.
type Updates =
    std::sync::Arc<std::sync::Mutex<Vec<codeagent_plugin_tool_task_list::TodoUpdatedProperties>>>;

/// The events recorded so far.
fn updates(sink: &Updates) -> Vec<codeagent_plugin_tool_task_list::TodoUpdatedProperties> {
    sink.lock().unwrap().clone()
}

/// Every successful write publishes one event carrying the complete list.
#[tokio::test]
async fn task_writes_publish_the_complete_list() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = support::mount(dir.path()).await.unwrap();
    let (sink, _listener) = mounted.record_todo_updates().await;

    mounted
        .call(
            TASK_CREATE_TOOL_NAME,
            json!({"subject": "One"}),
            "s",
            "agent",
        )
        .await
        .unwrap();
    mounted
        .call(
            TASK_CREATE_TOOL_NAME,
            json!({"subject": "Two"}),
            "s",
            "agent",
        )
        .await
        .unwrap();
    mounted
        .call(
            TASK_UPDATE_TOOL_NAME,
            json!({"taskId": "1", "status": "in_progress"}),
            "s",
            "agent",
        )
        .await
        .unwrap();
    mounted
        .call(
            TASK_UPDATE_TOOL_NAME,
            json!({"taskId": "2", "addBlockedBy": ["1"]}),
            "s",
            "agent",
        )
        .await
        .unwrap();
    mounted
        .call(
            TASK_UPDATE_TOOL_NAME,
            json!({"taskId": "2", "status": "deleted"}),
            "s",
            "agent",
        )
        .await
        .unwrap();

    let events = updates(&sink);
    assert_eq!(events.len(), 5, "one event per successful write");
    assert!(
        events.iter().all(|event| event.session_id == "s"),
        "every event is routed to the owning session"
    );
    assert_eq!(events[0].todos.len(), 1);
    assert_eq!(events[0].todos[0].id.as_deref(), Some("1"));
    assert_eq!(events[0].todos[0].content, "One");
    assert_eq!(events[0].todos[0].status, "pending");
    assert_eq!(events[0].todos[0].created_by.as_deref(), Some("agent"));
    assert_eq!(events[1].todos.len(), 2);
    assert_eq!(events[1].todos[1].id.as_deref(), Some("2"));
    assert_eq!(events[2].todos[0].status, "in_progress");
    assert_eq!(events[4].todos.len(), 1, "the deleted task leaves the list");
}

/// The wire payload carries only the fields of the `todo.updated` schema.
///
/// The schema sets `additionalProperties: false`, and a strict client drops
/// a whole event that carries one unknown field.
#[tokio::test]
async fn the_wire_payload_stays_inside_the_event_schema() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = support::mount(dir.path()).await.unwrap();
    let (sink, _listener) = mounted.record_todo_updates().await;
    mounted
        .call(
            TASK_CREATE_TOOL_NAME,
            json!({"subject": "One", "description": "d", "activeForm": "Doing one"}),
            "s",
            "agent",
        )
        .await
        .unwrap();
    mounted
        .call(
            TASK_UPDATE_TOOL_NAME,
            json!({"taskId": "1", "owner": "agent-2"}),
            "s",
            "agent",
        )
        .await
        .unwrap();

    let wire = serde_json::to_value(&updates(&sink)[1]).unwrap();
    let object = wire.as_object().unwrap();
    let mut properties = object.keys().collect::<Vec<_>>();
    properties.sort_unstable();
    assert_eq!(
        properties,
        ["sessionID", "todos"],
        "the event allows no other property: {wire}"
    );
    let todo = wire["todos"][0].as_object().unwrap();
    let mut fields = todo.keys().collect::<Vec<_>>();
    fields.sort_unstable();
    assert_eq!(
        fields,
        ["content", "createdBy", "id", "owner", "priority", "status"],
        "a todo allows no other field: {wire}"
    );
    for field in ["content", "status", "priority"] {
        assert!(todo[field].is_string(), "{field} is required: {wire}");
    }
    assert_eq!(todo["priority"], "medium");
    assert_eq!(todo["createdBy"], "agent");
    assert_eq!(todo["owner"], "agent-2");
}

/// A `TodoWrite` item serializes without `id`, `createdBy` or `owner`.
#[tokio::test]
async fn a_todo_write_item_omits_the_fields_it_does_not_have() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = support::mount_with_track(dir.path(), false).await.unwrap();
    let (sink, _listener) = mounted.record_todo_updates().await;
    mounted
        .call(
            TODO_WRITE_TOOL_NAME,
            json!({"todos": [
                {"content": "one", "status": "pending", "activeForm": "Doing one"}
            ]}),
            "s",
            "agent",
        )
        .await
        .unwrap();

    let wire = serde_json::to_value(&updates(&sink)[0]).unwrap();
    assert_eq!(wire["sessionID"], "s");
    assert_eq!(
        wire["todos"],
        json!([{"content": "one", "status": "pending", "priority": "medium"}])
    );
}

/// Calls that leave the list unchanged publish no event.
#[tokio::test]
async fn unchanged_lists_publish_no_event() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = support::mount_with_blocking_hook(dir.path(), "TaskCompleted")
        .await
        .unwrap();
    let (sink, _listener) = mounted.record_todo_updates().await;
    mounted
        .call(
            TASK_CREATE_TOOL_NAME,
            json!({"subject": "One"}),
            "s",
            "agent",
        )
        .await
        .unwrap();
    assert_eq!(updates(&sink).len(), 1);

    let refused = mounted
        .call(
            TASK_UPDATE_TOOL_NAME,
            json!({"taskId": "1", "status": "completed"}),
            "s",
            "agent",
        )
        .await
        .unwrap();
    assert_eq!(refused.structured.as_ref().unwrap()["success"], false);
    mounted
        .call(
            TASK_UPDATE_TOOL_NAME,
            json!({"taskId": "9", "status": "in_progress"}),
            "s",
            "agent",
        )
        .await
        .unwrap();
    mounted
        .call(TASK_GET_TOOL_NAME, json!({"taskId": "1"}), "s", "agent")
        .await
        .unwrap();
    mounted
        .call(TASK_LIST_TOOL_NAME, json!({}), "s", "agent")
        .await
        .unwrap();
    assert_eq!(
        updates(&sink).len(),
        1,
        "a refused completion, a missing task and reads do not publish"
    );
}

/// A creation refused by a hook publishes nothing: the task never existed.
#[tokio::test]
async fn a_refused_creation_publishes_no_event() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = support::mount_with_blocking_hook(dir.path(), "TaskCreated")
        .await
        .unwrap();
    let (sink, _listener) = mounted.record_todo_updates().await;
    mounted
        .call(
            TASK_CREATE_TOOL_NAME,
            json!({"subject": "Refused"}),
            "s",
            "agent",
        )
        .await
        .unwrap();
    assert!(updates(&sink).is_empty());
}

/// An update whose field change is written but whose edge is refused still
/// publishes: the list changed, even though the call reports a failure.
#[tokio::test]
async fn a_partially_written_update_publishes_the_written_state() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = support::mount(dir.path()).await.unwrap();
    let (sink, _listener) = mounted.record_todo_updates().await;
    mounted
        .call(
            TASK_CREATE_TOOL_NAME,
            json!({"subject": "One"}),
            "s",
            "agent",
        )
        .await
        .unwrap();

    let refused = mounted
        .call(
            TASK_UPDATE_TOOL_NAME,
            json!({"taskId": "1", "owner": "agent", "addBlockedBy": ["9"]}),
            "s",
            "agent",
        )
        .await
        .unwrap();
    let value = refused.structured.as_ref().unwrap();
    assert_eq!(value["success"], false);
    assert_eq!(value["updatedFields"], json!(["owner"]));

    let events = updates(&sink);
    assert_eq!(events.len(), 2, "the creation and the written field update");
    assert_eq!(events[1].todos[0].owner.as_deref(), Some("agent"));
}

/// `TodoWrite` publishes the checklist it was given, without task identity.
#[tokio::test]
async fn todo_write_publishes_the_checklist() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = support::mount_with_track(dir.path(), false).await.unwrap();
    let (sink, _listener) = mounted.record_todo_updates().await;
    mounted
        .call(
            TODO_WRITE_TOOL_NAME,
            json!({"todos": [
                {"content": "one", "status": "pending", "activeForm": "Doing one"}
            ]}),
            "s",
            "agent",
        )
        .await
        .unwrap();

    let events = updates(&sink);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].session_id, "s");
    assert_eq!(events[0].todos.len(), 1);
    assert_eq!(events[0].todos[0].id, None);
    assert_eq!(events[0].todos[0].content, "one");
    assert_eq!(events[0].todos[0].status, "pending");
}
