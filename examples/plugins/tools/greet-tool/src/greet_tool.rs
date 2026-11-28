use codeagent_plugin_tool_execution::{ToolCatalog, ToolCatalogError, ToolDescriptor};
use serde::Deserialize;

pub struct GreetToolConfig {
    pub greeting: String,
    pub uppercase: bool,
}

impl Default for GreetToolConfig {
    fn default() -> Self {
        Self {
            greeting: "Hello".into(),
            uppercase: false,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GreetArgs {
    name: String,
}

pub(crate) fn greet_tool_catalog(config: GreetToolConfig) -> Result<ToolCatalog, ToolCatalogError> {
    let mut catalog = ToolCatalog::default();
    catalog.register(
        ToolDescriptor {
            name: "greet".into(),
            version: "1".into(),
            schema: r#"{"type":"object","properties":{"name":{"type":"string","minLength":1}},"required":["name"],"additionalProperties":false}"#.into(),
        },
        move |input| {
            let args: GreetArgs = serde_json::from_str(&input).map_err(|error| error.to_string())?;
            if args.name.trim().is_empty() {
                return Err("name must not be blank".into());
            }
            let greeting = format!("{}, {}!", config.greeting, args.name.trim());
            Ok(if config.uppercase { greeting.to_uppercase() } else { greeting })
        },
    )?;
    Ok(catalog)
}
