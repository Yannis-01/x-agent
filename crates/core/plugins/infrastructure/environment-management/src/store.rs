//! 插件内部存储。临时覆盖按进程共享，持久化操作委托给平台适配器。
use crate::{
    host,
    registry::{self, Registration},
};
use environment_management_contracts::{Declaration, Field, IntegerRule, Scope};
use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    io,
    sync::{Arc, LazyLock, RwLock},
};

fn parse_integer(rule: &IntegerRule, value: &OsStr) -> Option<u64> {
    value
        .to_str()?
        .parse::<u64>()
        .ok()
        .filter(|v| rule.range.contains(v))
}

#[derive(Default)]
struct State {
    registry: registry::Catalog,
    temporary: RwLock<HashMap<String, OsString>>,
    host: bool,
}

/// Clones share the same grants and temporary values.
#[derive(Clone)]
pub(crate) struct Store(Arc<State>);

impl Store {
    /// Shared by the Cordis runtimes of one Core process.
    pub(crate) fn process() -> &'static Self {
        static INSTANCE: LazyLock<Store> = LazyLock::new(|| {
            Store(Arc::new(State {
                host: true,
                ..State::default()
            }))
        });
        &INSTANCE
    }

    pub(crate) fn is_process(&self) -> bool {
        Arc::ptr_eq(&self.0, &Self::process().0)
    }

    /// A private in-memory environment with no inherited or persistent OS access.
    pub(crate) fn isolated() -> Self {
        Self(Arc::default())
    }

    /// The caller retains this lease for the lifetime of its configuration or plugin.
    #[track_caller]
    pub(crate) fn register(&self, owner: &str, fields: &[Field]) -> io::Result<Registration> {
        self.0.registry.register(owner, fields)
    }

    /// Metadata only. Values (including credentials) are never part of the registry.
    pub(crate) fn catalog(&self) -> Vec<Declaration> {
        self.0.registry.declarations()
    }

    pub(crate) fn reader(&self, owner: &str) -> Reader {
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
    pub(crate) fn write(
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
                    .is_some_and(|rule| parse_integer(&rule, v).is_none())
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
pub(crate) struct Reader {
    environment: Store,
    owner: String,
}

impl Reader {
    pub(crate) fn get_os(&self, name: &str) -> Option<OsString> {
        self.environment.effective(&self.owner, name)
    }

    pub(crate) fn integer(&self, name: &str) -> Option<u64> {
        let rule = self
            .environment
            .0
            .registry
            .integer(&self.owner, &registry::key(name))?;
        Some(
            self.get_os(name)
                .as_deref()
                .and_then(|value| parse_integer(&rule, value))
                .unwrap_or(rule.default),
        )
    }

    pub(crate) fn read(&self, scope: Scope, name: &str) -> io::Result<Option<OsString>> {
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

#[cfg(test)]
#[path = "../tests/unit/store.rs"]
mod tests;
