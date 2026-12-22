//! Transport DTOs of the operations owned by the `extension_management`
//! plugin: MCP servers, skills, plugins, and the v2 command detail. The
//! OpenAPI contracts and the HTTP layer reference these types; the plugin
//! implementation itself works through the domain ports in `core-contracts`.

pub mod extensions;

pub mod requests {
    pub mod mcp;
    pub mod plugin;
    pub mod skill;
}

pub mod responses {
    pub mod command;
    pub mod mcp;
    pub mod plugin;
    pub mod skill;
}
