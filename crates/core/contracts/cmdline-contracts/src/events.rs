use std::{io, sync::Arc};

use cordis_plugin_sdk::{CallbackError, Event};

use crate::{ArgumentError, CommandError, CommandIntent, CommandResult};

/// The read-only intention shared by authorization and execution.
#[derive(Debug)]
pub struct AuthorizedInvocation(CommandIntent);

impl AuthorizedInvocation {
    /// Prepare the read-only view before authorization.
    pub fn new(intent: CommandIntent) -> Self {
        Self(intent)
    }

    /// Read the command target and arguments.
    pub fn intent(&self) -> &CommandIntent {
        &self.0
    }
}

/// Normalize a parsed command before validating and authorizing it.
pub struct CommandNormalizeEvent;

impl Event for CommandNormalizeEvent {
    const NAME: &'static str = "cmdline.normalize";
    type Args = CommandIntent;
    type Output = Result<CommandIntent, ArgumentError>;
}

/// Console output available to an authorization listener.
pub trait ConsoleOutput: Send + Sync {
    /// Write and flush a user-facing prompt before waiting for an action.
    fn write(&self, text: &str) -> io::Result<()>;
}

/// The read-only invocation and its console output during authorization.
pub struct CommandAuthorizeArgs {
    invocation: Arc<AuthorizedInvocation>,
    console: Box<dyn ConsoleOutput>,
}

impl CommandAuthorizeArgs {
    /// Bind the invocation and console to this authorization request.
    pub fn new(
        invocation: Arc<AuthorizedInvocation>,
        console: impl ConsoleOutput + 'static,
    ) -> Self {
        Self {
            invocation,
            console: Box::new(console),
        }
    }

    /// Read the command target and arguments.
    pub fn intent(&self) -> &CommandIntent {
        self.invocation.intent()
    }

    /// Access the current invocation's console output.
    pub fn console(&self) -> &dyn ConsoleOutput {
        self.console.as_ref()
    }
}

/// Result of the authorization phase.
pub struct AuthorizationDecision {
    proceed: bool,
    reason: String,
}

impl AuthorizationDecision {
    /// Allow dispatch once all authorization listeners have run.
    pub fn proceed() -> Self {
        Self {
            proceed: true,
            reason: String::new(),
        }
    }

    /// Stop dispatch with a reason to display to the user.
    pub fn abort(reason: impl Into<String>) -> Result<Self, CallbackError> {
        let reason = reason.into();
        if reason.trim().is_empty() {
            return Err(CallbackError::new(
                "authorization refusal requires a reason",
            ));
        }
        Ok(Self {
            proceed: false,
            reason,
        })
    }

    /// Report whether the invocation may proceed and the reason if denied.
    pub fn into_parts(self) -> (bool, String) {
        (self.proceed, self.reason)
    }
}

/// Authorize an immutable invocation. A listener that passes its check forwards
/// the same arguments via `next.run(args)` so later listeners can check it.
pub struct CommandAuthorizeEvent;

impl Event for CommandAuthorizeEvent {
    const NAME: &'static str = "cmdline.authorize";
    type Args = Arc<CommandAuthorizeArgs>;
    type Output = AuthorizationDecision;
}

/// Wrap or observe the execution of an authorized invocation.
pub struct CommandDispatchEvent;

impl Event for CommandDispatchEvent {
    const NAME: &'static str = "cmdline.dispatch";
    type Args = Arc<AuthorizedInvocation>;
    type Output = Result<CommandResult, CommandError>;
}
