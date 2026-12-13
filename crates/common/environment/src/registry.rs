use crate::Scope;
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    io,
    panic::Location,
    sync::{Arc, RwLock, Weak},
};

/// Non-negative integer values. Invalid inherited values use the component's
/// default, while an explicit out-of-range write is rejected.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IntegerRule {
    pub range: std::ops::RangeInclusive<u64>,
    pub default: u64,
}

impl IntegerRule {
    pub fn parse(&self, value: &std::ffi::OsStr) -> Option<u64> {
        value
            .to_str()?
            .parse::<u64>()
            .ok()
            .filter(|v| self.range.contains(v))
    }
}

/// Field names are literal OS names, including e.g. ProgramFiles(x86).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Field {
    pub name: String,
    pub sensitive: bool,
    pub description: String,
    pub integer: Option<IntegerRule>,
    writable: Vec<Scope>,
    source: &'static Location<'static>,
}

impl Field {
    #[track_caller]
    pub fn new(name: &str) -> Self {
        Self {
            source: Location::caller(),
            name: name.into(),
            sensitive: false,
            description: String::new(),
            integer: None,
            writable: Vec::new(),
        }
    }

    /// Location of the component declaration before crossing service boundaries.
    pub fn source(&self) -> &'static Location<'static> {
        self.source
    }

    pub fn integer(mut self, range: std::ops::RangeInclusive<u64>, default: u64) -> Self {
        self.integer = Some(IntegerRule { range, default });
        self
    }

    pub fn sensitive(mut self) -> Self {
        self.sensitive = true;
        self
    }

    pub fn description(mut self, text: &str) -> Self {
        self.description = text.to_owned();
        self
    }

    pub fn writable(mut self, scope: Scope) -> Self {
        if !self.can_write(scope) {
            self.writable.push(scope);
        }
        self
    }

    pub fn can_write(&self, scope: Scope) -> bool {
        self.writable.contains(&scope)
    }
}

/// Only the declaration location and metadata, never the value.
#[derive(Clone, Debug)]
pub struct Declaration {
    pub owner: String,
    pub field: Field,
    pub file: &'static str,
    pub line: u32,
}

pub(crate) fn key(name: &str) -> Cow<'_, str> {
    #[cfg(windows)]
    if name.bytes().any(|byte| byte.is_ascii_lowercase()) {
        return Cow::Owned(name.to_ascii_uppercase());
    }
    Cow::Borrowed(name)
}

struct Entry {
    declaration: Declaration,
    lease: Arc<()>,
}

type Owners = BTreeMap<String, BTreeMap<String, Vec<Entry>>>;

#[derive(Default)]
pub(crate) struct Catalog(Arc<RwLock<Owners>>);

impl Catalog {
    #[track_caller]
    pub(crate) fn register(&self, owner: &str, fields: &[Field]) -> io::Result<Registration> {
        let lease = Arc::new(());
        self.insert(owner, fields, &lease)?;
        Ok(Registration {
            catalog: Arc::downgrade(&self.0),
            owner: owner.to_owned(),
            lease,
        })
    }

    fn insert(&self, owner: &str, fields: &[Field], lease: &Arc<()>) -> io::Result<()> {
        let mut names = BTreeSet::new();
        if owner.trim().is_empty()
            || owner.chars().any(char::is_control)
            || fields.is_empty()
            || fields.iter().any(|field| {
                let name = &field.name;
                if field
                    .integer
                    .as_ref()
                    .is_some_and(|rule| !rule.range.contains(&rule.default))
                {
                    return true;
                }
                name.is_empty() || name.contains(['=', '\0', '*', '?']) || !names.insert(key(name))
            })
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid or duplicate environment declaration",
            ));
        }
        let mut catalog = self.0.write().unwrap_or_else(|e| e.into_inner());
        let grants = catalog.entry(owner.into()).or_default();
        for field in fields {
            grants
                .entry(key(&field.name).into_owned())
                .or_default()
                .push(Entry {
                    declaration: Declaration {
                        owner: owner.into(),
                        field: field.clone(),
                        file: field.source.file(),
                        line: field.source.line(),
                    },
                    lease: lease.clone(),
                });
        }
        Ok(())
    }

    pub(crate) fn permits(&self, owner: &str, name: &str, write: Option<Scope>) -> bool {
        let catalog = self.0.read().unwrap_or_else(|e| e.into_inner());
        catalog
            .get(owner)
            .and_then(|fields| fields.get(name))
            .is_some_and(|entries| {
                entries
                    .iter()
                    .any(|entry| write.is_none_or(|scope| entry.declaration.field.can_write(scope)))
            })
    }

    pub(crate) fn integer(&self, owner: &str, name: &str) -> Option<IntegerRule> {
        let catalog = self.0.read().unwrap_or_else(|e| e.into_inner());
        catalog
            .get(owner)?
            .get(name)?
            .iter()
            .find_map(|entry| entry.declaration.field.integer.clone())
    }

    pub(crate) fn declarations(&self) -> Vec<Declaration> {
        let catalog = self.0.read().unwrap_or_else(|e| e.into_inner());
        catalog
            .values()
            .flat_map(|fields| fields.values().flatten())
            .map(|entry| entry.declaration.clone())
            .collect()
    }
}

/// Dropping one lease never revokes another plugin or a concurrent config read.
#[must_use = "retain the registration until the plugin or configuration retires"]
pub struct Registration {
    catalog: Weak<RwLock<Owners>>,
    owner: String,
    lease: Arc<()>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        let Some(catalog) = self.catalog.upgrade() else {
            return;
        };
        let mut catalog = catalog.write().unwrap_or_else(|e| e.into_inner());
        if let Some(fields) = catalog.get_mut(&self.owner) {
            fields.retain(|_, entries| {
                entries.retain(|entry| !Arc::ptr_eq(&entry.lease, &self.lease));
                !entries.is_empty()
            });
            if fields.is_empty() {
                catalog.remove(&self.owner);
            }
        }
    }
}
