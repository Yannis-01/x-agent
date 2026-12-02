//! Shared CLI services and command contracts.
#![warn(missing_docs)]

mod args;
mod command;
mod events;
mod host;
mod registry;

pub use args::CmdlineArgs;
pub use command::{
    ArgumentError, CommandError, CommandFuture, CommandGroupBackend, CommandGroupService,
    CommandIntent, CommandResult, CommandRole, CommandRoute, CommandSpec, HelpRequest, HelpScope,
    OptionSpec, OptionValue, PositionalSpec,
};
pub use events::{
    BeforeExecuteDecision, CommandBeforeExecuteArgs, CommandBeforeExecuteEvent,
    CommandDispatchEvent, CommandInvocation, CommandNormalizeEvent, ConsoleOutput,
};
pub use host::{AppExit, AppReady, ReadyController, ReadyStatus};
pub use registry::{CommandRegistry, RegisteredCommand, RegistryError};
