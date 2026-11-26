//! 工具声明由原生运行时发布，参数形态与固定文本工具一致。

use agent_contracts::TextOperation;
use agent_plugins_tool::{TEXT_OPERATIONS, TextToolCatalog, TextToolCatalogPlugin};
use cordis_kernel::{PreparedPlugin, Runtime};
use tokio::runtime::Handle;

#[tokio::test]
async fn catalog_lists_canonical_text_operations_and_strict_input_shape() {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    assert!(context.try_service::<TextToolCatalog>().is_err());
    let fiber = context
        .spawn(PreparedPlugin::prepare(TextToolCatalogPlugin, ()).unwrap())
        .await
        .unwrap();

    let catalog = context.try_service::<TextToolCatalog>().unwrap();
    let names = TEXT_OPERATIONS.map(|operation| catalog.definition(operation).name);
    assert_eq!(names, ["uppercase", "count_characters", "save_artifact"]);
    assert_eq!(
        catalog.definition(TextOperation::SaveArtifact).description,
        "Save a text artifact for this turn. Requires user approval."
    );
    assert_eq!(catalog.input_schema()["required"][0], "text");
    assert_eq!(
        catalog.input_schema()["properties"]["text"]["type"],
        "string"
    );
    assert_eq!(catalog.input_schema()["additionalProperties"], false);

    fiber.dispose().await.unwrap();
    assert!(context.try_service::<TextToolCatalog>().is_err());
}
