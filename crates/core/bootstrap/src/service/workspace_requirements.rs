//! Host-owned requirements, resolved before any run is admitted or recovered.
use core_runtime_services::event_scopes::normalize_workspace;
use std::{
    collections::{HashMap, HashSet},
    io,
    sync::{Arc, RwLock},
};

#[derive(Clone, Default)]
pub(super) struct WorkspaceRequirements {
    required: Arc<HashMap<String, HashSet<String>>>,
    loaded: Arc<RwLock<HashSet<String>>>,
    sessions: Arc<std::sync::OnceLock<SessionExtensions>>,
}

#[derive(Clone, Default)]
pub(super) struct SessionExtensions {
    grants: Arc<RwLock<HashMap<String, HashSet<String>>>>,
}

impl SessionExtensions {
    pub(super) fn sessions_for(&self, extension: &str) -> Vec<String> {
        let Ok(grants) = self.grants.read() else {
            return Vec::new();
        };
        let mut ids: Vec<_> = grants
            .iter()
            .filter(|(_, extensions)| extensions.contains(extension))
            .map(|(session, _)| session.clone())
            .collect();
        ids.sort();
        ids
    }

    pub(super) fn allows(&self, extension: &str, session: &str) -> bool {
        self.grants.read().is_ok_and(|grants| {
            grants
                .get(session)
                .is_some_and(|plugins| plugins.contains(extension))
        })
    }

    // Removing a permission is monotonic until the next trusted host startup.
    fn narrow(&self, session: &str, selected: &HashSet<String>) -> bool {
        let Ok(mut grants) = self.grants.write() else {
            return false;
        };
        let Some(scope) = grants.get_mut(session) else {
            return false;
        };
        scope.retain(|entry| selected.contains(entry));
        scope == selected
    }
}

impl WorkspaceRequirements {
    pub(super) fn from_config(config: &serde_json::Value) -> io::Result<Self> {
        let mut required = HashMap::new();
        if let Some(value) = config.get("required_workspace_extensions") {
            let map: HashMap<String, HashSet<String>> = serde_json::from_value(value.clone())?;
            for (path, entries) in map {
                let key = normalize_workspace(&path).map_err(io::Error::other)?;
                if entries.iter().any(|e| e.trim().is_empty())
                    || required.insert(key, entries).is_some()
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "invalid workspace extension requirements",
                    ));
                }
            }
        }
        Ok(Self {
            required: Arc::new(required),
            ..Default::default()
        })
    }

    pub(super) fn needs_preflight(&self, registered: &HashSet<String>) -> bool {
        self.required
            .values()
            .any(|required| !required.is_disjoint(registered))
    }

    pub(super) fn publish(&self, loaded: HashSet<String>) -> io::Result<()> {
        *self
            .loaded
            .write()
            .map_err(|_| io::Error::other("extension registry unavailable"))? = loaded;
        Ok(())
    }

    pub(super) fn ready(&self, workspace: &str) -> bool {
        self.required.get(workspace).is_none_or(|required| {
            self.loaded
                .read()
                .is_ok_and(|loaded| required.is_subset(&loaded))
        })
    }

    pub(super) fn ready_for(&self, workspace: &str, session: &str) -> bool {
        self.ready(workspace)
            && self.session_extensions().is_none_or(|policy| {
                self.required
                    .get(workspace)
                    .is_none_or(|required| required.iter().all(|name| policy.allows(name, session)))
            })
    }

    pub(super) fn restrict_sessions(
        &self,
        grants: HashMap<String, HashSet<String>>,
    ) -> io::Result<()> {
        self.sessions
            .set(SessionExtensions {
                grants: Arc::new(RwLock::new(grants)),
            })
            .map_err(|_| io::Error::other("session extension policy already installed"))
    }

    pub(super) fn session_extensions(&self) -> Option<&SessionExtensions> {
        self.sessions.get()
    }

    pub(super) fn select_extensions(&self, session: &str, selected: &[String]) -> bool {
        let names: HashSet<_> = selected.iter().cloned().collect();
        self.session_extensions()
            .is_some_and(|policy| policy.narrow(session, &names))
            && self
                .loaded
                .read()
                .is_ok_and(|loaded| names.is_subset(&loaded))
    }

    pub(super) fn unavailable(&self) -> usize {
        self.required.keys().filter(|key| !self.ready(key)).count()
    }
}
