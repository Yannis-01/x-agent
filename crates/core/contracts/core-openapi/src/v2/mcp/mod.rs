mod mcp_status;
pub use mcp_status::MCP_STATUS;
mod mcp_add;
pub use mcp_add::MCP_ADD;
mod mcp_remove;
pub use mcp_remove::MCP_REMOVE;
mod mcp_connect;
pub use mcp_connect::MCP_CONNECT;
mod mcp_disconnect;
pub use mcp_disconnect::MCP_DISCONNECT;
mod mcp_kill;
pub use mcp_kill::MCP_KILL;
pub const CONTRACTS: &[&crate::Contract] = &[
    &MCP_STATUS,
    &MCP_ADD,
    &MCP_REMOVE,
    &MCP_CONNECT,
    &MCP_DISCONNECT,
    &MCP_KILL,
];
