use super::*;
use codeagent_plugin_slash_command::SlashCommandPlugin;
use futures_util::future::BoxFuture;
use skill_command_contracts::SlashCommandHandler;
use std::sync::Arc;

struct Reply(&'static str);
impl SlashCommandHandler for Reply {
    fn execute<'a>(
        &'a self,
        args: &'a str,
        ctx: &'a SlashCommandContext<'a>,
    ) -> BoxFuture<'a, Result<SlashCommandResult, SlashCommandError>> {
        assert_eq!(args, "argument");
        assert_eq!(ctx.session_id, Some("session"));
        assert_eq!(ctx.directory, Some(std::path::Path::new("project")));
        Box::pin(async { Ok(SlashCommandResult::Text(self.0.into())) })
    }
}

async fn command(ctx: &Context) -> AcpCommandOutcome {
    let (progress, _) = tokio::sync::mpsc::channel(1);
    dispatch(
        ctx,
        AcpCommand {
            name: "echo",
            arguments: "argument",
            session_id: "session",
            directory: "project",
            model: "",
            progress,
        },
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn command_uses_the_current_provider_across_mount_and_removal() {
    let runtime = cordis_rs::Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    for expected in ["first", "replacement"] {
        assert!(matches!(command(&ctx).await, AcpCommandOutcome::Unhandled));
        let fiber = ctx.plugin(SlashCommandPlugin, ()).await.unwrap();
        fiber.ready().await.unwrap();
        let registration = ctx
            .get::<SlashCommandRegistryService>()
            .unwrap()
            .call(|registry, _| registry.register("echo", "Echo", &[], Arc::new(Reply(expected))))
            .unwrap()
            .unwrap();
        assert!(matches!(command(&ctx).await, AcpCommandOutcome::Text(text) if text == expected));
        drop(registration);
        fiber.dispose().await.unwrap();
    }
    assert!(matches!(command(&ctx).await, AcpCommandOutcome::Unhandled));
}
