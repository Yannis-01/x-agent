# greet-tool：带配置的 Cordis 工具插件

参考 `dsh-plugin-tutorial` 的同名示例：调用方传递包含 `name` 的 JSON 对象，插件配置决定问候语和是否转为大写。这里使用 CodeAgent 的 Rust `Plugin`，不使用 DSH 的 `defineTool` 或 `cordis.yml`。

在 CodeAgentCore 根目录运行：

```sh
cargo run --locked -p codeagent-tutorial-greet-tool --example run -- Ada
cargo run --locked -p codeagent-tutorial-greet-tool --example run -- Ada Welcome --uppercase
cargo test --locked -p codeagent-tutorial-greet-tool --test plugin
```

预期分别输出 `Hello, Ada!` 和 `WELCOME, ADA!`。参数依次是名字、问候语和可选的 `--uppercase`。前缀和大写开关是启动配置；名字是每次调用的参数，入口会将它编码为 `{"name":"Ada"}`。插件拒绝缺少名字、错误类型、全空白名字或额外字段。

- [`src/greet_tool.rs`](src/greet_tool.rs) 描述工具、校验参数并执行业务逻辑。
- [`src/plugin.rs`](src/plugin.rs) 中的 `GreetToolPlugin` 在 `prepare` 组建自己的目录，在 `apply` 发布 `ToolCatalog`；卸载后不能重新查找到该目录。
- [`examples/run.rs`](examples/run.rs) 是调用方，只做启动、输入编码、调用与卸载。

**与 DSH 的区别：**DSH 的插件声明依赖共享的 `tools` 服务并向它注册。此处 CodeAgent 的 `ToolCatalog` 是先组装、后发布的目录，示例不向运行中的目录追加工具，因此不声明虚假的 `tools` 依赖。它不连接模型或生产路由。
