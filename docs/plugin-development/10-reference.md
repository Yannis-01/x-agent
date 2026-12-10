# 10 · 参考与排查

| 问题 | 从这里查起 |
| --- | --- |
| 发布后仍找不到 Service | 核对类型、Realm、依赖和 Fiber 状态；见 CodeAgent-Cordis 的 [Cordis 生命周期测试](https://atomgit.com/rit-cac/CodeAgent-Cordis/blob/master/crates/cordis-rs/tests/lifecycle.rs)。 |
| 本地工具能调用，模型却看不到 | 检查当前路由和模型启用的工具，而不是重复注册目录项；见[工具插件实现](../../crates/core/plugins/tools-and-extensions/tool-runtime/src/plugin.rs)。 |
| 包能校验，服务端安装仍失败 | 检查发行信任、目标平台、宿主兼容范围和本地安装前置条件；见[安装入口](../../crates/core/bootstrap/src/cli/install_plugin.rs)。 |
| 已安装但未生效 | 查候选实例健康、依赖、能力授权及应用选路；见[动态插件在线治理](../operations-and-delivery.md#动态插件在线治理)。 |
| 测试应该放在哪里 | 生产 Rust crate 的用例放在 `tests/`；见[工程质量约定](../engineering-quality.md)。 |
| 插件要区分交互式启动与一次性的 CLI 运行 | 读取宿主发布的 `LaunchContextService`；见下文「启动方式」。 |

总体设计从 [CodeAgent 文档索引](../README.md) 开始。教程命令和 API 以当前 checkout 为准。

## 最短排错路径

1. 先运行 `cargo test --locked -p codeagent-plugin-tutorial -p codeagent-tutorial-greet-tool`。本地示例若不能通过，先排除工具链、输入验证或 Runtime 生命周期问题。
2. 本地测试通过、生产调用失败时，区分故障发生在「包验证」「候选启动」「路由选择」还是「单次调用」。先看对应阶段的错误，不要同时修改签名、配置和业务代码。
3. 记录插件 ID／版本、宿主版本、目标平台、最小输入与预期／实际结果；不要在问题报告贴凭据或用户数据。

## 启动方式

交互式语义描述的是**进程如何被启动**，与单次输入或单个会话无关。宿主在装配开始时发布
`core_runtime_services::LaunchContextService`（Service 名 `codeagent.launch-context`），早于所有业务插件挂载：

| 启动方式 | `LaunchMode` | 判定 |
| --- | --- | --- |
| `codeagent -p <prompt>`、`codeagent --print <prompt>` | `NonInteractiveCli` | 一次性的 CLI 运行，没有可以实时答复的用户 |
| TUI、SDK、`serve`、托管服务，以及没有声明启动方式的嵌入式宿主 | `Interactive` | 其余启动方式，宿主未发布该服务时也按此处理 |

插件把服务声明为可选依赖，在 `apply` 里用 `core_runtime_services::launch_mode` 读取：

```rust
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext};
use core_runtime_services::{LaunchContextService, LaunchMode, launch_mode};

fn inject(&self, _: &()) -> InjectSpec {
    InjectSpec::none().optional::<LaunchContextService>()
}

async fn apply(&self, ctx: PluginRunContext, _: &()) -> Result<(), std::io::Error> {
    let non_interactive = launch_mode(&ctx) == LaunchMode::NonInteractiveCli;
    Ok(())
}
```

启动方式在进程存续期间不变，在 `apply` 中读取一次即可。Agent Runtime 在创建实例时把同一结论写入
`AgentContext.interactive` 与 `AgentSnapshot.interactive`，`status`/`list` 读到的值与它一致。
