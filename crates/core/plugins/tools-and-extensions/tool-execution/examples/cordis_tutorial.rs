//! The Tutorial's CodeAgent checkpoint uses the actual ToolCatalog contract.
use codeagent_plugin_tool_execution::{ToolCatalog, ToolCatalogPlugin, ToolDescriptor};
use cordis_plugin_sdk::{
    FiberState, InjectSpec, Plugin, PluginRunContext, PreparedPlugin, Runtime,
};
use std::{convert::Infallible, io};

type DemoResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

// tutorial:start tool-catalog
fn tool_catalog() -> DemoResult<ToolCatalog> {
    let mut catalog = ToolCatalog::default(); // 装配将要发布的工具目录
    catalog.register(
        ToolDescriptor {
            name: "plan_file_review".into(), // 调用工具时使用的名称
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
                .ok_or("path is required")?; // 处理函数显式校验必填参数
            Ok(format!("review plan: inspect {path}")) // 返回计划文本，供 Agent 使用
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
        InjectSpec::none().require::<ToolCatalog>() // 等待工具目录发布后再启动
    }
    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        let tools = ctx
            .get::<ToolCatalog>() // 获取绑定到本轮调用方的服务引用
            .map_err(io::Error::other)?;
        let result = tools
            .call(|catalog, _caller| {
                assert_eq!(catalog.descriptors()[0].name, "plan_file_review");
                let result = catalog.invoke("plan_file_review", r#"{"path":"src/main.rs"}"#.into());
                assert!(catalog.invoke("plan_file_review", "{}".into()).is_err()); // 验证必填参数
                result
            }) // 调用期间保留提供方资源，结束后自动释放
            .map_err(io::Error::other)?
            .map_err(io::Error::other)?;
        assert_eq!(result, "review plan: inspect src/main.rs");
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
        .spawn(PreparedPlugin::prepare(ToolCatalogPlugin, tool_catalog()?)?) // 把装配好的工具目录交给提供方发布
        .await?;
    assert_eq!(provider.ready().await?.state, FiberState::Active);
    let client = root.spawn(PreparedPlugin::prepare(ToolClient, ())?).await?; // 启动依赖目录的调用方
    assert_eq!(client.ready().await?.state, FiberState::Active);
    assert!(client.dispose().await?.cleanup_failures.is_empty());
    assert!(provider.dispose().await?.cleanup_failures.is_empty()); // 提供方退出时撤回服务
    assert!(root.lookup_service::<ToolCatalog>().is_err()); // 确认运行时已找不到工具目录
    println!("tool catalog removed");
    // tutorial:end tool-run
    println!("chapter 7: passed");
    Ok(())
}
