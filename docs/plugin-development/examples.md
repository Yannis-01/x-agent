# 示例速查

所有命令都在 CodeAgentCore 根目录运行。三个示例都不需要服务端或模型密钥。

| 示例 | 命令 | 预期与可尝试的修改 |
| --- | --- | --- |
| Cordis Service | `cargo run --locked -p codeagent-plugin-tutorial --example hello -- Ada` | `Hello, Ada!`。改名字，观察相同服务如何处理不同输入。 |
| 工具目录 | `cargo run --locked -p codeagent-tutorial-greet-tool --example run -- Ada Welcome` | `Welcome, Ada!`。改前缀或传空白名字，观察配置和输入验证的区别。 |
| 事件监听 | `cargo run --locked -p codeagent-plugin-tutorial --example events` | `active: 2`、`disposed: 2`。卸载后第二次发送事件不增加计数。 |

`cargo test --locked -p codeagent-plugin-tutorial -p codeagent-tutorial-greet-tool` 验证服务生命周期和工具输入。三个示例都是进程内教学代码，不会改变生产路由，也不生成可分发的插件包。

典型的第三方插件不是上面三个进程内微型例子。真实能力示例是 [签名 WASI `uppercase`](../../examples/plugins/tools/uppercase-wasi/README.md)，包含独立制品和验签边界。
