//! Host environment for Core, including the pre-Cordis startup path.
//! No dependency on Settings, Tokio, or the plugin runtime.
mod host;
mod registry;

use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    io,
    sync::{Arc, LazyLock, RwLock},
};

pub use registry::{Declaration, Field, IntegerRule, Registration};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Scope {
    /// Core-local overrides above the inherited process value. Never mutates the OS process.
    Temporary,
    /// The current OS user's persistent environment.
    User,
    /// The persistent environment for the machine.
    System,
}

#[derive(Default)]
struct State {
    registry: registry::Catalog,
    temporary: RwLock<HashMap<String, OsString>>,
    host: bool,
}

/// Clones share the same grants and temporary values.
#[derive(Clone)]
pub struct Environment(Arc<State>);

impl Environment {
    /// A single Core process, shared by early startup and Cordis.
    pub fn process() -> &'static Self {
        static INSTANCE: LazyLock<Environment> = LazyLock::new(|| {
            Environment(Arc::new(State {
                host: true,
                ..State::default()
            }))
        });
        &INSTANCE
    }

    pub fn is_process(&self) -> bool {
        Arc::ptr_eq(&self.0, &Self::process().0)
    }

    /// A private in-memory environment with no inherited or persistent OS access.
    pub fn isolated() -> Self {
        Self(Arc::default())
    }

    /// The caller retains this lease for the lifetime of its configuration or plugin.
    #[track_caller]
    pub fn register(&self, owner: &str, fields: &[Field]) -> io::Result<Registration> {
        self.0.registry.register(owner, fields)
    }

    /// Metadata only. Values (including credentials) are never part of the registry.
    pub fn catalog(&self) -> Vec<Declaration> {
        self.0.registry.declarations()
    }

    pub fn reader(&self, owner: &str) -> Reader {
        Reader {
            environment: self.clone(),
            owner: owner.to_owned(),
        }
    }

    fn effective(&self, owner: &str, name: &str) -> Option<OsString> {
        let key = registry::key(name);
        if !self.0.registry.permits(owner, &key, None) {
            return None;
        }
        let value = self
            .0
            .temporary
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(key.as_ref())
            .cloned();
        value.or_else(|| self.0.host.then(|| host::process(name)).flatten())
    }

    /// None removes this scope's entry. An empty value is explicitly present.
    /// Persistent writes don't retroactively change the launching shell or this process.
    pub fn write(
        &self,
        owner: &str,
        scope: Scope,
        name: &str,
        value: Option<&OsStr>,
    ) -> io::Result<()> {
        let key = registry::key(name);
        if !self.0.registry.permits(owner, &key, Some(scope)) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if value.is_some_and(|v| {
            v.as_encoded_bytes().contains(&0)
                || self
                    .0
                    .registry
                    .integer(owner, &key)
                    .is_some_and(|rule| rule.parse(v).is_none())
        }) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        match scope {
            Scope::Temporary => {
                let mut entries = self.0.temporary.write().unwrap_or_else(|e| e.into_inner());
                if let Some(value) = value {
                    entries.insert(key.into_owned(), value.to_owned());
                } else {
                    entries.remove(key.as_ref());
                }
                Ok(())
            }
            _ if !self.0.host => Err(io::ErrorKind::Unsupported.into()),
            _ => host::write(scope, name, value),
        }
    }
}

/// A reader is bound to the consumer, not to a snapshot of its grants.
#[derive(Clone)]
pub struct Reader {
    environment: Environment,
    owner: String,
}

impl Reader {
    pub fn get_os(&self, name: &str) -> Option<OsString> {
        self.environment.effective(&self.owner, name)
    }

    pub fn integer(&self, name: &str) -> Option<u64> {
        let rule = self
            .environment
            .0
            .registry
            .integer(&self.owner, &registry::key(name))?;
        Some(
            self.get_os(name)
                .as_deref()
                .and_then(|value| rule.parse(value))
                .unwrap_or(rule.default),
        )
    }

    pub fn read(&self, scope: Scope, name: &str) -> io::Result<Option<OsString>> {
        if scope == Scope::Temporary {
            return Ok(self.get_os(name));
        }
        if !self
            .environment
            .0
            .registry
            .permits(&self.owner, &registry::key(name), None)
        {
            return Ok(None);
        }
        if !self.environment.0.host {
            return Err(io::ErrorKind::Unsupported.into());
        }
        host::read(scope, name)
    }
}
