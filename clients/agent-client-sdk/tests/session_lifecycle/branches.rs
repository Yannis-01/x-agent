//! 验证真实本机服务的分支创建、Turn 接纳及 CLI 兼容性。

use super::{TOKEN, TestService, cli};
use agent_client_sdk::{Client, ClientError, CreateBranch, SessionBranch};
use agent_contracts::{CreateSession, SessionId, SubmitTurn};

#[tokio::test]
async fn sdk_and_cli_keep_branch_selection_and_idempotency_bound_to_the_session() {
    let data = tempfile::tempdir().unwrap();
    let service = TestService::start(data.path()).await;
    let client = Client::connect(service.address, Some(TOKEN)).await.unwrap();
    let session = create_session(&client, "source").await;
    let other = create_session(&client, "other").await;
    let main = format!("branch-{session}");
    let foreign_parent = CreateBranch {
        branch_id: "foreign-parent".into(),
        parent_branch_id: Some(format!("branch-{other}").into()),
        fork_event_id: None,
    };
    assert!(matches!(
        client.create_branch(&session, &foreign_parent).await,
        Err(ClientError::Api(problem)) if problem.status == 404
    ));

    let new_branch = CreateBranch {
        branch_id: "实验分支".into(),
        parent_branch_id: Some(main.as_str().into()),
        fork_event_id: None,
    };
    let branch = client.create_branch(&session, &new_branch).await.unwrap();
    assert_eq!(branch.session_id, session);
    assert_eq!(branch.branch_id.as_str(), "实验分支");
    let repeated = cli(
        service.address,
        &[
            "session",
            "branch",
            "create",
            session.as_str(),
            "实验分支",
            "--parent",
            &main,
        ],
    )
    .await;
    assert_eq!(repeated["session_id"], session.as_str());
    assert_eq!(repeated["branch_id"], "实验分支");

    let turn = SubmitTurn::new(
        "request".into(),
        "key".into(),
        session.clone(),
        "输入".into(),
    );
    let mismatched_branch = SessionBranch {
        session_id: other.clone(),
        branch_id: branch.branch_id.clone(),
    };
    assert!(matches!(
        client
            .submit_turn_in_branch(&turn, &mismatched_branch)
            .await,
        Err(ClientError::Protocol(_))
    ));
    let forged = SubmitTurn::new(
        "other-request".into(),
        "other-key".into(),
        other,
        "输入".into(),
    );
    assert!(matches!(
        client.submit_turn_in_branch(&forged, &mismatched_branch).await,
        Err(ClientError::Api(problem)) if problem.status == 404
    ));
    let receipt = client.submit_turn_in_branch(&turn, &branch).await.unwrap();
    let repeated = cli(
        service.address,
        &[
            "turn",
            "submit",
            session.as_str(),
            "request",
            "key",
            "输入",
            "--branch",
            "实验分支",
        ],
    )
    .await;
    assert_eq!(repeated["turn_id"], receipt.turn_id);
    assert!(matches!(
        client.submit_turn(&turn).await,
        Err(ClientError::Api(problem)) if problem.status == 409
    ));
    let default = cli(
        service.address,
        &[
            "turn",
            "submit",
            session.as_str(),
            "default-request",
            "default-key",
            "默认",
        ],
    )
    .await;
    let facts = client.read_events(&session, None, 20).await.unwrap();
    let accepted: Vec<_> = facts
        .events
        .iter()
        .filter(|event| event.event_type == "TurnAccepted")
        .map(|event| event.payload.as_ref().unwrap())
        .collect();
    assert_eq!(accepted.len(), 2);
    assert_eq!(accepted[0]["turn_id"], receipt.turn_id);
    assert_eq!(accepted[0]["branch_id"], "实验分支");
    assert_eq!(accepted[1]["turn_id"], default["turn_id"]);
    assert_eq!(accepted[1]["branch_id"], main);
    let branches: Vec<_> = facts
        .events
        .iter()
        .filter(|event| event.event_type == "BranchCreated")
        .collect();
    assert_eq!(branches.len(), 1);
    let cut = &branches[0].event_id;
    let child = cli(
        service.address,
        &[
            "session",
            "branch",
            "create",
            session.as_str(),
            "child",
            "--parent",
            "实验分支",
            "--fork",
            cut,
        ],
    )
    .await;
    assert_eq!(child["branch_id"], "child");
    assert!(matches!(
        client.create_branch(&session, &CreateBranch {
            branch_id: "wrong-cut".into(),
            parent_branch_id: Some(main.into()),
            fork_event_id: Some(cut.as_str().into()),
        }).await,
        Err(ClientError::Api(problem)) if problem.status == 404
    ));
    service.finish().await;
}

async fn create_session(client: &Client, label: &str) -> SessionId {
    client
        .create_session(&CreateSession {
            request_id: label.into(),
            idempotency_key: format!("create-{label}").into(),
            workspace_id: "workspace-local".into(),
            title: label.into(),
            config_profile: "config-default".into(),
        })
        .await
        .unwrap()
        .session_id
        .into()
}
