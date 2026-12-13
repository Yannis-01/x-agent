//! Early configuration constructors are synchronous and can run before the business
//! component is mounted. Each linked consumer has its own Cordis registration and
//! caller context. The static declaration never contains OS values or a backend.
use crate::{EnvironmentProvider, EnvironmentRegistry, Field, Scope};
use cordis_plugin_sdk::{FiberId, InjectSpec, PluginRunContext};
use std::{env::VarError, ffi::OsString, io, sync::RwLock};

#[linkme::distributed_slice]
pub static CONSUMERS: [NativeDeclaration];

/// The linker catalog can install declarations, but must not give other crates
/// a reader bound to someone else's Cordis identity.
pub struct NativeDeclaration(&'static NativeConsumer);

impl NativeDeclaration {
    pub const fn new(consumer: &'static NativeConsumer) -> Self {
        Self(consumer)
    }

    pub fn owner(&self) -> &'static str {
        self.0.owner
    }

    pub fn activate(&self, caller: PluginRunContext) -> io::Result<()> {
        self.0.activate(caller)
    }
}

pub struct NativeConsumer {
    owner: &'static str,
    fields: fn() -> Vec<Field>,
    // Multiple hosts can overlap (e.g. the CLI serving a local instance).
    // Only hosts of the SAME process environment install these consumers.
    active: RwLock<Vec<(FiberId, PluginRunContext)>>,
}

// Also runs if a shutting-down executor drops the deferred cleanup without
// polling it. Never let a static reader keep a retired Cordis context alive.
struct ActiveRegistration(&'static NativeConsumer, FiberId);

impl Drop for ActiveRegistration {
    fn drop(&mut self) {
        self.0
            .active
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|(owner, _)| *owner != self.1);
    }
}

impl NativeConsumer {
    pub const fn new(owner: &'static str, fields: fn() -> Vec<Field>) -> Self {
        Self {
            owner,
            fields,
            active: RwLock::new(Vec::new()),
        }
    }

    pub fn dependencies() -> InjectSpec {
        InjectSpec::none()
            .require::<EnvironmentRegistry>()
            .require::<EnvironmentProvider>()
    }

    fn activate(&'static self, caller: PluginRunContext) -> io::Result<()> {
        let id = caller
            .view()
            .owner()
            .ok_or_else(|| io::Error::other("missing consumer identity"))?;
        let fields = (self.fields)();
        caller
            .get::<EnvironmentRegistry>()
            .map_err(io::Error::other)?
            .call(|registry, _| registry.register_fields(&caller, &fields))
            .map_err(io::Error::other)??;
        let registration = ActiveRegistration(self, id);
        caller
            .defer_sync("release native environment reader", move || {
                drop(registration);
                Ok::<_, io::Error>(())
            })
            .map_err(io::Error::other)?;
        let mut active = self.active.write().unwrap_or_else(|e| e.into_inner());
        if caller.is_cancelled() {
            return Err(io::Error::other(
                "environment consumer retired during registration",
            ));
        }
        active.push((id, caller));
        Ok(())
    }

    // Retiring a CLI or service must not invalidate another host still sharing
    // this process. Retry only a retired caller, never a denied read or OS error.
    fn call<T>(
        &self,
        read: impl Fn(&EnvironmentProvider, &PluginRunContext) -> io::Result<T>,
    ) -> io::Result<T> {
        let active = self.active.read().unwrap_or_else(|e| e.into_inner());
        for (_, ctx) in active.iter().rev() {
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
        Err(io::Error::other("environment consumer not active"))
    }

    pub fn read(&self, name: &str) -> io::Result<Option<OsString>> {
        self.call(|provider, ctx| provider.read(ctx, Scope::Temporary, name))
    }

    pub fn integer(&self, name: &str) -> io::Result<Option<u64>> {
        self.call(|provider, ctx| provider.integer(ctx, name))
    }

    /// Only the model consumer can use this after user-level configuration validation.
    pub fn credential(&self, name: &str) -> io::Result<Option<OsString>> {
        self.call(|provider, ctx| provider.read_credential(ctx, name))
    }

    pub fn var_os(&self, name: impl AsRef<str>) -> Option<OsString> {
        self.read(name.as_ref()).ok().flatten()
    }

    pub fn var(&self, name: impl AsRef<str>) -> Result<String, VarError> {
        self.var_os(name)
            .ok_or(VarError::NotPresent)?
            .into_string()
            .map_err(VarError::NotUnicode)
    }

    pub fn declared(&self, name: &str) -> bool {
        (self.fields)().iter().any(|field| field.name == name)
    }
}

/// Link the declaration, not a permission. The permission is granted in Cordis.
#[macro_export]
macro_rules! declare {
    ($owner:expr, $($field:expr),+ $(,)?) => {
        pub(crate) static ENVIRONMENT: $crate::native::NativeConsumer =
            $crate::native::NativeConsumer::new($owner, || vec![$($field),+]);
        #[$crate::linkme::distributed_slice($crate::native::CONSUMERS)]
        #[linkme(crate = $crate::linkme)]
        static ENVIRONMENT_DECLARATION: $crate::native::NativeDeclaration =
            $crate::native::NativeDeclaration::new(&ENVIRONMENT);
    };
}
