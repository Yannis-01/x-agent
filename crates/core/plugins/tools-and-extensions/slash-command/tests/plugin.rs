//! Registry behaviour: register/list/dispatch, aliases, conflicts, stale-safe removal.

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
    // Conflicting with an existing alias fails too.
    assert!(matches!(
        service.register("other", "dup alias", &["sk"], Arc::new(Echo("dup"))),
        Err(SlashCommandError::Conflict(name)) if name == "sk"
    ));
    // Invalid names are rejected before touching the registry.
    assert!(matches!(
        service.register("Bad Name", "invalid", &[], Arc::new(Echo("x"))),
        Err(SlashCommandError::InvalidName(_))
    ));
    assert!(service.list().len() == 1);
}

#[tokio::test]
async fn dropping_a_registration_unregisters_and_stale_handles_cannot_remove_newer_commands() {
    let service = SlashCommandRegistryService::new(SlashCommandRegistry::new());
    let registration = service
        .register("skills", "first", &["sk"], Arc::new(Echo("first")))
        .unwrap();
    // Simulate the plugin generation ending: the handle is dropped.
    drop(registration);
    assert!(service.list().is_empty());
    assert!(matches!(
        service.dispatch("skills", "", &context()).await,
        Err(SlashCommandError::Unknown(_))
    ));

    // A newer registration under the same name must survive a stale handle.
    let newer = service
        .register("skills", "second", &[], Arc::new(Echo("second")))
        .unwrap();
    let stale = SlashCommandRegistration::stale(&service, "skills", newer.generation() - 1);
    drop(stale);
    let result = service.dispatch("skills", "", &context()).await.unwrap();
    assert_eq!(result, SlashCommandResult::Text("second:".into()));
}
