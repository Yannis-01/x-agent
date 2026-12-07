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

/// The enabling switch decides which track the model sees.
#[tokio::test]
async fn the_track_switch_hides_the_other_track() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = support::mount_with_track(dir.path(), false).await.unwrap();
    let names = registered_names(&mounted);
    assert!(names.iter().any(|name| name == TODO_WRITE_TOOL_NAME));
    assert!(!names.iter().any(|name| name == TASK_CREATE_TOOL_NAME));
}

/// A blocking `TaskCompleted` hook refuses the completion and leaves the task
/// exactly as it was.
#[tokio::test]
async fn a_blocking_completion_hook_refuses_to_complete_the_task() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = support::mount_with(dir.path(), true, Some("TaskCompleted"))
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
    let mounted = support::mount_with(dir.path(), true, Some("TaskCreated"))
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
