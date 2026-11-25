# 生命周期模块

这两个练习都在本地创建 Cordis Runtime，重点是验证资源如何随插件代次发布和撤回。不需要构建独立制品、签名或安装。

| 示例 | 从仓库根目录运行 | 预期 |
| --- | --- | --- |
| [`hello`](hello/main.rs) | `cargo run --locked -p codeagent-plugin-tutorial --example hello -- Ada` | `Hello, Ada!`，卸载后 Service 不可重新查找。 |
| [`events`](events/main.rs) | `cargo run --locked -p codeagent-plugin-tutorial --example events` | `active: 2`、`disposed: 2`，卸载后监听不再触发。 |

要开发可调用的工具，请看[工具模块](../tools/README.md)。
