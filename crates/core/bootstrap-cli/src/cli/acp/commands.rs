//! Dispatch an ACP slash command against the registry currently mounted in the host.
use cordis_rs::{Context, ServiceLookupError};
use core_runtime_services::acp::{AcpCommand, AcpCommandOutcome};
use skill_command_contracts::{
    SlashCommandContext, SlashCommandError, SlashCommandRegistryService, SlashCommandResult,
};
use std::io;

pub(super) async fn dispatch(
    host: &Context,
    request: AcpCommand<'_>,
) -> io::Result<AcpCommandOutcome> {
    let registry = match host.get::<SlashCommandRegistryService>() {
        Ok(service) => service,
        Err(ServiceLookupError::Missing { .. }) => return Ok(AcpCommandOutcome::Unhandled),
        Err(error) => return Err(io::Error::other(error)),
    };
    let context = SlashCommandContext {
        session_id: Some(request.session_id),
        directory: Some(request.directory.as_ref()),
        cancellation: Default::default(),
    };
    struct Cancel(core_contracts::CancellationToken);
    impl Drop for Cancel {
        fn drop(&mut self) {
            self.0.cancel();
        }
    }
    let _cancel = Cancel(context.cancellation.clone());
    let result = registry
        .call_async(move |registry, _| async move {
            registry
                .dispatch(request.name, request.arguments, &context)
                .await
        })
        .await
        .map_err(io::Error::other)?;
    match result {
        Ok(SlashCommandResult::Text(text)) => Ok(AcpCommandOutcome::Text(text)),
        Ok(SlashCommandResult::Submit(text)) => Ok(AcpCommandOutcome::Submit(text)),
        Err(SlashCommandError::Unknown(_)) => Ok(AcpCommandOutcome::Unhandled),
        Err(error) => Err(io::Error::other(error)),
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/cli/acp/commands.rs"]
mod tests;
