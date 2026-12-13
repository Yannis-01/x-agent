//! 同一进程可能有多个本地服务。每份声明仅能使用自己的活跃 Cordis 身份。
use cordis_plugin_sdk::{FiberState, InjectSpec, PluginRunContext, ServiceRef};
use environment_management_contracts::{
    EnvironmentProvider, EnvironmentRegistry, Scope, linkme,
    native::{CONSUMERS, NativeConsumer, NativeDeclaration, NativeReader, READERS},
};
use std::{
    collections::BTreeSet,
    ffi::OsString,
    io,
    sync::{Arc, RwLock, Weak},
};

struct ProcessReader;

#[linkme::distributed_slice(READERS)]
#[linkme(crate = linkme)]
static PROCESS_READER: &'static dyn NativeReader = &ProcessReader;

struct Binding {
    declaration: &'static NativeDeclaration,
    caller: PluginRunContext,
    provider: ServiceRef<EnvironmentProvider>,
}

static ACTIVE: RwLock<Vec<Arc<Binding>>> = RwLock::new(Vec::new());

// 删除精确到一次挂载。清理回调未被执行就被丢弃时，也要释放上下文。
struct ActiveRegistration(Weak<Binding>);

impl Drop for ActiveRegistration {
    fn drop(&mut self) {
        ACTIVE
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|binding| Arc::as_ptr(binding) != self.0.as_ptr());
    }
}

// Cordis 允许父组件读取自己在本轮挂载中提供的服务。子组件如果声明依赖
// 这些尚未对外发布的服务，就会等待父组件完成挂载。
pub(super) async fn install(ctx: &PluginRunContext) -> io::Result<()> {
    let registry = ctx.get::<EnvironmentRegistry>().map_err(io::Error::other)?;
    let provider = ctx.get::<EnvironmentProvider>().map_err(io::Error::other)?;
    let mut owners = BTreeSet::new();
    for declaration in CONSUMERS {
        let owner = declaration.owner();
        if owner.trim().is_empty() || !owners.insert(owner) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid or duplicate environment consumer",
            ));
        }

        let registry = registry.clone();
        let provider = provider.clone();
        let child = ctx
            .inject(
                format!("codeagent.env.{owner}"),
                InjectSpec::none(),
                move |caller| {
                    std::future::ready(activate(declaration, caller, &registry, provider.clone()))
                },
            )
            .await
            .map_err(|error| io::Error::other(format!("environment consumer {owner}: {error}")))?;
        // inject 已等待本轮启动完成，仍需拒绝未激活的组件。
        let state = child.state().state;
        if state != FiberState::Active {
            return Err(io::Error::other(format!(
                "environment consumer {owner} did not become active ({state:?})"
            )));
        }
    }
    Ok(())
}

fn activate(
    declaration: &'static NativeDeclaration,
    caller: PluginRunContext,
    registry: &ServiceRef<EnvironmentRegistry>,
    provider: ServiceRef<EnvironmentProvider>,
) -> io::Result<()> {
    let fields = declaration.fields();
    registry
        .call(|registry, _| registry.register_fields(&caller, &fields))
        .map_err(io::Error::other)??;
    let binding = Arc::new(Binding {
        declaration,
        caller,
        provider,
    });
    let registration = ActiveRegistration(Arc::downgrade(&binding));
    binding
        .caller
        .defer_sync("release native environment reader", move || {
            drop(registration);
            Ok::<_, io::Error>(())
        })
        .map_err(io::Error::other)?;
    let mut active = ACTIVE.write().unwrap_or_else(|e| e.into_inner());
    if binding.caller.is_cancelled() {
        return Err(io::ErrorKind::NotConnected.into());
    }
    active.push(binding);
    Ok(())
}

// 快照只包含这个声明的绑定。调用 Cordis 时不持有全局锁。
// 服务退役后可尝试同一进程的其他挂载，权限和系统错误直接返回。
fn call<T>(
    consumer: &NativeConsumer,
    read: impl Fn(&EnvironmentProvider, &PluginRunContext) -> io::Result<T>,
) -> io::Result<T> {
    let bindings: Vec<_> = ACTIVE
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .rev()
        .filter(|b| b.declaration.matches(consumer))
        .cloned()
        .collect();
    for binding in bindings {
        let ctx = &binding.caller;
        if ctx.is_cancelled() {
            continue;
        }
        // 同一进程中的其他宿主不能使用仍在注册或已开始退役的代次。
        let provider = &binding.provider;
        if provider
            .caller()
            .fiber()
            .is_none_or(|parent| parent.state().state != FiberState::Active)
        {
            continue;
        }
        let Ok(result) = provider.call(|service, _| read(service, ctx)) else {
            continue;
        };
        if let Err(error) = &result
            && (error.kind() == io::ErrorKind::NotConnected || ctx.is_cancelled())
        {
            continue;
        }
        return result;
    }
    Err(io::ErrorKind::NotConnected.into())
}

impl NativeReader for ProcessReader {
    fn read(&self, consumer: &NativeConsumer, name: &str) -> io::Result<Option<OsString>> {
        call(consumer, |provider, ctx| {
            provider.read(ctx, Scope::Temporary, name)
        })
    }

    fn integer(&self, consumer: &NativeConsumer, name: &str) -> io::Result<Option<u64>> {
        call(consumer, |provider, ctx| provider.integer(ctx, name))
    }
}
