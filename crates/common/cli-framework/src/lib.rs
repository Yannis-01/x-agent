//! Dynamic CLI command orchestration.
#![warn(missing_docs)]

mod output;
mod parser;
mod plugin;

pub use output::Output;
pub use parser::{InvocationParser, OutputFormat, ParseError, ParsedInvocation};
pub use plugin::{CliConfig, CliPlugin};
