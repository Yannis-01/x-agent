//! 验证已注册的工具目录可以经 Cordis 获取和撤回。

use codeagent_plugin_tool_execution::{ToolCatalog, ToolCatalogPlugin, ToolDescriptor};
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use tokio::runtime::Handle;

#[tokio::test]
async fn tool_plugin_publishes_registered_descriptors_and_handlers() {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let mut catalog = ToolCatalog::default();
    let echo = ToolDescriptor {
        name: "echo".into(),
        version: "1".into(),
        schema: "{}".into(),
    };
    catalog.register(echo.clone(), Ok).unwrap();

    let fiber = context
        .spawn(PreparedPlugin::prepare(ToolCatalogPlugin, catalog).unwrap())
        .await
        .unwrap();

    let service = context.reflect().get::<ToolCatalog>(ServiceVisibility::Published).ok().flatten().unwrap();
    assert_eq!(service.descriptors(), [echo]);
    assert_eq!(service.invoke("echo", "fixture".into()).unwrap(), "fixture");

    fiber.dispose().await.unwrap();
    assert!(context.reflect().get::<ToolCatalog>(ServiceVisibility::Published).ok().flatten().is_err());
}
