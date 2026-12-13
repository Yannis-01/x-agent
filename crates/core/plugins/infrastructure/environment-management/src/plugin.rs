//! 每个内置组件和运行时插件都在自己的 Cordis 代次内注册。临时值归宿主进程。
mod factory;
pub use factory::{Activation, Factory};

use codeagent_environment::{Environment, Reader, Registration};
use cordis_plugin_sdk::{
    Context, ContextViewId, FiberHandle, FiberId, FiberState, GenerationCancellation, Plugin,
    PluginRunContext, Service,
};
use environment_management_contracts::{
    Declaration, EnvironmentBackend, EnvironmentProvider, EnvironmentRegistry, EnvironmentWriter,
    Field, Scope,
};
use std::{
    collections::BTreeMap,
    convert::Infallible,
    ffi::{OsStr, OsString},
    io,
    sync::{Arc, OnceLock, RwLock},
};

/// 发布宿主已有的环境变量实例。
pub struct EnvironmentManagementPlugin;

// Cordis publishes the parent services after apply. Its dependent children may
// therefore be pending during apply. The host waits outside the parent fiber.
struct NativeConsumers(Vec<FiberHandle>);
impl Service for NativeConsumers {
    const NAME: &'static str = "codeagent.environment.native-consumers";
}

impl EnvironmentManagementPlugin {
    /// Do not construct business configuration from missing or pending declarations.
    pub async fn ensure_ready(context: &Context) -> io::Result<()> {
        let children = context
            .get::<NativeConsumers>()
            .map_err(io::Error::other)?
            .call(|children, _| children.0.clone())
            .map_err(io::Error::other)?;
        for child in children {
            let snapshot = child.settle().await.map_err(io::Error::other)?;
            if snapshot.state != FiberState::Active {
                return Err(io::Error::other(format!(
                    "environment consumer {} failed to activate ({:?})",
                    snapshot.plugin_name, snapshot.state
                )));
            }
        }
        Ok(())
    }

    pub fn process_config() -> Environment {
        Environment::process().clone()
    }
}

impl Plugin for EnvironmentManagementPlugin {
    type Config = Environment;
    type Input = Environment;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        EnvironmentProvider::NAME
    }

    fn prepare(&self, environment: Environment) -> Result<Environment, Infallible> {
        Ok(environment)
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        environment: &Environment,
    ) -> Result<(), Self::ApplyError> {
        let services = Arc::new(Services {
            environment: environment.clone(),
            runtime: ctx.root().view().id(),
            generation: ctx.cancellation(),
            registrations: Arc::default(),
            credential_reader: OnceLock::new(),
        });
        let registrations = services.registrations.clone();
        ctx.defer_sync("retire environment registrations", move || {
            registrations
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
            Ok::<_, Infallible>(())
        })
        .map_err(io::Error::other)?;
        ctx.provide(Arc::new(EnvironmentRegistry::new(services.clone())))
            .map_err(io::Error::other)?;
        ctx.provide(Arc::new(EnvironmentProvider::new(services.clone())))
            .map_err(io::Error::other)?;
        ctx.provide(Arc::new(EnvironmentWriter::new(services.clone())))
            .map_err(io::Error::other)?;
        if environment.is_process() {
            use environment_management_contracts::native::{CONSUMERS, NativeConsumer};
            let mut children = Vec::with_capacity(CONSUMERS.len());
            let mut owners = std::collections::BTreeSet::new();
            for consumer in CONSUMERS {
                let owner = consumer.owner();
                if owner.trim().is_empty() || !owners.insert(owner) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "invalid or duplicate environment consumer",
                    ));
                }
                let name = format!("codeagent.env.{owner}");
                let handle = ctx
                    .inject(
                        name,
                        NativeConsumer::dependencies(),
                        move |caller| async move { consumer.activate(caller) },
                    )
                    .await
                    .map_err(io::Error::other)?;
                // Only the model consumer installed by this generation can resolve
                // apiKeyEnv. A plugin that simply chooses the same name cannot do so.
                if owner == "model_custom" {
                    services
                        .credential_reader
                        .set(handle.id())
                        .map_err(|_| io::Error::other("duplicate credential reader"))?;
                }
                children.push(handle);
            }
            ctx.provide(Arc::new(NativeConsumers(children)))
                .map_err(io::Error::other)?;
        }
        Ok(())
    }
}

struct Services {
    environment: Environment,
    runtime: ContextViewId,
    generation: GenerationCancellation,
    credential_reader: OnceLock<FiberId>,
    registrations: Arc<RwLock<BTreeMap<FiberId, Consumer>>>,
}

/// 持有每批的租约，直到消费方或提供方先退役。读取和写入期间持有目录读锁，
/// 退役的写锁因此会等待在途操作结束。
struct Consumer {
    owner: String,
    reader: Reader,
    fields: BTreeMap<String, Field>,
    leases: Vec<Registration>,
}

fn same_definition(a: &Field, b: &Field) -> bool {
    a.sensitive == b.sensitive
        && a.integer == b.integer
        && a.description == b.description
        && [Scope::Temporary, Scope::User, Scope::System]
            .into_iter()
            .all(|scope| a.can_write(scope) == b.can_write(scope))
}

// 先校验整批，确认无冲突再交给环境实例一次性注册。
fn additions(existing: Option<&Consumer>, fields: &[Field]) -> io::Result<BTreeMap<String, Field>> {
    if fields.is_empty() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut pending = BTreeMap::new();
    for field in fields {
        let key = if cfg!(windows) {
            field.name.to_ascii_uppercase()
        } else {
            field.name.clone()
        };
        let previous = existing
            .and_then(|consumer| consumer.fields.get(&key))
            .or_else(|| pending.get(&key));
        match previous {
            Some(previous) if !same_definition(previous, field) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "conflicting environment declarations",
                ));
            }
            Some(_) => {}
            None => {
                pending.insert(key, field.clone());
            }
        }
    }
    Ok(pending)
}

impl Services {
    fn active(&self) -> io::Result<()> {
        if self.generation.is_cancelled() {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "environment service retired",
            ));
        }
        Ok(())
    }

    // 不接收业务请求提供的 owner。即使两个运行实例同名，也不能共用访问权。
    fn identity(&self, caller: &PluginRunContext) -> io::Result<FiberId> {
        self.active()?;
        if caller.is_cancelled() {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "environment consumer retired",
            ));
        }
        if self.runtime != caller.root().view().id() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        caller
            .view()
            .owner()
            .ok_or_else(|| io::Error::other("missing environment consumer"))
    }

    fn owner(&self, caller: &PluginRunContext, id: FiberId) -> io::Result<String> {
        let name = caller
            .fiber()
            .ok_or_else(|| io::Error::other("missing environment consumer"))?
            .state()
            .plugin_name;
        Ok(format!("cordis:{name}:{:?}:{id:?}", self.runtime))
    }
}

impl EnvironmentBackend for Services {
    #[track_caller]
    fn register_fields(&self, caller: &PluginRunContext, fields: &[Field]) -> io::Result<()> {
        let mut registrations = self
            .registrations
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let id = self.identity(caller)?;
        let pending = additions(registrations.get(&id), fields)?;
        if pending.is_empty() {
            return Ok(());
        }
        let owner = self.owner(caller, id)?;
        let batch: Vec<_> = pending.values().cloned().collect();
        let lease = self.environment.register(&owner, &batch)?;
        if !registrations.contains_key(&id) {
            let consumers = Arc::downgrade(&self.registrations);
            caller
                .defer_sync("release environment declarations", move || {
                    if let Some(consumers) = consumers.upgrade() {
                        consumers
                            .write()
                            .unwrap_or_else(|e| e.into_inner())
                            .remove(&id);
                    }
                    Ok::<_, Infallible>(())
                })
                .map_err(io::Error::other)?;
        }
        let consumer = registrations.entry(id).or_insert_with(|| Consumer {
            reader: self.environment.reader(&owner),
            owner,
            fields: BTreeMap::new(),
            leases: Vec::new(),
        });
        consumer.fields.extend(pending);
        consumer.leases.push(lease);
        Ok(())
    }

    fn catalog(&self) -> io::Result<Vec<Declaration>> {
        self.active()?;
        Ok(self.environment.catalog())
    }

    #[track_caller]
    fn read_credential(
        &self,
        caller: &PluginRunContext,
        name: &str,
    ) -> io::Result<Option<OsString>> {
        let registrations = self.registrations.read().unwrap_or_else(|e| e.into_inner());
        let id = self.identity(caller)?;
        if self.credential_reader.get() != Some(&id) || !registrations.contains_key(&id) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        // 单独的身份使同一插件的并发普通读取也无法借用本次凭据授权。
        let owner = format!("{}:apiKeyEnv", self.owner(caller, id)?);
        let _lease = self
            .environment
            .register(&owner, &[Field::new(name).sensitive()])?;
        Ok(self.environment.reader(&owner).get_os(name))
    }

    fn integer(&self, caller: &PluginRunContext, name: &str) -> io::Result<Option<u64>> {
        let registrations = self.registrations.read().unwrap_or_else(|e| e.into_inner());
        let id = self.identity(caller)?;
        Ok(registrations.get(&id).and_then(|c| c.reader.integer(name)))
    }

    fn read(
        &self,
        caller: &PluginRunContext,
        scope: Scope,
        name: &str,
    ) -> io::Result<Option<OsString>> {
        let registrations = self.registrations.read().unwrap_or_else(|e| e.into_inner());
        let id = self.identity(caller)?;
        let Some(consumer) = registrations.get(&id) else {
            return Ok(None);
        };
        consumer.reader.read(scope, name)
    }

    fn write(
        &self,
        caller: &PluginRunContext,
        scope: Scope,
        name: &str,
        value: Option<&OsStr>,
    ) -> io::Result<()> {
        let registrations = self.registrations.read().unwrap_or_else(|e| e.into_inner());
        let id = self.identity(caller)?;
        let consumer = registrations
            .get(&id)
            .ok_or(io::ErrorKind::PermissionDenied)?;
        self.environment.write(&consumer.owner, scope, name, value)
    }
}
