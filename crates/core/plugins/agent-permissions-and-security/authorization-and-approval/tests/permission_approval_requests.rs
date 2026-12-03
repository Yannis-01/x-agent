pub mod support;
use codeagent_plugin_authorization_and_approval::ApprovalLimits;
use permission_approval_contracts::permission_approval::*;
use std::{sync::Arc, time::Duration};
use support::permission_approval::*;
use support::permission_evaluate::runtime;

/// SDV for retained semantic creation.
/// # Brief
/// Retries return one random ID even when new-request capacity is full.
/// 这些用例沿用“配置了默认超时”的前提；未配置时永不超时的行为在 permission_approval_reply.rs 里验证。
fn limits_with_default_timeout() -> ApprovalLimits {
    ApprovalLimits {
        default_timeout: Some(std::time::Duration::from_secs(120)),
        ..Default::default()
    }
}
#[tokio::test]
async fn sdv_ask_create_idempotent() {
    let runtime = runtime();
    let root = runtime.context();
    let clock = Arc::new(TestClock::default());
    let limits = ApprovalLimits {
        pending_limit: 1,
        ..limits_with_default_timeout()
    };
    let (owner, m) = mount(&root, clock, limits).await;
    let first = m
        .create_permission_ask(access(), request("k"))
        .await
        .unwrap();
    let second = m
        .create_permission_ask(access(), request("k"))
        .await
        .unwrap();
    assert!(first.created);
    assert!(!second.created);
    assert_eq!(first.request.id, second.request.id);
    assert_eq!(second.request.state, AskState::Pending);
    assert_eq!(second.request.revision, 0);
    owner.dispose().await.unwrap();
}

/// SDV for creation-key conflicts.
/// # Brief
/// Changed binding or presentation cannot reuse the retained key.
#[tokio::test]
async fn sdv_ask_create_conflict() {
    let runtime = runtime();
    let (owner, m) = mount(
        &runtime.context(),
        Arc::new(TestClock::default()),
        limits_with_default_timeout(),
    )
    .await;
    m.create_permission_ask(access(), request("k"))
        .await
        .unwrap();
    for change in 0..2 {
        let mut r = request("k");
        if change == 0 {
            r.correlation.binding_digest = [2; 32];
        } else {
            r.presentation.message = "different".into();
        }
        assert!(matches!(
            m.create_permission_ask(access(), r).await,
            Err(ApprovalError::IdempotencyConflict)
        ));
    }
    let page = m
        .get_pending_permission_asks(
            access(),
            PendingAskQuery {
                scope: scope(),
                after: None,
                limit: 10,
            },
        )
        .await
        .unwrap();
    assert_eq!(page.requests.len(), 1);
    owner.dispose().await.unwrap();
}

/// SDV for subject, workspace, session and reply authority.
/// # Brief
/// Unauthorized operations consistently return NotFound.
#[tokio::test]
async fn sdv_ask_scope_isolation() {
    let runtime = runtime();
    let (owner, m) = mount(
        &runtime.context(),
        Arc::new(TestClock::default()),
        limits_with_default_timeout(),
    )
    .await;
    let id = m
        .create_permission_ask(access(), request("k"))
        .await
        .unwrap()
        .request
        .id;
    for change in 0..3 {
        let mut a = access();
        match change {
            0 => a.scope.subject = "bob".into(),
            1 => a.scope.workspace = Some("other".into()),
            _ => a.scope.session = Some("other".into()),
        }
        assert!(matches!(
            m.get_permission_ask(a, id.clone()).await,
            Err(ApprovalError::NotFound)
        ));
    }
    let mut readonly = access();
    readonly.can_reply = false;
    assert!(matches!(
        m.reply_permission_approval(readonly, reply(&id, "r", ReplyChoice::Once))
            .await,
        Err(ApprovalError::NotFound)
    ));
    assert_eq!(
        m.get_permission_ask(access(), id).await.unwrap().state,
        AskState::Pending
    );
    owner.dispose().await.unwrap();
}

/// SDV for the basic reply choices.
/// # Brief
/// Once approves; Reject rejects the record and cascades to other pending requests in the same scope.
#[tokio::test]
async fn sdv_ask_reply_choices() {
    let runtime = runtime();
    let (owner, m) = mount(
        &runtime.context(),
        Arc::new(TestClock::default()),
        limits_with_default_timeout(),
    )
    .await;
    for (choice, want) in [
        (ReplyChoice::Once, AskState::Approved),
        (ReplyChoice::Reject, AskState::Rejected),
    ] {
        let id = m
            .create_permission_ask(access(), request(&format!("{choice:?}")))
            .await
            .unwrap()
            .request
            .id;
        let got = m
            .reply_permission_approval(access(), reply(&id, "r", choice))
            .await
            .unwrap();
        assert!(got.applied);
        assert_eq!(got.request.state, want);
    }
    owner.dispose().await.unwrap();
}

/// SDV for the five-state by five-command matrix.
/// # Brief
/// No new user command can reverse an existing terminal decision.
#[tokio::test]
async fn sdv_ask_state_matrix() {
    for initial in [
        AskState::Pending,
        AskState::Approved,
        AskState::Rejected,
        AskState::Cancelled,
        AskState::Expired,
    ] {
        for action in 0..5 {
            let runtime = runtime();
            let clock = Arc::new(TestClock::default());
            let (owner, m) = mount(
                &runtime.context(),
                clock.clone(),
                limits_with_default_timeout(),
            )
            .await;
            let id = m
                .create_permission_ask(access(), request("k"))
                .await
                .unwrap()
                .request
                .id;
            match initial {
                AskState::Pending => {}
                AskState::Approved => {
                    m.reply_permission_approval(access(), reply(&id, "seed", ReplyChoice::Once))
                        .await
                        .unwrap();
                }
                AskState::Rejected => {
                    m.reply_permission_approval(access(), reply(&id, "seed", ReplyChoice::Reject))
                        .await
                        .unwrap();
                }
                AskState::Cancelled => {
                    m.cancel_permission_ask(
                        access(),
                        CancelAsk {
                            request_id: id.clone(),
                            command_id: "seed".into(),
                        },
                    )
                    .await
                    .unwrap();
                }
                AskState::Expired => {
                    clock.advance(120000);
                    assert_eq!(
                        m.get_permission_ask(access(), id.clone())
                            .await
                            .unwrap()
                            .state,
                        AskState::Expired
                    );
                }
            }
            if action == 4 {
                clock.advance(120000);
                let got = m.get_permission_ask(access(), id.clone()).await.unwrap();
                assert_eq!(
                    got.state,
                    if initial == AskState::Pending {
                        AskState::Expired
                    } else {
                        initial
                    }
                );
            } else {
                let result = if action == 3 {
                    m.cancel_permission_ask(
                        access(),
                        CancelAsk {
                            request_id: id.clone(),
                            command_id: "new".into(),
                        },
                    )
                    .await
                } else {
                    m.reply_permission_approval(
                        access(),
                        reply(
                            &id,
                            "new",
                            [ReplyChoice::Once, ReplyChoice::Always, ReplyChoice::Reject][action],
                        ),
                    )
                    .await
                };
                if initial != AskState::Pending {
                    assert!(matches!(result,Err(ApprovalError::AlreadyFinalized(s))if s==initial));
                } else if action == 1 {
                    assert!(matches!(result, Err(ApprovalError::InvalidChoice)));
                } else {
                    assert_eq!(
                        result.unwrap().request.state,
                        if action == 2 {
                            AskState::Rejected
                        } else if action == 3 {
                            AskState::Cancelled
                        } else {
                            AskState::Approved
                        }
                    );
                }
            }
            owner.dispose().await.unwrap();
        }
    }
}

/// SDV for command replay and shared cancellation keys.
/// # Brief
/// Same content replays; changed content or operation conflicts.
#[tokio::test]
async fn sdv_ask_reply_replay() {
    let runtime = runtime();
    let (owner, m) = mount(
        &runtime.context(),
        Arc::new(TestClock::default()),
        limits_with_default_timeout(),
    )
    .await;
    let id = m
        .create_permission_ask(access(), request("k"))
        .await
        .unwrap()
        .request
        .id;
    let r = reply(&id, "cmd", ReplyChoice::Once);
    let first = m
        .reply_permission_approval(access(), r.clone())
        .await
        .unwrap();
    let again = m
        .reply_permission_approval(access(), r.clone())
        .await
        .unwrap();
    assert!(!again.applied);
    assert!(again.replayed);
    assert_eq!(again.decision_id, first.decision_id);
    assert_eq!(again.accepted_revision, first.accepted_revision);
    let mut changed = r;
    changed.message = Some("changed".into());
    assert!(matches!(
        m.reply_permission_approval(access(), changed).await,
        Err(ApprovalError::IdempotencyConflict)
    ));
    assert!(matches!(
        m.cancel_permission_ask(
            access(),
            CancelAsk {
                request_id: id,
                command_id: "cmd".into()
            }
        )
        .await,
        Err(ApprovalError::IdempotencyConflict)
    ));
    owner.dispose().await.unwrap();
}

/// SDV for a single winning terminal decision.
/// # Brief
/// Reply races cancellation without overwriting the winner.
#[tokio::test]
async fn sdv_ask_terminal_race() {
    let runtime = runtime();
    let (owner, m) = mount(
        &runtime.context(),
        Arc::new(TestClock::default()),
        limits_with_default_timeout(),
    )
    .await;
    let id = m
        .create_permission_ask(access(), request("k"))
        .await
        .unwrap()
        .request
        .id;
    let (x, y) = tokio::join!(
        m.reply_permission_approval(access(), reply(&id, "r", ReplyChoice::Once)),
        m.cancel_permission_ask(
            access(),
            CancelAsk {
                request_id: id.clone(),
                command_id: "c".into()
            }
        )
    );
    assert!(matches!(
        (&x, &y),
        (Ok(_), Err(ApprovalError::AlreadyFinalized(_)))
            | (Err(ApprovalError::AlreadyFinalized(_)), Ok(_))
    ));
    owner.dispose().await.unwrap();
}

/// SDV for reply arriving after observation.
/// # Brief
/// An already established waiter sees the committed result.
#[tokio::test]
async fn sdv_ask_waiter() {
    let runtime = runtime();
    let (owner, m) = mount(
        &runtime.context(),
        Arc::new(TestClock::default()),
        limits_with_default_timeout(),
    )
    .await;
    let id = m
        .create_permission_ask(access(), request("k"))
        .await
        .unwrap()
        .request
        .id;
    let mut wait = Box::pin(m.wait_permission_approval(access(), id.clone()));
    pending(wait.as_mut()).await;
    m.reply_permission_approval(access(), reply(&id, "r", ReplyChoice::Once))
        .await
        .unwrap();
    assert_eq!(wait.await.unwrap().state, AskState::Approved);
    owner.dispose().await.unwrap();
}

/// SDV for reply preceding observation.
/// # Brief
/// Waiting reads the stored terminal result without another notification.
#[tokio::test]
async fn sdv_ask_reply_before_wait() {
    let runtime = runtime();
    let (owner, m) = mount(
        &runtime.context(),
        Arc::new(TestClock::default()),
        limits_with_default_timeout(),
    )
    .await;
    let id = m
        .create_permission_ask(access(), request("k"))
        .await
        .unwrap()
        .request
        .id;
    m.reply_permission_approval(access(), reply(&id, "r", ReplyChoice::Once))
        .await
        .unwrap();
    assert_eq!(
        m.wait_permission_approval(access(), id)
            .await
            .unwrap()
            .state,
        AskState::Approved
    );
    owner.dispose().await.unwrap();
}

/// SDV for independent result observers.
/// # Brief
/// Dropping one observer does not cancel the request or another observer.
#[tokio::test]
async fn sdv_ask_multiple_waiters() {
    let runtime = runtime();
    let (owner, m) = mount(
        &runtime.context(),
        Arc::new(TestClock::default()),
        limits_with_default_timeout(),
    )
    .await;
    let id = m
        .create_permission_ask(access(), request("k"))
        .await
        .unwrap()
        .request
        .id;
    let mut a = Box::pin(m.wait_permission_approval(access(), id.clone()));
    let mut b = Box::pin(m.wait_permission_approval(access(), id.clone()));
    pending(a.as_mut()).await;
    pending(b.as_mut()).await;
    drop(a);
    assert_eq!(
        m.get_permission_ask(access(), id.clone())
            .await
            .unwrap()
            .state,
        AskState::Pending
    );
    m.reply_permission_approval(access(), reply(&id, "r", ReplyChoice::Reject))
        .await
        .unwrap();
    assert_eq!(b.await.unwrap().state, AskState::Rejected);
    owner.dispose().await.unwrap();
}

/// SDV for the exact deadline boundary.
/// # Brief
/// New reply, cancel, query and wait consistently see Expired.
#[tokio::test]
async fn sdv_ask_deadline_boundary() {
    let runtime = runtime();
    let clock = Arc::new(TestClock::default());
    let (owner, m) = mount(
        &runtime.context(),
        clock.clone(),
        limits_with_default_timeout(),
    )
    .await;
    let id = m
        .create_permission_ask(access(), request("k"))
        .await
        .unwrap()
        .request
        .id;
    clock.advance(120000);
    assert!(matches!(
        m.reply_permission_approval(access(), reply(&id, "r", ReplyChoice::Once))
            .await,
        Err(ApprovalError::AlreadyFinalized(AskState::Expired))
    ));
    assert!(matches!(
        m.cancel_permission_ask(
            access(),
            CancelAsk {
                request_id: id.clone(),
                command_id: "c".into()
            }
        )
        .await,
        Err(ApprovalError::AlreadyFinalized(AskState::Expired))
    ));
    assert_eq!(
        m.get_permission_ask(access(), id.clone())
            .await
            .unwrap()
            .state,
        AskState::Expired
    );
    assert_eq!(
        m.wait_permission_approval(access(), id)
            .await
            .unwrap()
            .state,
        AskState::Expired
    );
    owner.dispose().await.unwrap();
}

/// SDV for bounded request and waiter admission.
/// # Brief
/// Limits reject excess work while preserving existing requests.
#[tokio::test]
async fn sdv_ask_limits() {
    let runtime = runtime();
    let limits = ApprovalLimits {
        pending_limit: 1,
        per_scope_limit: 1,
        waiter_limit: 1,
        per_request_waiter_limit: 1,
        page_limit: 1,
        ..limits_with_default_timeout()
    };
    let (owner, m) = mount(&runtime.context(), Arc::new(TestClock::default()), limits).await;
    // 配置为 0 表示永不超时，不再视为错误；超出上限的值仍然被拒绝。
    for duration in [Duration::MAX] {
        let mut r = request("invalid");
        r.timeout = Some(duration);
        assert!(matches!(
            m.create_permission_ask(access(), r).await,
            Err(ApprovalError::InvalidRequest(_))
        ));
    }
    let id = m
        .create_permission_ask(access(), request("k"))
        .await
        .unwrap()
        .request
        .id;
    assert!(matches!(
        m.create_permission_ask(access(), request("extra")).await,
        Err(ApprovalError::CapacityExceeded)
    ));
    assert!(matches!(
        m.get_pending_permission_asks(
            access(),
            PendingAskQuery {
                scope: scope(),
                after: None,
                limit: 2
            }
        )
        .await,
        Err(ApprovalError::CapacityExceeded)
    ));
    let mut a = Box::pin(m.wait_permission_approval(access(), id.clone()));
    pending(a.as_mut()).await;
    assert!(matches!(
        m.wait_permission_approval(access(), id.clone()).await,
        Err(ApprovalError::CapacityExceeded)
    ));
    drop(a);
    m.cancel_permission_ask(
        access(),
        CancelAsk {
            request_id: id,
            command_id: "c".into(),
        },
    )
    .await
    .unwrap();
    owner.dispose().await.unwrap();
}

/// SDV for retained terminal records.
/// # Brief
/// Expired retention removes future queries without losing an observer's terminal value.
#[tokio::test]
async fn sdv_ask_retention() {
    let runtime = runtime();
    let clock = Arc::new(TestClock::default());
    let limits = ApprovalLimits {
        retention: Duration::from_millis(10),
        ..limits_with_default_timeout()
    };
    let (owner, m) = mount(&runtime.context(), clock.clone(), limits).await;
    let id = m
        .create_permission_ask(access(), request("k"))
        .await
        .unwrap()
        .request
        .id;
    let mut wait = Box::pin(m.wait_permission_approval(access(), id.clone()));
    pending(wait.as_mut()).await;
    m.reply_permission_approval(access(), reply(&id, "r", ReplyChoice::Once))
        .await
        .unwrap();
    clock.advance(11);
    assert!(matches!(
        m.get_permission_ask(access(), id).await,
        Err(ApprovalError::NotFound)
    ));
    assert_eq!(wait.await.unwrap().state, AskState::Approved);
    owner.dispose().await.unwrap();
}

/// SDV for notification failure isolation.
/// # Brief
/// A failing real event listener cannot roll back approval or local observation.
#[tokio::test]
async fn sdv_ask_event_failure() {
    use cordis_plugin_sdk::{
        CallbackError, Listener, ListenerOptions, PluginRunContext, PreparedPlugin,
        sdk::FunctionPlugin,
    };
    use permission_approval_contracts::services::permission::events::{
        PermissionReplied, PermissionRepliedProperties,
    };
    let runtime = runtime();
    let root = runtime.context();
    let observer = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "failing-projection",
                    |ctx: PluginRunContext, _: Arc<()>| async move {
                        ctx.on::<PermissionReplied>(
                            Listener::observer_sync(|_, _: PermissionRepliedProperties| {
                                Err(CallbackError::new("offline"))
                            })
                            .options(ListenerOptions::global()),
                        )
                        .unwrap();
                        Ok::<_, std::io::Error>(())
                    },
                ),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let (owner, m) = mount(
        &root,
        Arc::new(TestClock::default()),
        limits_with_default_timeout(),
    )
    .await;
    let id = m
        .create_permission_ask(access(), request("k"))
        .await
        .unwrap()
        .request
        .id;
    let mut wait = Box::pin(m.wait_permission_approval(access(), id.clone()));
    pending(wait.as_mut()).await;
    m.reply_permission_approval(access(), reply(&id, "r", ReplyChoice::Once))
        .await
        .unwrap();
    assert_eq!(wait.await.unwrap().state, AskState::Approved);
    assert_eq!(
        m.get_permission_ask(access(), id).await.unwrap().state,
        AskState::Approved
    );
    owner.dispose().await.unwrap();
    observer.dispose().await.unwrap();
}
