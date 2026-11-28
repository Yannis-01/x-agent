# 02 · 从零实现 Cordis 插件

**本章目标：**让一个普通 Rust 类型在插件启动时可被查找，卸载后不再接受新的查找。需要 Rust/Cargo，在 CodeAgentCore 根目录操作；无需启动服务端或配置模型。

```text
String 配置 → prepare → Arc<GreetingService>
                            ↓ apply + provide
Context → lookup_service → greet("Ada") → Hello, Ada!
                            ↓ dispose
Context → lookup_service → 查找失败
```

本例的源码和测试都在 `examples/plugins/lifecycle/hello/`，没有单独的 crate。

## 1. 定义业务类型：`greeting.rs`

```rust
pub struct GreetingService {
    pub(crate) prefix: String,
}

impl GreetingService {
    pub fn greet(&self, name: &str) -> String {
        format!("{}, {name}!", self.prefix)
    }
}
```

## 2. 实现适配入口：`plugin.rs`

`prepare` 只构造输入；`inject` 声明依赖；`apply` 才向当前代次发布服务。下列实现没有必需依赖，因此使用 `InjectSpec::none()`。

```rust
use crate::greeting::GreetingService;
use cordis_rs::{PluginRunContext, InjectSpec, Plugin, ResourceError, Service};
use std::{convert::Infallible, sync::Arc};

impl Service for GreetingService {
    const NAME: &'static str = "tutorial.greeting";
}

pub struct GreetingPlugin;

impl Plugin for GreetingPlugin {
    type Config = String;
    type Input = Arc<GreetingService>;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        GreetingService::NAME
    }

    fn prepare(&self, prefix: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(Arc::new(GreetingService { prefix }))
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, context: PluginRunContext, input: &Self::Input) -> Result<(), ResourceError> {
        context.provide(input.clone())?;
        Ok(())
    }
}
```

在 `main.rs` 声明两个模块，从模块导入插件和服务。

## 3. 启动、调用、卸载（实际开发过程中不需要，供调试理解概念）：`examples/plugins/lifecycle/hello/main.rs`

```rust
mod greeting;
mod plugin;

use cordis_rs::{PreparedPlugin, Runtime};
use greeting::GreetingService;
use plugin::GreetingPlugin;
use tokio::runtime::Handle;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let prepared = PreparedPlugin::prepare(GreetingPlugin, "Hello".into()).unwrap();
    let fiber = context.spawn(prepared).await.unwrap();

    let greeting = context.lookup_service::<GreetingService>().unwrap();
    let name = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "CodeAgent".into());
    println!("{}", greeting.greet(&name));

    fiber.dispose().await.unwrap();
    assert!(context.lookup_service::<GreetingService>().is_err());
}

#[cfg(test)]
#[path = "tests/plugin.rs"]
mod tests;
```

## 4. 验证（实际验证需要启动codeagent，这里仅最小验证）

```sh
cargo run --locked -p codeagent-plugin-tutorial --example hello -- Ada
cargo test --locked -p codeagent-plugin-tutorial --example hello
```

第一条输出 `Hello, Ada!`。测试验证发布前查找失败、发布后可调用、卸载后再次查找失败。已取得的 `Arc` 不会随着卸载失效；需要停止旧调用的服务应另外检查代次或应用执行租约。

如果以后依赖其他 `Service`，把 `inject` 改为 `InjectSpec::none().require::<S>()`（`S` 是实际类型）。依赖缺失时 Fiber 可以处于 Pending；不要把 `spawn` 成功等同于能力已就绪。排查查找失败时依次核对依赖、Service 类型、Realm 和 Fiber 状态。

?????????????????? `cargo run --locked -p codeagent-plugin-tutorial --example dependency-chain`?????? `GreetingService` ? `TickSource`????????????????????????????????????[?????](../../examples/plugins/lifecycle/dependency-chain/README.md)?
