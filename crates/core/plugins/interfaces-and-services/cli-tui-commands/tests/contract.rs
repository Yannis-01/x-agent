//! Logical ownership of the TUI command group.

use codeagent_plugin_cli_tui_commands::{Factory, PLUGIN_ID};

#[test]
fn tui_factory_owns_the_terminal_command_group() {
    let descriptor = Factory.descriptor();
    assert_eq!(PLUGIN_ID, "cli_tui_commands");
    assert_eq!(descriptor.domain, "interfaces-and-services");
    assert_eq!(
        descriptor.crate_name,
        Some("codeagent_plugin_cli_tui_commands")
    );
    assert!(descriptor.delivered);
}
