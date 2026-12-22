//! Plugin-provided declarative hooks: load `hooks` components, register them
//! under a per-catalog owner lease, and remove stale sources on reconcile.
use crate::{PluginCatalog, providers::PluginInstance};
use hook_management_contracts::*;
use plugin_management_contracts::PluginScope;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_FILES: usize = 32;

fn lease_counter() -> &'static AtomicU64 {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    &COUNTER
}

pub(crate) fn new_hook_owner_lease() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_nanos())
        .unwrap_or(0);
    format!(
        "pm-{}-{}",
        nanos,
        lease_counter().fetch_add(1, Ordering::Relaxed)
    )
}

fn expand_placeholders(value: &mut Value, root: &Path) {
    match value {
        Value::String(text) => {
            let root = root.to_string_lossy();
            *text = text
                .replace("${CLAUDE_PLUGIN_ROOT}", &root)
                .replace("${CODEAGENT3_PLUGIN_ROOT}", &root)
                .replace("${CLAUDE_PLUGIN_DATA}", &root)
                .replace("${CODEAGENT3_PLUGIN_DATA}", &root);
        }
        Value::Array(items) => items
            .iter_mut()
            .for_each(|item| expand_placeholders(item, root)),
        Value::Object(fields) => fields
            .values_mut()
            .for_each(|item| expand_placeholders(item, root)),
        _ => {}
    }
}

fn read_bounded(path: &Path) -> Result<Vec<u8>, &'static str> {
    let metadata = std::fs::metadata(path).map_err(|_| "hooks.missing_file")?;
    if metadata.len() > MAX_FILE_BYTES {
        return Err("hooks.too_large");
    }
    std::fs::read(path).map_err(|_| "hooks.missing_file")
}

/// `None` means the installation has no hooks component. `Some(registrations)`
/// always registers a source, even when the component is empty (tombstone).
pub(crate) fn load_plugin_hooks(
    instance: &PluginInstance,
) -> Option<Result<Vec<HookRegistration>, &'static str>> {
    let declared = instance
        .manifest
        .hooks
        .as_ref()
        .map(|paths| paths.paths().to_vec())
        .unwrap_or_else(|| vec!["hooks/hooks.json".to_owned()]);
    let default_only = instance.manifest.hooks.is_none();

    let mut files = Vec::new();
    for relative in &declared {
        let path = instance.root.join(relative);
        if path.is_dir() {
            let entries = match std::fs::read_dir(&path) {
                Ok(entries) => entries,
                Err(_) => return Some(Err("hooks.missing_file")),
            };
            let mut names: Vec<PathBuf> = entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
                .collect();
            names.sort();
            files.extend(names);
        } else if path.exists() {
            files.push(path);
        } else if default_only {
            return None;
        } else {
            return Some(Err("hooks.missing_file"));
        }
    }
    if files.len() > MAX_FILES {
        return Some(Err("hooks.too_large"));
    }

    let mut events: BTreeMap<String, Vec<HookMatcher>> = BTreeMap::new();
    let mut total = 0usize;
    for file in files {
        let bytes = match read_bounded(&file) {
            Ok(bytes) => bytes,
            Err(code) => return Some(Err(code)),
        };
        total = total.saturating_add(bytes.len());
        if total as u64 > MAX_FILE_BYTES {
            return Some(Err("hooks.too_large"));
        }
        let document: Value = match serde_json::from_slice(&bytes) {
            Ok(document) => document,
            Err(_) => return Some(Err("hooks.parse_failed")),
        };
        let Some(hooks) = document.get("hooks") else {
            continue;
        };
        if hooks.is_null() {
            continue;
        }
        let Some(hooks) = hooks.as_object() else {
            return Some(Err("hooks.parse_failed"));
        };
        for (event, groups) in hooks {
            let Some(groups) = groups.as_array() else {
                return Some(Err("hooks.parse_failed"));
            };
            for (index, raw) in groups.iter().enumerate() {
                let mut value = raw.clone();
                expand_placeholders(&mut value, &instance.root);
                let mut matcher: HookMatcher = match serde_json::from_value(value) {
                    Ok(matcher) => matcher,
                    Err(_) => return Some(Err("hooks.parse_failed")),
                };
                for hook in &mut matcher.hooks {
                    match &hook.handler {
                        HookHandler::Command { command, .. } => {
                            if command.trim().is_empty()
                                && hook
                                    .command_powershell
                                    .as_deref()
                                    .is_none_or(|value| value.trim().is_empty())
                            {
                                return Some(Err("hooks.invalid_command"));
                            }
                        }
                        _ => return Some(Err("hooks.handler_forbidden")),
                    }
                    let id = hook
                        .id
                        .clone()
                        .filter(|id| !id.trim().is_empty())
                        .unwrap_or_else(|| index.to_string());
                    hook.id = Some(format!("{}:{}", instance.id, id));
                }
                events.entry(event.clone()).or_default().push(matcher);
            }
        }
    }
    Some(Ok(vec![HookRegistration {
        origin: HookOrigin {
            dialect: HookDialect::CodeAgent,
            id: String::new(),
            level: HookLevel::User,
            kind: HookSourceKind::Plugin,
            cwd: PathBuf::new(),
            session_id: None,
            content_hash: String::new(),
            security: false,
        },
        settings: json!({ "hooks": events }),
    }]))
}

impl PluginCatalog {
    pub(crate) async fn reconcile_hooks(&self, instances: &[Arc<PluginInstance>]) {
        let Some(hooks) = &self.hook_service else {
            return;
        };
        let mut desired = std::collections::HashSet::new();
        for instance in instances {
            let (scope, cwd) = match &instance.project {
                Some(root) => {
                    let scope = if instance.scope == PluginScope::Local {
                        PluginHookScope::Local { root: root.clone() }
                    } else {
                        PluginHookScope::Project { root: root.clone() }
                    };
                    (scope, root.clone())
                }
                None => (PluginHookScope::Global, self.config.working_dir.clone()),
            };
            let source = PluginHookSource {
                plugin_id: instance.id.clone(),
                version: instance
                    .manifest
                    .version
                    .clone()
                    .unwrap_or_else(|| "0.0.0".to_owned()),
                scope,
                cwd,
                owner_lease: self.hook_owner_lease.clone(),
            };
            let source_id = source.source_id();
            let registrations = match load_plugin_hooks(instance) {
                None => continue,
                Some(Ok(registrations)) => registrations,
                Some(Err(code)) => {
                    agent_telemetry::event!(Warn, "plugin hooks component skipped");
                    tracing::warn!(
                        plugin = %instance.id,
                        code,
                        "plugin hooks component skipped"
                    );
                    Vec::new()
                }
            };
            match hooks.0.register_plugin(source, registrations) {
                Ok(receipt) => {
                    desired.insert(source_id.clone());
                    self.owned_hooks
                        .lock()
                        .unwrap()
                        .insert(source_id, (receipt.token, receipt.content_hash));
                }
                Err(error) => {
                    agent_telemetry::event!(Warn, "plugin hooks registration failed");
                    tracing::warn!(
                        plugin = %instance.id,
                        error = %error,
                        "plugin hooks registration failed"
                    );
                }
            }
        }
        let stale: Vec<(String, u64)> = self
            .owned_hooks
            .lock()
            .unwrap()
            .iter()
            .filter(|(id, _)| !desired.contains(*id))
            .map(|(id, (token, _))| (id.clone(), *token))
            .collect();
        for (source_id, token) in stale {
            if hooks
                .0
                .unregister_plugin(&source_id, token)
                .unwrap_or(false)
            {
                self.owned_hooks.lock().unwrap().remove(&source_id);
            }
        }
        let keep: Vec<String> = self.owned_hooks.lock().unwrap().keys().cloned().collect();
        let _ = hooks.0.prune_plugin_sources(&self.hook_owner_lease, keep);
    }
}
