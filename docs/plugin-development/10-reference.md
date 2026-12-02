# 10 · 参考与排查

| 问题 | 从这里查起 |
| --- | --- |
| 发布后仍找不到 Service | 核对类型、Realm、依赖和 Fiber 状态；见 CodeAgent-Cordis 的 [Cordis 生命周期测试](https://atomgit.com/rit-cac/CodeAgent-Cordis/blob/master/crates/cordis/cordis-rs/tests/lifecycle.rs)。 |
| 本地工具能调用，模型却看不到 | 检查当前路由和模型启用的工具，而不是重复注册目录项；见[工具插件实现](../../crates/core/plugins/tools-and-extensions/tool-execution/src/plugin.rs)。 |
| 包能校验，服务端安装仍失败 | 检查发行信任、目标平台、宿主兼容范围和本地安装前置条件；见[安装入口](../../crates/core/bootstrap/src/cli/install_plugin.rs)。 |
| 已安装但未生效 | 查候选实例健康、依赖、能力授权及应用选路；见[动态插件在线治理](../operations-and-delivery.md#动态插件在线治理)。 |
| 测试应该放在哪里 | 生产 Rust crate 的用例放在 `tests/`；见[工程质量约定](../engineering-quality.md)。 |

总体设计从 [CodeAgent 文档索引](../README.md) 开始。教程命令和 API 以当前 checkout 为准。

## 最短排错路径

1. 先运行 `cargo test --locked -p codeagent-plugin-tutorial -p codeagent-tutorial-greet-tool`。本地示例若不能通过，先排除工具链、输入验证或 Runtime 生命周期问题。
2. 本地测试通过、生产调用失败时，区分故障发生在「包验证」「候选启动」「路由选择」还是「单次调用」。先看对应阶段的错误，不要同时修改签名、配置和业务代码。
3. 记录插件 ID／版本、宿主版本、目标平台、最小输入与预期／实际结果；不要在问题报告贴凭据或用户数据。
