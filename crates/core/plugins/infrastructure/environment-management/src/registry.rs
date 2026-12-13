use environment_management_contracts::{Declaration, Field, IntegerRule, Scope};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    io,
    sync::{Arc, RwLock, Weak},
};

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
                        file: field.source().file(),
                        line: field.source().line(),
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
pub(crate) struct Registration {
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
