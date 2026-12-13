//! 同一进程可能有多个本地服务。每份声明仅能使用自己的活跃 Cordis 身份。
use cordis_plugin_sdk::PluginRunContext;
use environment_management_contracts::{
    EnvironmentProvider, EnvironmentRegistry, Scope, linkme,
    native::{NativeConsumer, NativeDeclaration, NativeReader, READERS},
};
use std::{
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

pub(super) fn activate(
    declaration: &'static NativeDeclaration,
    caller: PluginRunContext,
) -> io::Result<()> {
    let fields = declaration.fields();
    caller
        .get::<EnvironmentRegistry>()
        .map_err(io::Error::other)?
        .call(|registry, _| registry.register_fields(&caller, &fields))
        .map_err(io::Error::other)??;
    let binding = Arc::new(Binding {
        declaration,
        caller,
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
        let Ok(provider) = ctx.get::<EnvironmentProvider>() else {
            continue;
        };
        if let Ok(result) = provider.call(|service, _| read(service, ctx)) {
            if let Err(error) = &result {
                if error.kind() == io::ErrorKind::NotConnected || ctx.is_cancelled() {
                    continue;
                }
            }
            return result;
        }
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
