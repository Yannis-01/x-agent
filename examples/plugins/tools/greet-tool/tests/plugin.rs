use codeagent_plugin_tool_execution::{ToolCatalog, ToolCatalogError};
use codeagent_tutorial_greet_tool::{GreetToolConfig, GreetToolPlugin};
use cordis_rs::Runtime;
use cordis_rs::sdk::PropertyContextExt as _;
use tokio::runtime::Handle;

#[tokio::test]
async fn greet_plugin_publishes_configured_tool_and_withdraws_it_on_dispose() {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    assert!(context.get::<ToolCatalog>().is_err());

    let config = GreetToolConfig {
        greeting: "Welcome".into(),
        uppercase: true,
    };
    let fiber = context.plugin(GreetToolPlugin, config).await.unwrap();
    let catalog = context.get::<ToolCatalog>().unwrap();
    catalog
        .call(|catalog, _| {
            assert_eq!(catalog.descriptors()[0].name, "greet");
            assert_eq!(
                catalog
                    .invoke("greet", r#"{"name":" Ada "}"#.into())
                    .unwrap(),
                "WELCOME, ADA!"
            );

            for invalid in [
                "Ada",
                r#""Ada""#,
                "{}",
                r#"{"name":7}"#,
                r#"{"name":"  "}"#,
                r#"{"name":"Ada","extra":true}"#,
            ] {
                assert!(matches!(
                    catalog.invoke("greet", invalid.into()),
                    Err(ToolCatalogError::InvocationFailed(_))
                ));
            }
        })
        .unwrap();
    fiber.dispose().await.unwrap();
    assert!(context.get::<ToolCatalog>().is_err());
}
