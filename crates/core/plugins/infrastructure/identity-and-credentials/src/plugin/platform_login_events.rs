//! Private request/reply endpoint for the trusted one-shot CLI.

use super::platform_login_binding::PlatformLoginBinding;
use cordis_plugin_sdk::{
    CallbackError, Context, DispatchMode, Event, EventNamespace, EventRouting, FiberId, Listener,
    PluginRunContext,
};
use identity_and_credentials_contracts::platform_login::{
    AttemptId, LoginCaller, LoginError, LoginProgress, LoginScope, LoginStatus, LogoutOutcome,
};
use identity_and_credentials_contracts::services::PlatformLoginService;
use std::sync::Arc;
use tokio::sync::watch;

#[cfg(test)]
#[path = "../../tests/unit/plugin/tests/platform_login_events.rs"]
mod tests;

/// The platform login actions supported by the local command.
#[derive(Clone)]
pub enum PlatformLoginCommand {
    /// Start an authorization attempt.
    Begin,
    /// Check an authorization attempt.
    Poll(AttemptId),
    /// Cancel an authorization attempt.
    Cancel(AttemptId),
    /// Read the current public session state.
    Status,
    /// Clear the local session and report remote revocation.
    Logout,
}

/// A public projection of the result of a local command.
pub enum PlatformLoginCommandResult {
    /// Progress of an authorization attempt.
    Progress(LoginProgress),
    /// Session and provider state.
    Status(LoginStatus),
    /// Result of clearing the session.
    Logout(LogoutOutcome),
}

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
        // Cordis starts Waterfall work eagerly. The sender stays with the
        // waiter so an interrupted poll releases its provider lease.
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

#[derive(Clone)]
struct CommandRequest {
    command: PlatformLoginCommand,
    abandoned: watch::Receiver<()>,
}

struct CommandRequestEvent;

impl Event for CommandRequestEvent {
    const NAME: &'static str = "codeagent.identity.platform_login.command.v1";
    type Args = CommandRequest;
    type Output = Result<PlatformLoginCommandResult, LoginError>;
}

async fn handle_request(
    service: &PlatformLoginService,
    caller: &LoginCaller,
    CommandRequest {
        command,
        mut abandoned,
    }: CommandRequest,
) -> Result<PlatformLoginCommandResult, LoginError> {
    let scope = LoginScope::global();
    let result = async {
        use PlatformLoginCommand as Request;
        use PlatformLoginCommandResult as Response;
        match command {
            Request::Begin => service.begin(caller, &scope).await.map(Response::Progress),
            Request::Poll(attempt) => service
                .poll(caller, &scope, &attempt)
                .await
                .map(Response::Progress),
            Request::Cancel(attempt) => service
                .cancel(caller, &scope, &attempt)
                .await
                .map(Response::Progress),
            Request::Status => service.status(&scope).await.map(Response::Status),
            Request::Logout => service.logout(&scope).await.map(Response::Logout),
        }
    };
    tokio::select! {
        biased;
        _ = abandoned.changed() => Err(LoginError::ProviderUnavailable),
        result = result => result,
    }
}
