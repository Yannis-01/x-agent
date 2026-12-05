# 02 · 从零实现 Cordis 插件

**本章目标：**让一个普通 Rust 类型在插件启动时可被查找，卸载后不再接受新的查找。需要 Rust/Cargo，在 CodeAgentCore 根目录操作；无需启动服务端或配置模型。

```text
String 配置 → FunctionPlugin 初始化 → provide(GreetingService)
                                       ↓
Context → get → call(greet("Ada")) → Hello, Ada!
                            ↓ dispose
Context → get → 查找失败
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

先使用现有的 `FunctionPlugin`：它接收插件名和初始化函数，默认没有服务依赖。函数拿到当前运行的 `ctx` 与共享配置，在初始化时通过 `provide` 发布业务服务。业务方法仍在 `greeting.rs`，生命周期适配留在 `plugin.rs`。

```rust
use crate::greeting::GreetingService;
use cordis_rs::{PluginRunContext, ResourceError, Service, sdk::FunctionPlugin};
use std::sync::Arc;

impl Service for GreetingService {
    const NAME: &'static str = "tutorial.greeting";
}

pub fn greeting_plugin() -> FunctionPlugin<String> {
    FunctionPlugin::new(
        GreetingService::NAME,
        |ctx: PluginRunContext, prefix: Arc<String>| async move {
            ctx.provide(Arc::new(GreetingService {
                prefix: (*prefix).clone(),
            }))?;
            Ok::<(), ResourceError>(())
        },
    )
}
```

在 `main.rs` 声明两个模块，从模块导入插件和服务。

## 3. 启动、调用、卸载（实际开发过程中不需要，供调试理解概念）：`examples/plugins/lifecycle/hello/main.rs`

```rust
mod greeting;
mod plugin;

use cordis_rs::Runtime;
use greeting::GreetingService;
use plugin::greeting_plugin;
use tokio::runtime::Handle;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let fiber = context
        .plugin(greeting_plugin(), "Hello".into())
        .await
        .unwrap();

    let greeting = context.get::<GreetingService>().unwrap();
    let name = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "CodeAgent".into());
    println!("{}", greeting.call(|greeting, _| greeting.greet(&name)).unwrap());

    fiber.dispose().await.unwrap();
    assert!(context.get::<GreetingService>().is_err());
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

第一条输出 `Hello, Ada!`。测试验证发布前查找失败、发布后可调用、卸载后再次查找失败。普通调用使用 `get().call(...)`，调用期间的提供方保留由框架处理。测试还单独检查通过 `get().trace(context.clone()).original().clone()` 获取的数据快照：其 `Arc` 可在撤回后继续读数据，因此快照不能用来替代受生命周期保护的服务调用。

普通调用和测试中的业务调用均使用 `get().call(...)`。配置、派生句柄和可克隆的服务值在 `call` 中提取；接收接口要求 `Arc<S>`、比较 Arc 身份，或需要不可克隆的旧服务验证其自身退役保护时，才显式获取原始 `Arc<S>`，例如通过 `trace(...).original()` 或 Published 目录反射。

如果以后依赖其他 `Service`，在函数插件上追加 `.inject(InjectSpec::none().require::<S>())`（`S` 是实际类型）。依赖缺失时 Fiber 可以处于 Pending；检查实际状态再使用能力。排查查找失败时依次核对依赖、Service 类型、Realm 和 Fiber 状态。

需要检查配置时，可以在函数插件上追加 `.validate(check)`。需要把原始配置转换为不同的准备后输入，或按输入动态声明依赖时，再实现完整的 `Plugin` trait；没有依赖的实现可以省略 `inject`，默认返回 `InjectSpec::none()`。

继续运行 `cargo run --locked -p codeagent-plugin-tutorial --example dependency-chain`，观察 `GreetingService` 与 `TickSource` 的依赖缺失、恢复和重新应用，说明见[依赖链示例](../../examples/plugins/lifecycle/dependency-chain/README.md)。完整公开接口继续以框架仓库的[统一 API 文档](https://atomgit.com/rit-cac/CodeAgent-Cordis/blob/master/docs/rust-cordis-api/index.html)为准。
