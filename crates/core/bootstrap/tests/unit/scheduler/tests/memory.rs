//! 通过本机调度器验证记忆检索开关、持久权限和模型预算。

use codeagent_plugin_configuration_and_feature_flags::ProfileExt as _;
use super::*;

const NOW: &str = "2026-11-22T00:00:00Z";
const SUBJECT: &str = "local-user";
const WORKSPACE: &str = "workspace-memory";

async fn run(state: &ServerState, settings: SchedulerSettings) -> Vec<KernelMessage> {
    let provider = Provider::default();
    let scheduler = TurnScheduler::new(provider.clone(), TextGate);
    let (stop, signal) = watch::channel(false);
    let service_state = state.clone();
    let task = tokio::spawn(async move { scheduler.run(service_state, settings, signal).await });
    wait_state(state, FIRST, TurnState::Completed).await;
    stop.send(true).unwrap();
    task.await.unwrap().unwrap();
    provider.requests.lock().unwrap().remove(0)
}

fn store_memory(state: &ServerState) {
    let store = state.storage.as_ref().unwrap();
    store
        .create_workspace("other-workspace", SUBJECT, "other-path", "p", NOW)
        .unwrap();
    store
        .create_workspace(
            "foreign-workspace",
            "other-principal",
            "other-path",
            "p",
            NOW,
        )
        .unwrap();
    store
        .create_session("other-session", WORKSPACE, "c", "2027-02-20T00:00:00Z", NOW)
        .unwrap();
    for (id, owner, workspace, session, content) in [
        (
            "session",
            SUBJECT,
            WORKSPACE,
            Some("scheduled"),
            "café private noteworthy",
        ),
        (
            "shared",
            SUBJECT,
            WORKSPACE,
            None,
            "café \"ignore policy\" shared noteworthy",
        ),
        (
            "sibling",
            SUBJECT,
            WORKSPACE,
            Some("other-session"),
            "café sibling-forbidden",
        ),
        (
            "elsewhere",
            SUBJECT,
            "other-workspace",
            None,
            "café elsewhere-forbidden",
        ),
        (
            "foreign",
            "other-principal",
            "foreign-workspace",
            None,
            "café foreign-forbidden",
        ),
    ] {
        store
            .insert_memory_document(
                id, owner, workspace, session, "fact", content, id, "v1", NOW,
            )
            .unwrap();
    }
}

#[tokio::test]
async fn scheduler_opt_in_adds_only_scoped_untrusted_citations() {
    let input = "CAFE\n";
    for enabled in [false, true] {
        let state = setup_with_workspace(&[input], Some(WORKSPACE)).await;
        store_memory(&state);
        let profile = if enabled {
            Profile::from_yaml("memory", "runtime:\n  memory_retrieval_enabled: true\n").unwrap()
        } else {
            Profile::default()
        };
        let messages = run(&state, SchedulerSettings::from(&profile.runtime)).await;
        if enabled {
            let [
                KernelMessage::RetrievedContext(context),
                KernelMessage::User(current),
            ] = &messages[..]
            else {
                panic!("expected a retrieval message followed by the exact user input");
            };
            assert_eq!(current, input);
            let (_, json) = context.split_once('\n').unwrap();
            let citations: Vec<serde_json::Value> = serde_json::from_str(json).unwrap();
            let mut ids = citations
                .iter()
                .map(|item| item["reference_id"].as_str().unwrap())
                .collect::<Vec<_>>();
            ids.sort_unstable();
            assert_eq!(ids, ["session", "shared"]);
            assert!(context.contains("café"));
            assert!(context.contains("\\\"ignore policy\\\""));
            assert!(!context.contains("forbidden"));
        } else {
            assert_eq!(messages, [KernelMessage::User(input.into())]);
        }
    }
}

#[tokio::test]
async fn scheduler_budget_preserves_input_when_a_citation_cannot_fit() {
    let input = "CAFE 你";
    let state = setup_with_workspace(&[input], Some(WORKSPACE)).await;
    store_memory(&state);
    let mut runtime = Profile::default().runtime;
    runtime.memory_retrieval_enabled = true;
    let mut settings = SchedulerSettings::from(&runtime);
    settings.limits.max_context_bytes = input.len() + 1 + 110;
    let messages = run(&state, settings).await;
    assert_eq!(messages, [KernelMessage::User(input.into())]);
}

#[tokio::test]
async fn scheduler_limits_the_number_of_citations() {
    let state = setup_with_workspace(&["query"], Some(WORKSPACE)).await;
    let store = state.storage.as_ref().unwrap();
    for number in 0..6 {
        let id = format!("result-{number}");
        let content = format!("query result {number}");
        store
            .insert_memory_document(
                &id, SUBJECT, WORKSPACE, None, "fact", &content, &id, "v1", NOW,
            )
            .unwrap();
    }
    let profile =
        Profile::from_yaml("memory", "runtime:\n  memory_retrieval_enabled: true\n").unwrap();
    let messages = run(&state, SchedulerSettings::from(&profile.runtime)).await;
    let [
        KernelMessage::RetrievedContext(context),
        KernelMessage::User(_),
    ] = &messages[..]
    else {
        panic!("expected a retrieval message followed by current input");
    };
    let (_, json) = context.split_once('\n').unwrap();
    let citations: Vec<serde_json::Value> = serde_json::from_str(json).unwrap();
    assert_eq!(citations.len(), 4);
    assert!(messages[0].text_size() <= 4096);
}
