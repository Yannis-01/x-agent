//! 注册表行为：注册/列表/分发、别名、冲突、陈旧安全的移除。

use codeagent_plugin_slash_command::SlashCommandRegistry;
use core_contracts::CancellationToken;
use skill_command_contracts::{
    SlashCommandContext, SlashCommandError, SlashCommandHandler, SlashCommandResult,
};
use skill_command_contracts::{
    SlashCommandOrigin, SlashCommandRegistration, SlashCommandRegistryService,
};
use std::{future::Future, pin::Pin, sync::Arc};

struct Echo(&'static str);

impl SlashCommandHandler for Echo {
    fn execute<'a>(
        &'a self,
        raw_args: &'a str,
        _context: &'a SlashCommandContext<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<SlashCommandResult, SlashCommandError>> + Send + 'a>>
    {
        Box::pin(async move { Ok(SlashCommandResult::Text(format!("{}:{raw_args}", self.0))) })
    }
}

fn context() -> SlashCommandContext<'static> {
    SlashCommandContext {
        directory: None,
        session_id: Some("session-1"),
        cancellation: CancellationToken::default(),
    }
}

/// 持有另一条命令注册句柄的处理器。句柄在命令注册之后才放进去，
/// 所以用 `Mutex<Option<_>>` 延迟绑定。
struct HoldsRegistration(std::sync::Mutex<Option<SlashCommandRegistration>>);

impl SlashCommandHandler for HoldsRegistration {
    fn execute<'a>(
        &'a self,
        _raw_args: &'a str,
        _context: &'a SlashCommandContext<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<SlashCommandResult, SlashCommandError>> + Send + 'a>>
    {
        Box::pin(async move { Ok(SlashCommandResult::Text("holder".into())) })
    }
}

#[test]
fn unregistering_a_handler_that_owns_another_registration_does_not_deadlock() {
    // A handler may legitimately hold the registration of another command (a
    // plugin that contributes several commands and keeps the handles together).
    // Dropping the outer entry then drops the inner handle, whose destructor
    // re-enters the same registry. That re-entry must happen after the lock is
    // released, or the outer unregister waits forever on the lock it holds.
    let registry = Arc::new(SlashCommandRegistryService::new(SlashCommandRegistry::new()));
    let inner = registry
        .register(
            "inner",
            "held by the outer handler",
            &[],
            Arc::new(Echo("inner")),
        )
        .unwrap();
    let holder = Arc::new(HoldsRegistration(std::sync::Mutex::new(None)));
    let outer = registry
        .register("outer", "holds the inner registration", &[], holder.clone())
        .unwrap();
    *holder.0.lock().unwrap() = Some(inner);
    // The registry must be the last owner of the handler, otherwise dropping
    // the outer entry would not destroy it and the inner handle would survive.
    drop(holder);

    // Dropping the outer handle removes "outer" and destroys the holder, which
    // drops the inner handle and removes "inner". Before the fix this line
    // deadlocked; the test has no timeout, so a regression hangs visibly.
    drop(outer);

    let names: Vec<String> = registry
        .list()
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    assert!(
        names.is_empty(),
        "both commands must be gone, found {names:?}"
    );
    assert!(
        registry
            .register("outer", "free again", &[], Arc::new(Echo("outer")))
            .is_ok(),
        "the registry lock must be usable again"
    );
}

#[tokio::test]
async fn registers_lists_and_dispatches_by_name_and_alias() {
    let service = SlashCommandRegistryService::new(SlashCommandRegistry::new());
    let _registration = service
        .register("skills", "list skills", &["sk"], Arc::new(Echo("skills")))
        .unwrap();

    let listed = service.list();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, "skills");
    assert_eq!(listed[0].aliases, ["sk"]);

    let result = service
        .dispatch("skills", "on demo", &context())
        .await
        .unwrap();
    assert_eq!(result, SlashCommandResult::Text("skills:on demo".into()));
    let result = service.dispatch("sk", "", &context()).await.unwrap();
    assert_eq!(result, SlashCommandResult::Text("skills:".into()));
}

#[tokio::test]
async fn dispatches_a_raw_line_and_reports_unknown_commands() {
    let service = SlashCommandRegistryService::new(SlashCommandRegistry::new());
    let _registration = service
        .register("commands", "list commands", &[], Arc::new(Echo("commands")))
        .unwrap();

    let result = service
        .dispatch_line("  /commands team:fix 42  ", &context())
        .await
        .unwrap();
    assert_eq!(
        result,
        SlashCommandResult::Text("commands:team:fix 42".into())
    );

    assert!(matches!(
        service.dispatch_line("/nope", &context()).await,
        Err(SlashCommandError::Unknown(name)) if name == "nope"
    ));
    assert!(matches!(
        service.dispatch_line("plain text", &context()).await,
        Err(SlashCommandError::InvalidArgument(_, _))
    ));
    assert!(matches!(
        service.dispatch_line("/", &context()).await,
        Err(SlashCommandError::InvalidArgument(_, _))
    ));
}

#[tokio::test]
async fn rejects_conflicts_and_invalid_names_atomically() {
    let service = SlashCommandRegistryService::new(SlashCommandRegistry::new());
    let _first = service
        .register("skills", "first", &["sk"], Arc::new(Echo("first")))
        .unwrap();

    assert!(matches!(
        service.register("skills", "dup", &[], Arc::new(Echo("dup"))),
        Err(SlashCommandError::Conflict(name)) if name == "skills"
    ));
    // 与已有别名冲突同样会失败。
    assert!(matches!(
        service.register("other", "dup alias", &["sk"], Arc::new(Echo("dup"))),
        Err(SlashCommandError::Conflict(name)) if name == "sk"
    ));
    // 非法名称在触及注册表之前就会被拒绝。
    assert!(matches!(
        service.register("Bad Name", "invalid", &[], Arc::new(Echo("x"))),
        Err(SlashCommandError::InvalidName(_))
    ));
    assert!(service.list().len() == 1);
}

#[tokio::test]
async fn names_with_uppercase_letters_are_accepted_and_matched_exactly() {
    // The asset validators accept ASCII upper case, so the registry must too:
    // otherwise a command the catalogue lists can never be registered as a
    // slash command. Matching stays exact, as it does in the catalogues.
    let service = SlashCommandRegistryService::new(SlashCommandRegistry::new());
    let _upper = service
        .register("Deploy", "ship it", &["ShipIt"], Arc::new(Echo("upper")))
        .unwrap();
    let _lower = service
        .register(
            "deploy",
            "a different command",
            &[],
            Arc::new(Echo("lower")),
        )
        .unwrap();

    assert_eq!(
        service.dispatch("Deploy", "", &context()).await.unwrap(),
        SlashCommandResult::Text("upper:".into())
    );
    assert_eq!(
        service.dispatch("deploy", "", &context()).await.unwrap(),
        SlashCommandResult::Text("lower:".into())
    );
    assert_eq!(
        service
            .dispatch_line("/ShipIt now", &context())
            .await
            .unwrap(),
        SlashCommandResult::Text("upper:now".into())
    );
    // Names the asset validators also reject stay rejected: a space, a slash.
    for bad in ["Bad Name", "bad/name", "bad\\name", "bad..name", ""] {
        assert!(
            matches!(
                service.register(bad, "invalid", &[], Arc::new(Echo("x"))),
                Err(SlashCommandError::InvalidName(_))
            ),
            "{bad:?} must be rejected"
        );
    }
}

#[tokio::test]
async fn dropping_a_registration_unregisters_and_stale_handles_cannot_remove_newer_commands() {
    let service = SlashCommandRegistryService::new(SlashCommandRegistry::new());
    let registration = service
        .register("skills", "first", &["sk"], Arc::new(Echo("first")))
        .unwrap();
    // 模拟插件代次结束：句柄被 drop。
    drop(registration);
    assert!(service.list().is_empty());
    assert!(matches!(
        service.dispatch("skills", "", &context()).await,
        Err(SlashCommandError::Unknown(_))
    ));

    // 同名的新注册必须能在陈旧句柄下存活。
    let newer = service
        .register("skills", "second", &[], Arc::new(Echo("second")))
        .unwrap();
    let stale = SlashCommandRegistration::stale(&service, "skills", newer.generation() - 1);
    drop(stale);
    let result = service.dispatch("skills", "", &context()).await.unwrap();
    assert_eq!(result, SlashCommandResult::Text("second:".into()));
}

#[tokio::test]
async fn the_registry_records_the_origin_of_each_registration() {
    // Which side of a shared name actually runs is decided by who registered
    // first. Consumers such as the Skill tool must not have to infer that from
    // the description text, so the registry records the origin as filed.
    let service = SlashCommandRegistryService::new(SlashCommandRegistry::new());
    let _skill = service
        .register_as(
            "deploy",
            "same text",
            &[],
            SlashCommandOrigin::Skill,
            Arc::new(Echo("skill")),
        )
        .unwrap();
    let _other = service
        .register("plugin-cmd", "from a plugin", &[], Arc::new(Echo("plugin")))
        .unwrap();

    assert_eq!(service.origin_of("deploy"), Some(SlashCommandOrigin::Skill));
    // `register` files under `Other`: the registry cannot know where a
    // third-party plugin's command came from.
    assert_eq!(
        service.origin_of("plugin-cmd"),
        Some(SlashCommandOrigin::Other)
    );
    assert_eq!(service.origin_of("missing"), None);
    let listed = service.list();
    assert_eq!(
        listed.iter().find(|c| c.name == "deploy").map(|c| c.origin),
        Some(SlashCommandOrigin::Skill)
    );
}

#[tokio::test]
async fn updating_a_description_keeps_the_name_and_its_handler() {
    // A description change must not go through "unregister, then register
    // again": between the two steps the name is free, and a same-named asset
    // from another synchroniser can take it. The description is updated in
    // place instead, so the name never leaves the registry.
    let service = SlashCommandRegistryService::new(SlashCommandRegistry::new());
    let mut registration = service
        .register_as(
            "deploy",
            "old description",
            &[],
            SlashCommandOrigin::Skill,
            Arc::new(Echo("skill")),
        )
        .unwrap();

    assert!(registration.update_description("new description"));

    // The name is still taken, still held by the skill, and still runs the
    // skill's handler.
    assert_eq!(service.origin_of("deploy"), Some(SlashCommandOrigin::Skill));
    assert!(
        service
            .register_as(
                "deploy",
                "the command",
                &[],
                SlashCommandOrigin::Command,
                Arc::new(Echo("command"))
            )
            .is_err(),
        "the name must not have been released by the update"
    );
    let listed = service.list();
    assert_eq!(listed[0].description, "new description");
    assert_eq!(
        service.dispatch("deploy", "", &context()).await.unwrap(),
        SlashCommandResult::Text("skill:".into())
    );
    assert_eq!(registration.description(), "new description");
}

#[tokio::test]
async fn a_stale_registration_cannot_update_the_description() {
    // The update is generation-checked: a handle whose registration has been
    // replaced must not overwrite the new registration's description.
    let service = SlashCommandRegistryService::new(SlashCommandRegistry::new());
    let first = service
        .register("deploy", "first", &[], Arc::new(Echo("first")))
        .unwrap();
    let mut stale = SlashCommandRegistration::stale(&service, "deploy", first.generation());
    drop(first);
    let _second = service
        .register("deploy", "second", &[], Arc::new(Echo("second")))
        .unwrap();

    assert!(!stale.update_description("overwritten"));
    assert_eq!(service.list()[0].description, "second");
}

#[tokio::test]
async fn a_retired_registry_takes_no_new_registration_or_call() {
    // Withdrawing the service publication only stops new callers from finding
    // the registry. Callers that already hold a reference could keep using it,
    // and contributors' registration handles would stay valid, so the registry
    // is retired explicitly and refuses everything from then on.
    let service = SlashCommandRegistryService::new(SlashCommandRegistry::new());
    let registration = service
        .register("skills", "list skills", &[], Arc::new(Echo("skills")))
        .unwrap();
    service.retire().await;

    // No new registrations.
    assert!(
        service
            .register("other", "x", &[], Arc::new(Echo("other")))
            .is_err()
    );
    // No new calls, with an explicit reason rather than "unknown command".
    let error = service
        .dispatch("skills", "", &context())
        .await
        .unwrap_err();
    assert!(
        matches!(error, SlashCommandError::Failed(ref name, ref reason) if name == "skills" && reason.contains("retired")),
        "{error:?}"
    );
    assert!(service.list().is_empty());
    // The contributor's handle is harmless: dropping it changes nothing.
    drop(registration);
    assert!(service.list().is_empty());
    // Retiring twice is safe.
    service.retire().await;
}

/// A handler that signals when it has started and then waits until the test
/// releases it, so a call can be kept in flight for as long as the test needs.
struct Gated {
    started: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
    finished: Arc<std::sync::atomic::AtomicBool>,
}

impl SlashCommandHandler for Gated {
    fn execute<'a>(
        &'a self,
        _raw_args: &'a str,
        _context: &'a SlashCommandContext<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<SlashCommandResult, SlashCommandError>> + Send + 'a>>
    {
        Box::pin(async move {
            self.started.notify_one();
            self.release.notified().await;
            self.finished
                .store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(SlashCommandResult::Text("done".into()))
        })
    }
}

#[tokio::test]
async fn retiring_waits_for_a_call_that_is_already_running() {
    // Removing the registry's entries does not stop a handler that has already
    // started: it is kept alive by the caller's future. Retire therefore closes
    // admission and then waits until every accepted call has finished, so when
    // it returns no handler is still running.
    let service = SlashCommandRegistryService::new(SlashCommandRegistry::new());
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let _registration = service
        .register(
            "slow",
            "waits for the test",
            &[],
            Arc::new(Gated {
                started: Arc::clone(&started),
                release: Arc::clone(&release),
                finished: Arc::clone(&finished),
            }),
        )
        .unwrap();

    // Admit one call and wait until its handler has actually started. A future
    // does nothing until it is polled, so without this wait retire would run
    // before the call was ever admitted and find nothing to wait for.
    let context = context();
    let call = service.dispatch("slow", "", &context);
    tokio::pin!(call);
    tokio::select! {
        () = started.notified() => {}
        result = &mut call => panic!("the call finished before it was released: {result:?}"),
    }

    // Retire must not complete while the handler is still running.
    let retiring = service.retire();
    tokio::pin!(retiring);
    tokio::select! {
        () = &mut retiring => panic!("retire returned while a handler was still running"),
        () = tokio::task::yield_now() => {}
    }
    assert!(!finished.load(std::sync::atomic::Ordering::SeqCst));

    // Let the handler finish; then both the call and retire complete.
    release.notify_one();
    assert_eq!(call.await.unwrap(), SlashCommandResult::Text("done".into()));
    retiring.await;
    assert!(finished.load(std::sync::atomic::Ordering::SeqCst));
}

#[tokio::test]
async fn a_dispatch_future_dropped_before_it_is_polled_does_not_block_retiring() {
    // A call is counted as in flight when its future is created. If the guard
    // that undoes the count were only created once the future is polled, a
    // future dropped before its first poll would leave the count raised for
    // ever and retiring would wait for a handler that never ran.
    let service = SlashCommandRegistryService::new(SlashCommandRegistry::new());
    let _registration = service
        .register("skills", "list skills", &[], Arc::new(Echo("skills")))
        .unwrap();

    // Create the call and drop it without ever polling it.
    drop(service.dispatch("skills", "", &context()));

    // Retiring must still complete: nothing is actually running.
    let retiring = service.retire();
    tokio::pin!(retiring);
    tokio::select! {
        () = &mut retiring => {}
        () = tokio::time::sleep(std::time::Duration::from_secs(5)) => {
            panic!("retiring never completed: the dropped call was still counted as in flight")
        }
    }
}

#[tokio::test]
async fn every_retiring_waiter_is_released_when_the_last_call_ends() {
    // More than one caller may be waiting for the registry to drain. When the
    // last in-flight call ends, all of them must be woken; waking only one
    // would leave the others waiting for ever.
    let service = SlashCommandRegistryService::new(SlashCommandRegistry::new());
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let _registration = service
        .register(
            "slow",
            "waits for the test",
            &[],
            Arc::new(Gated {
                started: Arc::clone(&started),
                release: Arc::clone(&release),
                finished: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            }),
        )
        .unwrap();

    // One call, in flight. The call must be polled for its handler to start,
    // so waiting for the "started" signal and polling the call are driven
    // together; waiting for the signal alone would never let the call run.
    let context = context();
    let call = service.dispatch("slow", "", &context);
    tokio::pin!(call);
    tokio::select! {
        () = started.notified() => {}
        result = &mut call => panic!("the call finished before it was released: {result:?}"),
    }

    // Two waiters, both waiting for the call to end.
    let first = service.retire();
    let second = service.retire();
    tokio::pin!(first, second);
    for _ in 0_u32..4 {
        tokio::task::yield_now().await;
        // Poll both waiters so they reach the point where they are waiting.
        tokio::select! {
            () = &mut first => panic!("the first retire returned while a handler was still running"),
            () = tokio::task::yield_now() => {}
        }
        tokio::select! {
            () = &mut second => panic!("the second retire returned while a handler was still running"),
            () = tokio::task::yield_now() => {}
        }
    }

    release.notify_one();
    call.await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        first.await;
        second.await;
    })
    .await
    .expect("both waiters must be released when the last call ends");
}
