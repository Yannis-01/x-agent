//! Contracts of the skill, command and slash-command business plugins.
//!
//! Three groups, each split into its domain part (plain types and traits, no
//! Cordis) and its Service slot (the type other plugins look up):
//!
//! | group | domain | Service slots |
//! |---|---|---|
//! | skills and commands | [`extensions`] | [`extensions_services`] |
//! | slash commands | [`slash_command`] | [`slash_command_services`] |
//! | SDK transport | — | [`wire`] |
//!
//! These are business-plugin contracts: only the plugins under
//! `tools-and-extensions/{skill,command,slash}-*` and the bootstrap handlers
//! that expose them provide or consume them, so they live in Core next to
//! their plugins rather than in the CodeAgentContracts repository.

pub mod extensions;
pub mod extensions_services;
pub mod slash_command;
pub mod slash_command_services;
pub mod wire;

pub use extensions::*;
pub use extensions_services::*;
pub use slash_command::*;
pub use slash_command_services::*;
