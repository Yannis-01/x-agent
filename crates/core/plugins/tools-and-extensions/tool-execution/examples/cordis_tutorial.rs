//! The Tutorial's CodeAgent checkpoint uses the actual ToolCatalog contract.
use codeagent_plugin_tool_execution::{ToolCatalog, ToolCatalogPlugin, ToolDescriptor};
use cordis_plugin_sdk::{
    FiberState, InjectSpec, Plugin, PluginRunContext, PreparedPlugin, Runtime,
};
use std::{convert::Infallible, io};

type DemoResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

// tutorial:start tool-catalog
fn tool_catalog() -> DemoResult<ToolCatalog> {
    let mut catalog = ToolCatalog::default();
    catalog.register(
        ToolDescriptor {
            name: "plan_file_review".into(),
            version: "1".into(),
            schema:
                r#"{"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}"#
                    .into(),
        },
        |input| {
            let value: serde_json::Value =
                serde_json::from_str(&input).map_err(|e| e.to_string())?;
            let path = value
                .get("path")
                .and_then(serde_json::Value::as_str)
                .filter(|path| !path.is_empty())
                .ok_or("path is required")?;
            Ok(format!("review plan: inspect {path}"))
        },
    )?;
    Ok(catalog)
}
// tutorial:end tool-catalog

struct ToolClient;
impl Plugin for ToolClient {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "tutorial.tool-client"
    }
    fn prepare(&self, config: ()) -> Result<(), Infallible> {
        Ok(config)
    }
    // tutorial:start tool-client
    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none().require::<ToolCatalog>()
    }
    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        let tools = ctx.service::<ToolCatalog>().map_err(io::Error::other)?;
        assert_eq!(tools.descriptors()[0].name, "plan_file_review");
        let result = tools
            .invoke("plan_file_review", r#"{"path":"src/main.rs"}"#.into())
            .map_err(io::Error::other)?;
        assert_eq!(result, "review plan: inspect src/main.rs");
        assert!(tools.invoke("plan_file_review", "{}".into()).is_err());
        println!("tool result: {result}");
        println!("invalid arguments: rejected");
        Ok(())
    }
    // tutorial:end tool-client
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> DemoResult {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    // tutorial:start tool-run
    let provider = root
        .spawn(PreparedPlugin::prepare(ToolCatalogPlugin, tool_catalog()?)?)
        .await?;
    assert_eq!(provider.ready().await?.state, FiberState::Active);
    let client = root.spawn(PreparedPlugin::prepare(ToolClient, ())?).await?;
    assert_eq!(client.ready().await?.state, FiberState::Active);
    assert!(client.dispose().await?.cleanup_failures.is_empty());
    assert!(provider.dispose().await?.cleanup_failures.is_empty());
    assert!(root.lookup_service::<ToolCatalog>().is_err());
    println!("tool catalog removed");
    // tutorial:end tool-run
    println!("chapter 7: passed");
    Ok(())
}
