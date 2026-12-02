use std::{io, sync::Arc};

use cordis_plugin_sdk::{CallbackError, Event};

use crate::{ArgumentError, CommandError, CommandIntent, CommandResult};

/// The read-only command invocation shared by pre-execution listeners and dispatch.
#[derive(Debug)]
pub struct CommandInvocation(CommandIntent);

impl CommandInvocation {
    /// Prepare a read-only view of the command and arguments.
    pub fn new(intent: CommandIntent) -> Self {
        Self(intent)
    }

    /// Read the command target and arguments.
    pub fn intent(&self) -> &CommandIntent {
        &self.0
    }
}

/// Normalize a parsed command before validating it.
pub struct CommandNormalizeEvent;

impl Event for CommandNormalizeEvent {
    const NAME: &'static str = "cmdline.normalize";
    type Args = CommandIntent;
    type Output = Result<CommandIntent, ArgumentError>;
}

/// Console output available to a pre-execution listener.
pub trait ConsoleOutput: Send + Sync {
    /// Write and flush a user-facing prompt before waiting for an action.
    fn write(&self, text: &str) -> io::Result<()>;
}

/// The read-only invocation and its console output before execution.
pub struct CommandBeforeExecuteArgs {
    invocation: Arc<CommandInvocation>,
    console: Box<dyn ConsoleOutput>,
}

impl CommandBeforeExecuteArgs {
    /// Bind the invocation and console to the pre-execution event.
    pub fn new(invocation: Arc<CommandInvocation>, console: impl ConsoleOutput + 'static) -> Self {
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

/// Decision to proceed with or stop command execution.
pub struct BeforeExecuteDecision {
    proceed: bool,
    reason: String,
}

impl BeforeExecuteDecision {
    /// Allow dispatch once the pre-execution chain completes.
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
                "stopping command execution requires a reason",
            ));
        }
        Ok(Self {
            proceed: false,
            reason,
        })
    }

    /// Report whether execution should proceed and the reason if stopped.
    pub fn into_parts(self) -> (bool, String) {
        (self.proceed, self.reason)
    }
}

/// Run pre-execution listeners for an immutable invocation. To continue the
/// chain, a listener forwards the same arguments via `next.run(args)`.
pub struct CommandBeforeExecuteEvent;

impl Event for CommandBeforeExecuteEvent {
    const NAME: &'static str = "cmdline.before_execute";
    type Args = Arc<CommandBeforeExecuteArgs>;
    type Output = BeforeExecuteDecision;
}

/// Wrap or observe the execution of the prepared command invocation.
pub struct CommandDispatchEvent;

impl Event for CommandDispatchEvent {
    const NAME: &'static str = "cmdline.dispatch";
    type Args = Arc<CommandInvocation>;
    type Output = Result<CommandResult, CommandError>;
}
