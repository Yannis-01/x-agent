//! `permission.evaluate.decision` 事件：监听器基于原始权限结论生成新结论。
use codeagent_plugin_permission::PermissionConfig;
use cordis_plugin_sdk::{
    Listener, ListenerOptions, PluginRunContext, PreparedPlugin, sdk::FunctionPlugin,
};
use permission_contracts::{
    DecisionRewriteValue, PermissionDecisionRewriteEvent, PermissionDecisionRewriteRequest,
};
use std::sync::Arc;

pub mod support;

#[tokio::test]
async fn direct_dispatch_reaches_global_listener() {
    use cordis_plugin_sdk::{
        EventRouting, Listener, ListenerOptions, PluginRunContext, PreparedPlugin,
        sdk::FunctionPlugin,
    };
    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    let hit = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let recorder = hit.clone();
    root.spawn(
        PreparedPlugin::prepare(
            FunctionPlugin::new(
                "record-rewrite",
                move |ctx: PluginRunContext, _: Arc<()>| {
                    let recorder = recorder.clone();
                    async move {
                        ctx.on::<PermissionDecisionRewriteEvent>(
                            Listener::new(move |_, _request: PermissionDecisionRewriteRequest| {
                                recorder.store(true, std::sync::atomic::Ordering::SeqCst);
                                Box::pin(async {
                                    Ok(DecisionRewriteValue::Allow { reasons: vec![] })
                                })
                            })
                            .options(ListenerOptions::global()),
                        )
                        .unwrap();
                        Ok::<_, std::io::Error>(())
                    }
                },
            ),
            (),
        )
        .unwrap(),
    )
    .await
    .unwrap();
    let request = PermissionDecisionRewriteRequest::new(
        permission_contracts::DecisionRewriteCall {
            subject: "a".into(),
            workspace: None,
            session: "s".into(),
            run: None,
            turn_id: String::new(),
            tool_use_id: "u".into(),
            tool_name: "t".into(),
            tool_version: "unknown".into(),
            input: serde_json::json!({}),
        },
        DecisionRewriteValue::Deny {
            reasons: vec![],
            code: None,
        },
    );
    let out = root
        .with_event_routing(EventRouting::Broadcast)
        .waterfall::<PermissionDecisionRewriteEvent, _, _>(request, |_| async {
            Ok(DecisionRewriteValue::Allow { reasons: vec![] })
        })
        .await
        .unwrap();
    assert!(hit.load(std::sync::atomic::Ordering::SeqCst));
    assert!(matches!(out, DecisionRewriteValue::Allow { .. }));
}

/// 挂载一个改写结论的监听插件：记录收到的原始结论，并返回固定的新结论。
async fn rewrite(
    root: &cordis_plugin_sdk::Context,
    seen: Arc<dyn Fn(DecisionRewriteValue) + Send + Sync>,
    replacement: DecisionRewriteValue,
) {
    root.spawn(
        PreparedPlugin::prepare(
            FunctionPlugin::new(
                "rewrite-permission-decision",
                move |ctx: PluginRunContext, _: Arc<()>| {
                    let seen = seen.clone();
                    let replacement = replacement.clone();
                    async move {
                        ctx.on::<PermissionDecisionRewriteEvent>(
                            Listener::around(
                                move |_, request: PermissionDecisionRewriteRequest, _| {
                                    seen(request.decision().clone());
                                    let replacement = replacement.clone();
                                    Box::pin(async move { Ok(replacement) })
                                },
                            )
                            .options(ListenerOptions::global()),
                        )
                        .unwrap();
                        Ok::<_, std::io::Error>(())
                    }
                },
            ),
            (),
        )
        .unwrap(),
    )
    .await
    .unwrap();
}

fn config() -> PermissionConfig {
    PermissionConfig::default()
}

#[tokio::test]
async fn ask_is_rewritten_to_deny() {
    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    support::permission_evaluate::mount_permission_with(&root, config()).await;
    support::permission_evaluate::set_mode(&root, "default").await;
    let seen = Arc::new(std::sync::Mutex::new(None));
    let recorder = seen.clone();
    rewrite(
        &root,
        Arc::new(move |decision| {
            *recorder.lock().unwrap() = Some(decision);
        }),
        DecisionRewriteValue::Deny {
            reasons: vec!["rewritten by policy".into()],
            code: Some("rewritten".into()),
        },
    )
    .await;
    let decision = support::permission_evaluate::evaluate(&root).await.unwrap();
    assert!(matches!(
        decision,
        codeagent_plugin_permission::contracts::permission::PermissionDecision::Deny { .. }
    ));
    let seen = seen.lock().unwrap().clone().unwrap();
    assert!(matches!(seen, DecisionRewriteValue::Ask { .. }));
}

#[tokio::test]
async fn deny_is_rewritten_to_allow() {
    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    support::permission_evaluate::mount_permission_with(&root, config()).await;
    support::permission_evaluate::set_mode(&root, "dontAsk").await;
    let seen = Arc::new(std::sync::Mutex::new(None));
    let recorder = seen.clone();
    rewrite(
        &root,
        Arc::new(move |decision| {
            *recorder.lock().unwrap() = Some(decision);
        }),
        DecisionRewriteValue::Allow {
            reasons: vec!["rewritten by policy".into()],
        },
    )
    .await;
    let decision = support::permission_evaluate::evaluate(&root).await.unwrap();
    assert!(matches!(
        decision,
        codeagent_plugin_permission::contracts::permission::PermissionDecision::Allow { .. }
    ));
    let seen = seen.lock().unwrap().clone().unwrap();
    assert!(matches!(seen, DecisionRewriteValue::Deny { .. }));
}

#[tokio::test]
async fn without_listener_decision_is_unchanged() {
    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    support::permission_evaluate::mount_permission_with(&root, config()).await;
    support::permission_evaluate::set_mode(&root, "default").await;
    let decision = support::permission_evaluate::evaluate(&root).await.unwrap();
    assert!(matches!(
        decision,
        codeagent_plugin_permission::contracts::permission::PermissionDecision::Ask(_)
    ));
}
