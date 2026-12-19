//! 询问之前的扩展挂点：其他插件通过 `permission-approval/request.will_ask` 补充的扩展数据，
//! 由审批插件原样带进 `request.asked`、`request.resolved` 等通知事件。
pub mod support;

use codeagent_plugin_permission_approval::ApprovalLimits;
use codeagent_plugin_permission_approval::contracts::permission_approval::*;
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext, PreparedPlugin, sdk::FunctionPlugin};
use permission_contracts::events::*;
use permission_contracts::{PermissionAskExtrasArgs, PermissionRequestWillAsk};
use serde_json::json;
use std::sync::{Arc, Mutex};
use support::permission_approval::{TestClock, reply, request};

type Log<T> = Arc<Mutex<Vec<T>>>;

fn log<T: Send + 'static>() -> Log<T> {
    Arc::new(Mutex::new(Vec::new()))
}

/// 挂一个监听事件的插件；可选地再挂一个往 extras 里写数据的 mapper。
async fn mount(
    root: &cordis_plugin_sdk::Context,
    extras: Option<serde_json::Value>,
) -> (
    Arc<Mutex<Vec<EventEnvelope<PermissionRequestAskedProperties>>>>,
    Arc<Mutex<Vec<EventEnvelope<PermissionRequestResolvedProperties>>>>,
) {
    let asked_log = log::<EventEnvelope<PermissionRequestAskedProperties>>();
    let resolved_log = log::<EventEnvelope<PermissionRequestResolvedProperties>>();
    let asked = asked_log.clone();
    let resolved = resolved_log.clone();
    root.spawn(
        PreparedPlugin::prepare(
            FunctionPlugin::new("extras-listeners", move |ctx: PluginRunContext, _: Arc<()>| {
                let asked = asked.clone();
                let resolved = resolved.clone();
                let extras = extras.clone();
                async move {
                    ctx.on::<PermissionRequestAsked>(
                        Listener::observer_sync(move |_, payload| {
                            asked.lock().unwrap().push(payload);
                            Ok(())
                        })
                        .options(ListenerOptions::global()),
                    )
                    .unwrap();
                    ctx.on::<PermissionRequestResolved>(
                        Listener::observer_sync(move |_, payload| {
                            resolved.lock().unwrap().push(payload);
                            Ok(())
                        })
                        .options(ListenerOptions::global()),
                    )
                    .unwrap();
                    if let Some(extras) = extras {
                        ctx.on::<PermissionRequestWillAsk>(
                            Listener::mapper(move |_, mut args: PermissionAskExtrasArgs| {
                                let extras = extras.clone();
                                async move {
                                    if let Some(map) = extras.as_object() {
                                        args.extras = map
                                            .iter()
                                            .map(|(k, v)| (k.clone(), v.clone()))
                                            .collect();
                                    }
                                    Ok(args)
                                }
                            })
                            .options(ListenerOptions::global()),
                        )
                        .unwrap();
                    }
                    Ok::<_, std::io::Error>(())
                }
            }),
            (),
        )
        .unwrap(),
    )
    .await
    .unwrap();
    (asked_log, resolved_log)
}

/// # Brief
/// A mapper on the will_ask waterfall adds extras; the asked event carries them unchanged and the
/// serialized payload exposes them under `extras`.
#[tokio::test]
async fn sdv_will_ask_extras_reach_the_asked_event() {
    let rt = support::permission_evaluate::runtime();
    let root = rt.context();
    let (asked_log, _resolved_log) = mount(&root, Some(json!({ "subagent": { "team": "blue" } }))).await;
    let (_owner, m) = support::permission_approval::mount(&root, Arc::new(TestClock::default()), ApprovalLimits::default()).await;

    m.create_permission_ask(request("extras")).await.unwrap();
    let asked = asked_log.lock().unwrap();
    assert_eq!(asked.len(), 1);
    assert_eq!(
        asked[0].properties.extras.get("subagent"),
        Some(&json!({ "team": "blue" }))
    );
    let payload = serde_json::to_value(&asked[0].properties).unwrap();
    assert_eq!(payload["extras"]["subagent"]["team"], "blue");
}

/// # Brief
/// Without a will_ask listener the asked event has empty extras, and the serialized payload omits
/// the field entirely.
#[tokio::test]
async fn sdv_will_ask_without_listeners_omits_extras() {
    let rt = support::permission_evaluate::runtime();
    let root = rt.context();
    let (asked_log, _resolved_log) = mount(&root, None).await;
    let (_owner, m) = support::permission_approval::mount(&root, Arc::new(TestClock::default()), ApprovalLimits::default()).await;

    m.create_permission_ask(request("plain")).await.unwrap();
    let asked = asked_log.lock().unwrap();
    assert_eq!(asked.len(), 1);
    assert!(asked[0].properties.extras.is_empty());
    let payload = serde_json::to_value(&asked[0].properties).unwrap();
    assert!(payload.get("extras").is_none(), "{payload}");
}

/// # Brief
/// The extras frozen at creation travel with the resolved event unchanged.
#[tokio::test]
async fn sdv_will_ask_extras_reach_the_resolved_event() {
    let rt = support::permission_evaluate::runtime();
    let root = rt.context();
    let (_asked_log, resolved_log) = mount(&root, Some(json!({ "origin": "worker" }))).await;
    let (_owner, m) = support::permission_approval::mount(&root, Arc::new(TestClock::default()), ApprovalLimits::default()).await;

    let receipt = m.create_permission_ask(request("resolved-extras")).await.unwrap();
    m.reply_permission_approval(reply(&receipt.request.id, "once", ReplyChoice::Once))
        .await
        .unwrap();
    let resolved = resolved_log.lock().unwrap();
    assert_eq!(resolved.len(), 1);
    assert_eq!(
        resolved[0].properties.extras.get("origin"),
        Some(&json!("worker"))
    );
}

/// # Brief
/// A retry that hits the retained request keeps the extras from the first creation; extras do not
/// take part in the idempotency comparison.
#[tokio::test]
async fn sdv_will_ask_retry_keeps_the_first_extras() {
    let rt = support::permission_evaluate::runtime();
    let root = rt.context();
    let (asked_log, _resolved_log) = mount(&root, Some(json!({ "attempt": 1 }))).await;
    let (_owner, m) = support::permission_approval::mount(&root, Arc::new(TestClock::default()), ApprovalLimits::default()).await;

    let first = m.create_permission_ask(request("retry")).await.unwrap();
    let second = m.create_permission_ask(request("retry")).await.unwrap();
    assert!(!second.created);
    assert_eq!(second.request.id, first.request.id);
    let asked = asked_log.lock().unwrap();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].properties.extras.get("attempt"), Some(&json!(1)));
}

/// # Brief
/// permission.list returns the same extras as the asked event for each pending request, so a
/// consumer can handle the list and the events with one code path. The serialized entry exposes
/// them under xtras and omits the field when a request has none.
#[tokio::test]
async fn sdv_pending_list_carries_the_same_extras_as_the_asked_event() {
    let rt = support::permission_evaluate::runtime();
    let root = rt.context();
    let (asked_log, _resolved_log) = mount(&root, Some(json!({ "subagent": { "team": "blue" } }))).await;
    let (_owner, m) = support::permission_approval::mount(&root, Arc::new(TestClock::default()), ApprovalLimits::default()).await;

    m.create_permission_ask(request("listed-extras")).await.unwrap();
    let listed = m
        .list_pending_permissions(ListPendingPermissionsQuery::default())
        .await
        .unwrap();
    assert_eq!(listed.permissions.len(), 1);
    assert_eq!(
        listed.permissions[0].extras.get("subagent"),
        Some(&json!({ "team": "blue" }))
    );
    let asked = asked_log.lock().unwrap();
    assert_eq!(listed.permissions[0].extras, asked[0].properties.extras);
    let payload = serde_json::to_value(&listed).unwrap();
    assert_eq!(payload["permissions"][0]["extras"]["subagent"]["team"], "blue");
}
