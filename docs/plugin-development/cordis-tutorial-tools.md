# Cordis 教程第七章：接入 CodeAgent 工具目录

本章原属 [Rust Cordis Tutorial](https://atomgit.com/rit-cac/CodeAgent-Cordis/blob/master/docs/rust-cordis-tutorial.md) 的第七章。示例代码依赖本仓的 `ToolCatalog`，因此随宿主仓库维护。它把前六章的服务调用方式用于 CodeAgent 已有的 `ToolCatalog`：注册一个 `plan_file_review` 工具，输入文件路径，返回一条检查计划。用直接调用验证目录发布、参数处理和卸载，接着再把这些职责放回应用装配中。

可运行示例在 [cordis_tutorial.rs](../../crates/core/plugins/tools-and-extensions/tool-execution/examples/cordis_tutorial.rs)。命令不调用模型，也不需要 API Key。

## 7.1 注册工具描述和处理函数

下面使用的是 `agent-plugins-tool` 已有的类型：

```rust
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
```

`ToolDescriptor` 保存名称、版本和参数描述；处理函数接收 JSON 文本并生成检查计划。当前 `ToolCatalog` 会保存 schema 字符串，处理函数仍负责实际解析和校验参数，所以这里明确拒绝缺少 `path` 的输入。

## 7.2 从另一个 Plugin 调用

`ToolClient` 声明依赖工具目录，使用同一个已公开的 `ToolCatalog` 类型获取服务：

```rust
fn inject(&self, _: &()) -> InjectSpec {
    InjectSpec::none().require::<ToolCatalog>() // 等待工具目录发布后再启动
}
async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
    let tools = ctx.get::<ToolCatalog>().map_err(io::Error::other)?;
    // 每次调用在闭包内保留提供方；空闲 ServiceRef 不阻止卸载。
    let result = tools
        .call(|tools, _| {
            assert_eq!(tools.descriptors()[0].name, "plan_file_review");
            let result = tools
                .invoke("plan_file_review", r#"{"path":"src/main.rs"}"#.into())
                .map_err(io::Error::other)?;
            assert!(tools.invoke("plan_file_review", "{}".into()).is_err());
            Ok::<_, io::Error>(result)
        })
        .map_err(io::Error::other)??;
    assert_eq!(result, "review plan: inspect src/main.rs");
    println!("tool result: {result}");
    println!("invalid arguments: rejected");
    Ok(())
}
```

这与 Cordis 教程第三章的 `SessionNotes` 使用方法相同。业务接口换成了 CodeAgent 的工具目录，Cordis 仍负责等待依赖和管理这次插件运行。

## 7.3 组合并检查清理

```rust
let provider = root
    .plugin(ToolCatalogPlugin, tool_catalog()?) // 把装配好的工具目录交给提供方发布
    .await?;
assert_eq!(provider.ready().await?.state, FiberState::Active);
let client = root.plugin(ToolClient, ()).await?; // 启动依赖目录的调用方
assert_eq!(client.ready().await?.state, FiberState::Active);
assert!(client.dispose().await?.cleanup_failures.is_empty());
assert!(provider.dispose().await?.cleanup_failures.is_empty()); // 提供方退出时撤回服务
assert!(root.lookup_service::<ToolCatalog>().is_err()); // 确认运行时已找不到工具目录
println!("tool catalog removed");
```

`ToolCatalogPlugin` 发布启动时装配好的目录。调用方结束后，再卸载提供方，最后确认发布目录中已经找不到该服务。

```powershell
cargo run --locked -p codeagent-plugin-tool-execution --example codeagent_cordis_tutorial
```

```text
tool result: review plan: inspect src/main.rs
invalid arguments: rejected
tool catalog removed
chapter 7: passed
```

可以试一试：给 `tool_catalog()` 再加入一个只生成计划的工具，然后在 `ToolClient` 中按名称调用它。工具处理函数可以继续单独验证，Cordis 入口只负责把装配好的能力发布出来。

接入完整应用时，工具向模型暴露的目录、会话权限和实际执行路由还需要由应用连接。当前示例验证了 `ToolCatalog` 的直接调用；任意新插件工具自动进入模型目录的进度见 [CORDIS-FU-003](https://atomgit.com/rit-cac/CodeAgent-Cordis/blob/master/docs/cordis-followups.md)。真正执行文件或其他副作用前，应接入应用已有的 Gateway 和审批流程。

项目内的业务入口放在 `src/plugin.rs`，通过 crate 根重新导出公共类型；生命周期回归放在 `tests/plugin.rs`。可以从 [ToolCatalogPlugin](../../crates/core/plugins/tools-and-extensions/tool-execution/src/plugin.rs)、[ToolGatewayPlugin](../../crates/core/plugins/tools-and-extensions/tool-execution/src/plugin/gateway.rs) 和 [目录与依赖边界](../plugin-boundaries.md) 继续看实际装配。

Cordis 本身的 Plugin、Effect、Service、Event、Config 和 Loader 用法见 [Rust Cordis Tutorial](https://atomgit.com/rit-cac/CodeAgent-Cordis/blob/master/docs/rust-cordis-tutorial.md)，按任务查阅 [Rust Cordis API 参考](https://atomgit.com/rit-cac/CodeAgent-Cordis/blob/master/docs/rust-cordis-api/index.html)。
