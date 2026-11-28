# 双依赖：事件问候插件

新插件 `AnnouncementPlugin` 复用同模块的两个插件，不复制它们的实现：

```text
hello / GreetingPlugin ── GreetingService ──┐
                                            ├── AnnouncementPlugin → 问候消息
events / EventsPlugin  ── TickSource ───────┘
```

`Tick` 是一次事件，不能放入 `InjectSpec`；`TickSource` 是 `EventsPlugin` 发布的类型化服务，才是依赖。`GreetingService` 提供文案，`TickSource` 提供订阅与发送入口。

[`plugin.rs`](plugin.rs) 中的依赖声明：

```rust
InjectSpec::none()
    .require::<GreetingService>()
    .require::<TickSource>()
```

两个服务都可用时，`apply` 才能查找它们并注册观察者。注册使用**消费插件自己的 `ApplyContext`**，所以失去依赖或卸载时，该代次的监听自动撤回。

## 运行与验收

在仓库根目录运行：

```sh
cargo run --locked -p codeagent-plugin-tutorial --example dependency-chain
cargo test --locked -p codeagent-plugin-tutorial --example dependency-chain
```

预期输出：

```text
Hello, tick 2!
Welcome, tick 4!
```

| 步骤 | 消费者状态 | 结果 |
| --- | --- | --- |
| 先启动消费者，再启动 `events` | `Pending` | 缺少 `hello`，第 1 次事件没有问候。 |
| 启动 `hello` | `Active` | 第 2 次事件产生 `Hello, tick 2!`。 |
| 卸载 `hello`，保留 `events` | `Pending` | 第 3 次事件照常发送，旧监听不再响应。 |
| 用 `Welcome` 重建 `hello` | 新代次 `Active` | 第 4 次事件只响应一次，且使用新配置。 |
| 卸载 `events` | `Pending` | `TickSource` 也消失，说明两个依赖都不是可选项。 |

[`main.rs`](main.rs) 依次执行并断言这些阶段，测试复用同一流程。
