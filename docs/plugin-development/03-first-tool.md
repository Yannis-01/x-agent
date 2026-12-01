# 03 · 工具开发：本地目录与第三方能力

本章是进程内基础练习；第三方插件不能通过注册 `ToolCatalog` 接入服务端。典型插件实现的是宿主支持的能力，例如签名 WASI `uppercase`：给组件发 Protobuf 请求，插件返回相同请求 ID 和结果，再由宿主执行策略和选路。

## 主例：编写一个可被宿主调度的文本工具

CodeAgent 已有 `uppercase` 只读路由。本例实现该能力，不发明新路由，也不用模型来触发测试调用。设计约束如下：

| 接口 | 约定 |
| --- | --- |
| 组件导出 | `codeagent-invoke-v1: func(input: list<u8>) -> list<u8>` |
| 请求 | Protobuf 字段 `request_id=1`、`capability=5`、`input=6`；要求 `capability=uppercase` 和合法 UTF-8 |
| 成功回执 | 保留 `request_id`，设置 `status=completed`、`side_effect_state=None`，返回转换后的 UTF-8 |
| 发布声明 | Manifest 绑定 `tool / uppercase / 1`、`codeagent.v1.worker`，配置内存、fuel、并发和 deadline，不申请额外权限 |

`examples/plugins/tools/uppercase-wasi/guest` 是独立 Rust crate：它解码请求、执行 `text.to_uppercase()`、编码回执。宿主驱动先封装组件并签名验包，再核对能力并在 `EmptyEnvironment` 中调用。以下命令全部从仓库根目录执行：

```sh
rustup target add wasm32-unknown-unknown
cargo build --locked --manifest-path examples/plugins/tools/uppercase-wasi/guest/Cargo.toml --target wasm32-unknown-unknown --release --target-dir target/tutorial-wasi
cargo run --locked -p codeagent-plugin-tutorial --features wasi-example --example uppercase-wasi -- target/tutorial-wasi/wasm32-unknown-unknown/release/tutorial_uppercase_wasi.wasm
```

预期输出 `HELLO, 世界! STRASSE`。程序还检查错误能力和无效 UTF-8 均返回失败。验签使用仅供本进程演练的公开测试密钥；真实部署必须正式签名、安装并配置宿主路由。

## 基础练习：带配置的 `greet` 插件

参考 DSH 示例，工具参数使用有名字的 JSON 字段，问候语和大写开关则由插件配置提供：

| 输入和配置 | 预期 |
| --- | --- |
| `{"name":"Ada"}`，默认配置 | `Hello, Ada!` |
| `{"name":"Ada"}`，`greeting=Welcome`、`uppercase=true` | `WELCOME, ADA!` |
| `"Ada"`、`{}`、名字类型错误或为空白 | `InvocationFailed` |

?????? `examples/plugins/tools/greet-tool/`???????? Cargo workspace ???

### 1. 定义配置、Schema 和 handler：`src/greet_tool.rs`

`ToolDescriptor` 的 Schema 描述参数形状，处理函数仍用 Serde 校验对象、类型和字段，再拒绝纯空白名字。

```rust
use codeagent_plugin_tool_execution::{ToolCatalog, ToolCatalogError, ToolDescriptor};
use serde::Deserialize;

pub struct GreetToolConfig {
    pub greeting: String,
    pub uppercase: bool,
}

impl Default for GreetToolConfig {
    fn default() -> Self {
        Self {
            greeting: "Hello".into(),
            uppercase: false,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GreetArgs {
    name: String,
}

pub(crate) fn greet_tool_catalog(config: GreetToolConfig) -> Result<ToolCatalog, ToolCatalogError> {
    let mut catalog = ToolCatalog::default();
    catalog.register(
        ToolDescriptor {
            name: "greet".into(),
            version: "1".into(),
            schema: r#"{"type":"object","properties":{"name":{"type":"string","minLength":1}},"required":["name"],"additionalProperties":false}"#.into(),
        },
        move |input| {
            let args: GreetArgs = serde_json::from_str(&input).map_err(|error| error.to_string())?;
            if args.name.trim().is_empty() {
                return Err("name must not be blank".into());
            }
            let greeting = format!("{}, {}!", config.greeting, args.name.trim());
            Ok(if config.uppercase { greeting.to_uppercase() } else { greeting })
        },
    )?;
    Ok(catalog)
}
```

### 2. 在生命周期中发布工具：`src/plugin.rs`

下面的实现使用 `Arc` 和 `cordis_rs::{PluginRunContext, InjectSpec, Plugin, ResourceError}`。从 crate 根导出 `GreetToolConfig` 和 `GreetToolPlugin`。DSH 依赖共享的 `tools` 服务；本例的 CodeAgent 目录在 `prepare` 中组装，再在 `apply` 中按代次发布，所以无需声明外部依赖。

```rust
use cordis_rs::{InjectSpec, Plugin, PluginRunContext, ResourceError};
use std::sync::Arc;

/// Publishes this example's own tool catalog for the active generation.
pub struct GreetToolPlugin;

impl Plugin for GreetToolPlugin {
    type Config = crate::GreetToolConfig;
    type Input = Arc<codeagent_plugin_tool_execution::ToolCatalog>;
    type PrepareError = codeagent_plugin_tool_execution::ToolCatalogError;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        "tutorial.greet-tool"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        crate::greet_tool::greet_tool_catalog(config).map(Arc::new)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), ResourceError> {
        context.provide(input.clone())?;
        Ok(())
    }
}
```

### 3. 运行并验证

```sh
cargo run --locked -p codeagent-tutorial-greet-tool --example run -- Ada Welcome --uppercase
cargo test --locked -p codeagent-tutorial-greet-tool --test plugin
```

入口将名字编码成 `{"name":"Ada"}`，通过 `ToolCatalog::invoke` 调用；预期输出 `WELCOME, ADA!`。测试覆盖配置生效、非法输入，以及卸载后目录撤回。直接调用只适合这个无副作用的本地练习；生产接入还要经过实际路由、策略及必要的审批。
