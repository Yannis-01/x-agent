# 05 · 事件：注册、发送、卸载

## 本章目标

写一个只在插件代次存活时处理事件的计数器。`Tick` 是内存中的类型化事件，不是客户端事件流、持久事件或 Worker RPC。下面是 `examples/plugins/lifecycle/events/main.rs` 的完整源码。

## 完整示例

`plugin.rs`?

```rust
use cordis_rs::{
    Context, DispatchError, Event, EventRouting, InjectSpec, Listener, ListenerOptions, Plugin,
    PluginRunContext, ResourceError, Service,
};
use std::{
    convert::Infallible,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

pub struct Tick;
impl Event for Tick {
    const NAME: &'static str = "tutorial.tick";
    type Args = usize;
    type Output = ();
}

pub struct TickSource;

impl Service for TickSource {
    const NAME: &'static str = "tutorial.tick-source";
}

impl TickSource {
    pub async fn emit(&self, context: &Context, value: usize) -> Result<(), DispatchError> {
        context.emit::<Tick>(EventRouting::Broadcast, value)?;
        Ok(())
    }

    pub fn listen(
        &self,
        context: &PluginRunContext,
        listener: Listener<Tick>,
    ) -> Result<(), ResourceError> {
        context.listen(ListenerOptions::global(), listener)?;
        Ok(())
    }
}

pub struct EventsPlugin;
impl Plugin for EventsPlugin {
    type Config = Arc<AtomicUsize>;
    type Input = Arc<AtomicUsize>;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        TickSource::NAME
    }
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        counter: &Self::Input,
    ) -> Result<(), ResourceError> {
        let counter = counter.clone();
        let source = Arc::new(TickSource);
        source.listen(
            &ctx,
            Listener::<Tick>::observer(move |_, value| {
                let counter = counter.clone();
                async move {
                    counter.fetch_add(value, Ordering::SeqCst);
                    Ok(())
                }
            }),
        )?;
        ctx.provide(source)?;
        Ok(())
    }
}
```

`main.rs`?

```rust
mod plugin;

use cordis_rs::{EventRouting, PreparedPlugin, Runtime};
use plugin::{EventsPlugin, Tick, TickSource};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let counter = Arc::new(AtomicUsize::new(0));
    let plugin = PreparedPlugin::prepare(EventsPlugin, counter.clone()).unwrap();
    let fiber = ctx.spawn(plugin).await.unwrap();
    ctx.lookup_service::<TickSource>()
        .unwrap()
        .emit(&ctx, 2)
        .await
        .unwrap();
    assert_eq!(counter.load(Ordering::SeqCst), 2);
    println!("active: 2");

    fiber.dispose().await.unwrap();
    assert!(ctx.lookup_service::<TickSource>().is_err());
    ctx.emit::<Tick>(EventRouting::Broadcast, 3).unwrap();
    assert_eq!(counter.load(Ordering::SeqCst), 2);
    println!("disposed: 2");
}
```

## 运行与验收

在仓库根目录执行 `cargo run --locked -p codeagent-plugin-tutorial --example events`。预期依次输出 `active: 2` 和 `disposed: 2`。插件在 `apply` 用 `ctx.listen` 注册观察者，调用方用 `emit` 发送 `2`；卸载后再发送 `3`，计数不变，证明监听已撤回。

全局监听仅方便示例。生产中应根据事件作用域选择路由，不能用监听器替代工具审批。自行启动的任务也不会自动随监听器清理。
