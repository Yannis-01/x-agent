use cordis_plugin_sdk::Event;
use std::sync::Arc;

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

/// Result of the authorization phase.
pub enum AuthorizationDecision {
    /// The invocation may proceed.
    Proceed,
    /// Reject the invocation with a diagnostic.
    Abort(String),
}

/// Authorize an immutable invocation.
pub struct CommandAuthorizeEvent;

impl Event for CommandAuthorizeEvent {
    const NAME: &'static str = "cmdline.authorize";
    type Args = Arc<AuthorizedInvocation>;
    type Output = AuthorizationDecision;
}

/// Wrap or observe the execution of an authorized invocation.
pub struct CommandDispatchEvent;

impl Event for CommandDispatchEvent {
    const NAME: &'static str = "cmdline.dispatch";
    type Args = Arc<AuthorizedInvocation>;
    type Output = Result<CommandResult, CommandError>;
}
