use super::*;

#[tokio::test]
async fn reuses_workspace_and_session_nodes_without_merging_distinct_workspaces() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let process = ProcessScope::new(runtime.context());
    let workspace = process.workspace("workspace-a").unwrap();
    let again = process.workspace("workspace-a").unwrap();
    assert_eq!(
        workspace.node.observation("first").scope,
        again.node.observation("again").scope
    );
    let session = workspace.session("session-1");
    let same_session = again.session("session-1");
    assert_eq!(
        session.0.observation("first").scope,
        same_session.0.observation("again").scope
    );
    let different = process
        .workspace("workspace-b")
        .unwrap()
        .session("session-1");
    assert_ne!(
        session.0.observation("first").scope,
        different.0.observation("different").scope
    );
}

#[tokio::test]
async fn reports_to_ancestors_cancels_descendants_and_removes_observers() {
    let report = demonstrate().await.unwrap();
    let mut finished: Vec<_> = report.finished.iter().map(|(label, _)| *label).collect();
    finished.sort_unstable();
    assert_eq!(finished, ["agent", "session", "tool", "turn", "workspace"]);
    let expected = DemoOrigin {
        workspace: Some("workspace-a"),
        session: Some("session-1"),
        turn: Some("turn-1"),
        execution: Some("execution-1"),
        agent_run: Some("agent-1"),
        tool_call: Some("tool-1"),
        attempt: Some(1),
    };
    assert!(
        report
            .finished
            .iter()
            .all(|(_, origin)| origin == &expected)
    );
    let mut cancelled = report.cancelled;
    cancelled.sort_unstable();
    assert_eq!(
        cancelled,
        ["agent", "sibling-agent", "sibling-tool", "tool", "turn"]
    );
    assert_eq!(report.after_dispose, report.finished.len());
    assert_eq!(report.output, "CORDIS");
    assert!(report.task_stopped);
}

#[tokio::test]
async fn shared_tool_keeps_concurrent_session_bindings_separate() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let process = ProcessScope::new(root.clone());
    let workspace = process.workspace("workspace-a").unwrap();
    let first_session = workspace.session("session-1");
    let second_session = workspace.session("session-2");
    let first_tool = first_session
        .turn("turn-1", "execution-1")
        .agent("agent-1")
        .tool("tool-1", 1);
    let second_tool = second_session
        .turn("turn-2", "execution-2")
        .agent("agent-2")
        .tool("tool-2", 1);
    let receipts = Arc::new(Receipts::default());
    let observer = root
        .plugin(
            ObserverPlugin,
            ObserverConfig {
                points: vec![
                    first_session.0.observation("first"),
                    second_session.0.observation("second"),
                ],
                receipts: receipts.clone(),
            },
        )
        .await
        .unwrap();
    let provider = root.plugin(SharedToolPlugin, ()).await.unwrap();
    let first_feedback = first_tool.feedback();
    let second_feedback = second_tool.feedback();
    let first_service = root.get::<SharedTool>().unwrap();
    let second_service = root.get::<SharedTool>().unwrap();
    let first = first_service.call_async(move |tool, _caller| async move {
        tool.run("first".to_owned(), first_feedback).await
    });
    let second = second_service.call_async(move |tool, _caller| async move {
        tool.run("second".to_owned(), second_feedback).await
    });
    let (first_result, second_result) = tokio::join!(first, second);
    assert_eq!(first_result.unwrap().unwrap(), "FIRST");
    assert_eq!(second_result.unwrap().unwrap(), "SECOND");
    let observed = receipts.finished.lock().unwrap().clone();
    assert_eq!(observed.len(), 2);
    assert!(observed.iter().any(|(label, origin)| *label == "first"
        && origin.session == Some("session-1")
        && origin.tool_call == Some("tool-1")));
    assert!(observed.iter().any(|(label, origin)| *label == "second"
        && origin.session == Some("session-2")
        && origin.tool_call == Some("tool-2")));
    observer.dispose().await.unwrap();
    provider.dispose().await.unwrap();
}
