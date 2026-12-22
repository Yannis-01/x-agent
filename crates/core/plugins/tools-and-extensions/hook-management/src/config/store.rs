//! Registration scopes and configuration-service snapshots have independent storage.
use super::{Entry, Snapshot, snapshot as registry};
use hook_management_contracts::*;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
#[derive(Default)]
struct Slot {
    settings_disabled: bool,
    settings_frozen: bool,
    generation: u64,
    base: Vec<Entry>,
    attached: Vec<(u64, u64, Vec<Entry>)>,
    diagnostics: Vec<String>,
}
#[derive(Default)]
struct State {
    next: u64,
    slots: HashMap<HookScope, Slot>,
    cwd_settings: HashMap<std::path::PathBuf, Arc<Snapshot>>,
    session_settings: HashMap<String, SessionSettings>,
}
struct SessionSettings {
    cwd: std::path::PathBuf,
    frozen: bool,
    snapshot: Arc<Snapshot>,
}
#[derive(Clone, Default)]
pub(crate) struct ScopedStore(Arc<Mutex<State>>);
impl ScopedStore {
    pub(crate) fn session_cwd(&self, session: &str) -> Option<std::path::PathBuf> {
        self.0
            .lock()
            .unwrap()
            .session_settings
            .get(session)
            .map(|slot| slot.cwd.clone())
    }

    pub fn settings_generation(&self, cwd: &std::path::Path, session: Option<&str>) -> Option<u64> {
        let state = self.0.lock().unwrap();
        match session {
            Some(id) => state
                .session_settings
                .get(id)
                .filter(|slot| slot.cwd == cwd)
                .map(|slot| slot.snapshot.generation),
            None => state
                .cwd_settings
                .get(cwd)
                .map(|snapshot| snapshot.generation),
        }
    }

    pub fn publish_settings(
        &self,
        cwd: &std::path::Path,
        registrations: Vec<HookRegistration>,
        session: Option<(&str, bool)>,
        reload: bool,
    ) -> Result<u64, HookError> {
        let mut snapshot = registry::build(registrations)?;
        let mut state = self.0.lock().unwrap();
        if let Some((id, _)) = session
            && let Some(existing) = state.session_settings.get(id)
            && existing.cwd == cwd
            && !reload
        {
            return Ok(existing.snapshot.generation);
        }
        state.next += 1;
        snapshot.generation = state.next;
        let snapshot = Arc::new(snapshot);
        state.cwd_settings.insert(cwd.into(), snapshot.clone());
        for settings in state.session_settings.values_mut() {
            if !settings.frozen && settings.cwd == cwd {
                settings.snapshot = snapshot.clone();
            }
        }
        if let Some((id, frozen)) = session {
            let frozen = state
                .session_settings
                .get(id)
                .map_or(frozen, |slot| slot.frozen);
            state.session_settings.insert(
                id.into(),
                SessionSettings {
                    cwd: cwd.into(),
                    frozen,
                    snapshot: snapshot.clone(),
                },
            );
        }
        Ok(snapshot.generation)
    }

    /// 强制刷新单个会话的设置快照。
    ///
    /// 与自动同步不同，这里**不检查 `frozen`**：会话级 hook 配置在会话开始时冻结，后续
    /// 全局设置变更不再影响它；只有显式 reload 才能让被冻结的会话重新读取配置。
    pub fn reload_session_settings(&self, session: &str) {
        let mut state = self.0.lock().unwrap();
        let Some(slot) = state.session_settings.get(session) else {
            return;
        };
        let Some(snapshot) = state.cwd_settings.get(&slot.cwd).cloned() else {
            return;
        };
        state.session_settings.get_mut(session).unwrap().snapshot = snapshot;
    }

    pub fn replace(
        &self,
        scope: HookScope,
        registrations: Vec<HookRegistration>,
    ) -> Result<u64, HookError> {
        let settings_frozen = matches!(scope, HookScope::Session { .. })
            && (registrations.is_empty()
                || registrations
                    .iter()
                    .any(|r| r.origin.kind == HookSourceKind::Settings));
        let snapshot = prepare(&scope, registrations, false)?;
        let mut state = self.0.lock().unwrap();
        state.next += 1;
        let generation = state.next;
        if matches!(scope, HookScope::Session { .. })
            && state
                .slots
                .get(&scope)
                .is_some_and(|slot| slot.settings_frozen)
        {
            return Err(HookError::Invalid(
                "session settings snapshot is frozen".into(),
            ));
        }
        let attached = if settings_frozen {
            state
                .slots
                .get_mut(&scope)
                .map(|slot| std::mem::take(&mut slot.attached))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        state.slots.insert(
            scope,
            Slot {
                generation,
                base: snapshot.entries,
                settings_disabled: snapshot.settings_disabled,
                settings_frozen,
                attached,
                diagnostics: snapshot.diagnostics,
            },
        );
        Ok(generation)
    }
    pub fn register(
        &self,
        scope: HookScope,
        registrations: Vec<HookRegistration>,
    ) -> Result<HookDisposer, HookError> {
        let snapshot = prepare(&scope, registrations, true)?;
        let mut state = self.0.lock().unwrap();
        state.next += 1;
        let id = state.next;
        let generation = id;
        let slot = state.slots.entry(scope.clone()).or_default();
        if matches!(scope, HookScope::Session { .. }) {
            let replacing = snapshot
                .entries
                .iter()
                .filter(|entry| matches!(entry.definition.handler, HookHandler::Callback { .. }))
                .map(|entry| entry.id.as_str())
                .collect::<std::collections::HashSet<_>>();
            slot.base.retain(|entry| {
                entry.origin.kind == HookSourceKind::Settings
                    || !replacing.contains(entry.id.as_str())
                    || !matches!(entry.definition.handler, HookHandler::Callback { .. })
            });
            for (_, _, entries) in &mut slot.attached {
                entries.retain(|entry| {
                    let overwrite = replacing.contains(entry.id.as_str())
                        && matches!(entry.definition.handler, HookHandler::Callback { .. });
                    if overwrite {
                        agent_telemetry::event!(Warn, "hook.callback.overwrite");
                        tracing::warn!("hook.callback.overwrite");
                    }
                    !overwrite
                });
            }
        }
        slot.generation = generation;
        slot.diagnostics.extend(snapshot.diagnostics);
        slot.attached.push((id, generation, snapshot.entries));
        let state = Arc::downgrade(&self.0);
        Ok(HookDisposer::new(id, generation, move || {
            if let Some(state) = state.upgrade() {
                let mut state = state.lock().unwrap();
                let removed = if let Some(slot) = state.slots.get_mut(&scope) {
                    let removed_entries =
                        slot.attached
                            .iter()
                            .any(|(rid, entry_generation, entries)| {
                                *rid == id && *entry_generation == generation && !entries.is_empty()
                            });
                    slot.attached.retain(|(rid, entry_generation, _)| {
                        *rid != id || *entry_generation != generation
                    });
                    removed_entries
                } else {
                    false
                };
                if removed {
                    state.next += 1;
                    let next = state.next;
                    state.slots.get_mut(&scope).unwrap().generation = next;
                }
            }
            Ok(())
        }))
    }
    pub fn unregister(&self, scope: HookScope, selector: HookSelector) -> Result<(), HookError> {
        let mut state = self.0.lock().unwrap();
        state.next += 1;
        let generation = state.next;
        let Some(slot) = state.slots.get_mut(&scope) else {
            return Ok(());
        };
        slot.generation = generation;
        let mut matched = 0;
        let mut keep = |entry: &Entry| {
            let remove = match &selector {
                HookSelector::ByHookId { hook_id } => entry.id == *hook_id,
                HookSelector::BySourceId { source_id } => entry.origin.id == *source_id,
                HookSelector::ByIndex {
                    event,
                    matcher,
                    index,
                } => {
                    if registry::canonical_event(event) == Some(entry.event.as_str())
                        && entry.matcher == *matcher
                    {
                        let selected = matched == *index;
                        matched += 1;
                        selected
                    } else {
                        false
                    }
                }
                HookSelector::All => true,
            };
            !remove
        };
        slot.base.retain(|entry| {
            if matches!(scope, HookScope::Session { .. })
                && entry.origin.kind == HookSourceKind::Settings
            {
                true
            } else {
                keep(entry)
            }
        });
        for (_, _, entries) in &mut slot.attached {
            entries.retain(&mut keep);
        }
        Ok(())
    }
    pub fn current(
        &self,
        cwd: &std::path::Path,
        session: &str,
        force_disabled: bool,
    ) -> Arc<Snapshot> {
        self.snapshot(cwd, session, force_disabled, true)
    }
    pub fn listing(
        &self,
        cwd: &std::path::Path,
        session: &str,
        force_disabled: bool,
    ) -> Arc<Snapshot> {
        self.snapshot(cwd, session, force_disabled, false)
    }
    fn snapshot(
        &self,
        cwd: &std::path::Path,
        session: &str,
        force_disabled: bool,
        filter_disabled: bool,
    ) -> Arc<Snapshot> {
        let state = self.0.lock().unwrap();
        let mut out = Snapshot::default();
        let settings = if session.is_empty() {
            state.cwd_settings.get(cwd)
        } else {
            state
                .session_settings
                .get(session)
                .filter(|settings| settings.cwd == cwd)
                .map(|settings| &settings.snapshot)
        };
        if let Some(settings) = settings {
            out.generation = settings.generation;
            out.settings_disabled = settings.settings_disabled;
            out.entries.extend(settings.entries.clone());
            out.diagnostics.extend(settings.diagnostics.clone());
        }
        for scope in [
            Some(HookScope::Global),
            Some(HookScope::Cwd { cwd: cwd.into() }),
            (!session.is_empty()).then(|| HookScope::Session {
                session_id: session.into(),
            }),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(slot) = state.slots.get(&scope) {
                out.generation = out.generation.max(slot.generation);
                out.settings_disabled |= slot.settings_disabled;
                out.entries.extend(slot.base.clone());
                out.diagnostics.extend(slot.diagnostics.clone());
                for (_, _, entries) in &slot.attached {
                    out.entries.extend(entries.clone());
                }
            }
        }
        out.settings_disabled |= force_disabled;
        if filter_disabled && out.settings_disabled {
            out.entries
                .retain(|entry| entry.origin.kind != HookSourceKind::Settings);
        }
        Arc::new(out)
    }
    pub fn clear(&self) {
        *self.0.lock().unwrap() = State::default();
    }
    pub fn end_session(&self, session: &str) {
        let mut state = self.0.lock().unwrap();
        state.session_settings.remove(session);
        state.slots.remove(&HookScope::Session {
            session_id: session.into(),
        });
    }
}
fn prepare(
    scope: &HookScope,
    mut registrations: Vec<HookRegistration>,
    runtime: bool,
) -> Result<Snapshot, HookError> {
    for registration in &mut registrations {
        if runtime
            && let Some(hooks) = registration
                .settings
                .get_mut("hooks")
                .and_then(serde_json::Value::as_object_mut)
        {
            hooks.retain(|event, _| crate::codec::accepts(registration.origin.dialect, event));
        }
        match scope {
            HookScope::Cwd { cwd } => {
                if !cwd.is_absolute() {
                    return Err(HookError::Invalid("absolute scope cwd required".into()));
                }
                registration.origin.cwd = cwd.clone();
            }
            HookScope::Session { session_id } => {
                registration.origin.session_id = Some(session_id.clone())
            }
            HookScope::Global => {}
        }
    }
    let snapshot = registry::build(registrations)?;
    for entry in &snapshot.entries {
        if matches!(&entry.definition.handler,HookHandler::Callback {callback} if callback.mode==CallbackMode::Boolean)
            && (!runtime || !matches!(scope, HookScope::Session { .. }))
        {
            return Err(HookError::Invalid(
                "function and Boolean callback are runtime session-only".into(),
            ));
        }
    }
    Ok(snapshot)
}
