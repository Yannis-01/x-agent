//! 注册表行为：注册/列表/分发、别名、冲突、陈旧安全的移除。

use codeagent_plugin_slash_command::SlashCommandRegistry;
use core_contracts::CancellationToken;
use skill_command_contracts::{
    SlashCommandContext, SlashCommandError, SlashCommandHandler, SlashCommandResult,
};
use skill_command_contracts::{SlashCommandRegistration, SlashCommandRegistryService};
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
