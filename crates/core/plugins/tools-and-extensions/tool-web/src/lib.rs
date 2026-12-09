//! Model-facing web tools. This crate owns the schemas, validation and
//! presentation of `WebFetch` and `WebSearch`; retrieval and provider selection
//! belong to the web access seam.

mod fetch;
mod render;
mod search;

pub use fetch::{FETCH_MAX_OUTPUT_CHARS, FETCH_TOOL_NAME, fetch_definition};
pub use render::{
    EXTERNAL_CONTENT_NOTICE, RenderedFetch, render_fetch_output, render_search_output,
};
pub use search::{
    SEARCH_DEFAULT_MAX_RESULTS, SEARCH_MAX_RESULTS, SEARCH_TOOL_NAME, search_definition,
};

mod plugin;
pub use plugin::{Activation, Factory, ToolWebConfig, ToolWebPlugin, ToolWebPluginError};

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
