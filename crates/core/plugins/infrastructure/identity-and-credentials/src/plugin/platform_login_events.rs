//! Private request/reply endpoint for the trusted one-shot CLI.

use super::{platform_login_binding::PlatformLoginBinding, platform_login_workflow};
use cordis_plugin_sdk::{
    CallbackError, Context, DispatchMode, Event, EventNamespace, EventRouting, FiberId, Listener,
    PluginRunContext,
};
use identity_and_credentials_contracts::platform_login::{
    LoginCaller, LoginError, LoginScope,
    local_command::{
        PlatformLoginCommand, PlatformLoginCommandEndpoint, PlatformLoginCommandResult,
    },
};
use identity_and_credentials_contracts::services::PlatformLoginService;
use std::{future::Future, sync::Arc};
use tokio::sync::watch;

#[cfg(test)]
#[path = "../../tests/unit/plugin/tests/platform_login_events.rs"]
mod tests;

/// Retained by the trusted host while the interface plugin binds its listener.
#[derive(Clone, Default)]
pub struct PlatformLoginCommandBinding(Arc<PlatformLoginBinding<CommandEndpoint>>);

struct CommandEndpoint {
    namespace: EventNamespace,
    owner: FiberId,
}

impl PlatformLoginCommandBinding {
    /// Resolve this invocation's endpoint after activating the interface plugin.
    pub fn client(&self, root: &Context) -> Result<PlatformLoginCommandClient, LoginError> {
        let endpoint = self.0.current()?;
        let context = root
            .with_event_namespace(endpoint.namespace)
            .map_err(|_| LoginError::ProviderUnavailable)?;
        Ok(PlatformLoginCommandClient {
            context,
            owner: endpoint.owner,
        })
    }

    pub(super) fn bind(
        &self,
        ctx: &PluginRunContext,
        service: Arc<PlatformLoginService>,
    ) -> Result<(), LoginError> {
        let owner = ctx
            .context()
            .view()
            .owner()
            .ok_or(LoginError::ProviderUnavailable)?;
        // A unique namespace is issued only to this listener and its caller.
        let namespace = ctx.context().new_event_namespace();
        let caller = LoginCaller::new("local-cli")?;
        ctx.with_event_namespace(namespace)
            .map_err(|_| LoginError::ProviderUnavailable)?
            .on(Listener::<CommandRequestEvent>::around(
                move |_, request, _| {
                    let service = service.clone();
                    let caller = caller.clone();
                    Box::pin(async move { Ok(handle_request(&service, &caller, request).await) })
                },
            ))
            .map_err(|_| LoginError::ProviderUnavailable)?;
        self.0.bind(
            ctx,
            "platform login command",
            CommandEndpoint { namespace, owner },
        )
    }
}

/// Send typed actions to the single interface listener owned by this invocation.
pub struct PlatformLoginCommandClient {
    context: Context,
    owner: FiberId,
}

impl PlatformLoginCommandClient {
    /// Request one action and await the sanitized domain response.
    pub async fn request(
        &self,
        command: PlatformLoginCommand,
    ) -> Result<PlatformLoginCommandResult, LoginError> {
        // Cordis starts Waterfall work eagerly. Dropping the waiter notifies
        // the workflow to cancel even if the progress receiver is still open.
        let (waiting, abandoned) = watch::channel(());
        let dispatch = self
            .context
            .dispatch::<CommandRequestEvent>(
                EventRouting::Broadcast,
                CommandRequest { command, abandoned },
                DispatchMode::Waterfall,
            )
            .map_err(|_| LoginError::ProviderUnavailable)?;
        let is_bound_listener = {
            let mut listeners = dispatch.listeners();
            listeners.len() == 1
                && listeners.next().and_then(|listener| listener.owner()) == Some(self.owner)
        };
        if !is_bound_listener {
            return Err(LoginError::ProviderUnavailable);
        }
        let result = dispatch
            .waterfall(|_| async {
                Err(CallbackError::new(
                    "platform login command listener unavailable",
                ))
            })
            .await
            .map_err(|_| LoginError::ProviderUnavailable)?;
        drop(waiting);
        result
    }
}

impl PlatformLoginCommandEndpoint for PlatformLoginCommandClient {
    async fn request(
        &self,
        command: PlatformLoginCommand,
    ) -> Result<PlatformLoginCommandResult, LoginError> {
        PlatformLoginCommandClient::request(self, command).await
    }
}

#[derive(Clone)]
struct CommandRequest {
    command: PlatformLoginCommand,
    abandoned: watch::Receiver<()>,
}

struct CommandRequestEvent;

impl Event for CommandRequestEvent {
    const NAME: &'static str = "codeagent.identity.platform_login.command.v2";
    type Args = CommandRequest;
    type Output = Result<PlatformLoginCommandResult, LoginError>;
}

async fn handle_request(
    service: &PlatformLoginService,
    caller: &LoginCaller,
    CommandRequest { command, abandoned }: CommandRequest,
) -> Result<PlatformLoginCommandResult, LoginError> {
    use PlatformLoginCommand as Request;
    use PlatformLoginCommandResult as Response;

    let scope = LoginScope::global();
    match command {
        Request::Login {
            progress,
            interrupted,
        } => platform_login_workflow::run(
            service,
            caller,
            &scope,
            platform_login_workflow::LoginInteraction {
                progress,
                interrupted,
                abandoned,
            },
        )
        .await
        .map(Response::Login),
        Request::Status => while_waiting(abandoned, service.status(&scope))
            .await
            .map(Response::Status),
        Request::Logout => while_waiting(abandoned, service.logout(&scope))
            .await
            .map(Response::Logout),
    }
}

async fn while_waiting<T>(
    mut abandoned: watch::Receiver<()>,
    operation: impl Future<Output = Result<T, LoginError>>,
) -> Result<T, LoginError> {
    tokio::select! {
        biased;
        _ = abandoned.changed() => Err(LoginError::ProviderUnavailable),
        result = operation => result,
    }
}
