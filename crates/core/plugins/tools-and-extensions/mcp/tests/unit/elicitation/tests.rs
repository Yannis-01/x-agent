//! 问询的登记、等待与答复。

use super::*;
use mcp_contracts::ElicitationAction;

fn wait_form(
    registry: &Arc<ElicitationRegistry>,
    server: &'static str,
) -> tokio::task::JoinHandle<Reply> {
    let registry = Arc::clone(registry);
    tokio::spawn(async move {
        registry
            .wait(
                server,
                "please confirm",
                None,
                McpElicitationMode::Form {
                    requested_schema: serde_json::json!({ "type": "object" }),
                },
                Duration::from_secs(10),
            )
            .await
    })
}

#[tokio::test]
async fn a_pending_question_is_listed_until_it_is_answered() {
    let registry = ElicitationRegistry::new();
    let waiter = wait_form(&registry, "alpha");
    tokio::task::yield_now().await;

    let listed = registry.list();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].server, "alpha");
    assert_eq!(listed[0].message, "please confirm");
    assert!(matches!(listed[0].mode, McpElicitationMode::Form { .. }));

    registry
        .reply(
            "alpha",
            None,
            ElicitationAction::Accept,
            Some(serde_json::json!({ "ok": true })),
        )
        .unwrap();
    assert_eq!(
        waiter.await.unwrap(),
        Reply::Accept(serde_json::json!({ "ok": true }))
    );
    assert!(registry.list().is_empty());
}

#[tokio::test]
async fn replies_are_matched_by_server_and_identifier() {
    let registry = ElicitationRegistry::new();
    let first = wait_form(&registry, "alpha");
    let second = wait_form(&registry, "beta");
    tokio::task::yield_now().await;
    assert_eq!(registry.list().len(), 2);

    // 别的服务器不能替它答复；带了标识而标识对不上时也找不到。
    assert!(
        registry
            .reply("gamma", None, ElicitationAction::Decline, None)
            .is_err()
    );
    assert!(
        registry
            .reply("alpha", Some("missing"), ElicitationAction::Decline, None)
            .is_err()
    );

    registry
        .reply("beta", None, ElicitationAction::Decline, None)
        .unwrap();
    assert_eq!(second.await.unwrap(), Reply::Decline);
    assert_eq!(registry.list().len(), 1);

    registry
        .reply("alpha", None, ElicitationAction::Cancel, None)
        .unwrap();
    assert_eq!(first.await.unwrap(), Reply::Cancel);
}

#[tokio::test]
async fn an_unanswered_question_is_cancelled_after_the_wait() {
    let registry = ElicitationRegistry::new();
    let reply = registry
        .wait(
            "alpha",
            "message",
            Some("id-1"),
            McpElicitationMode::Url {
                url: "https://example.test".to_owned(),
            },
            Duration::from_millis(20),
        )
        .await;
    assert_eq!(reply, Reply::Cancel);
    assert!(registry.list().is_empty());
}

#[test]
fn disconnecting_a_server_cancels_its_questions() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    runtime.block_on(async {
        let registry = ElicitationRegistry::new();
        let waiter = wait_form(&registry, "alpha");
        tokio::task::yield_now().await;
        registry.cancel_server("alpha");
        assert_eq!(waiter.await.unwrap(), Reply::Cancel);
        assert!(registry.list().is_empty());
    });
}
