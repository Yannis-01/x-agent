//! Translate accepted file changes into notifications for active workspace bindings.
use cordis_plugin_sdk::{
    InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError, Service,
};
use core_contracts::settings::WorkspaceHandle;
use core_services::base::{
    SettingsProvider,
    settings_events::{ConfigChanged, SettingsChange},
};
use std::{
    collections::HashMap,
    convert::Infallible,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio::sync::watch;

struct Binding {
    files: Vec<PathBuf>,
    updates: watch::Sender<Option<SettingsChange>>,
}

#[derive(Default)]
pub struct WorkspaceChanges(Mutex<HashMap<WorkspaceHandle, Binding>>);
impl Service for WorkspaceChanges {
    const NAME: &'static str = "codeagent.workspace.settings.changes";
}

impl WorkspaceChanges {
    pub fn bind(&self, workspace: WorkspaceHandle, files: Vec<PathBuf>) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(workspace)
            .or_insert_with(|| Binding {
                files,
                updates: watch::channel(None).0,
            });
    }

    pub fn close(&self, workspace: &WorkspaceHandle) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(workspace);
    }

    pub fn subscribe(
        &self,
        workspace: &WorkspaceHandle,
    ) -> Option<watch::Receiver<Option<SettingsChange>>> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(workspace)
            .map(|b| b.updates.subscribe())
    }

    fn changed(&self, change: &SettingsChange) {
        let senders: Vec<_> = self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|binding| binding.files.contains(&change.path))
            .map(|binding| binding.updates.clone())
            .collect();
        for sender in senders {
            sender.send_replace(Some(change.clone()));
        }
    }
}

pub struct WorkspaceChangesPlugin;
impl Plugin for WorkspaceChangesPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ResourceError;
    fn name(&self) -> &str {
        WorkspaceChanges::NAME
    }
    fn prepare(&self, _: ()) -> Result<(), Self::PrepareError> {
        Ok(())
    }
    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none().require::<SettingsProvider>()
    }
    async fn apply(&self, ctx: PluginRunContext, _: &()) -> Result<(), Self::ApplyError> {
        let state = Arc::new(WorkspaceChanges::default());
        ctx.provide(state.clone())?;
        let listener = state.clone();
        ctx.on(Listener::<ConfigChanged>::observer(move |_, change| {
            let listener = listener.clone();
            async move {
                listener.changed(&change);
                Ok(())
            }
        })
        .options(ListenerOptions::global()))?;
        ctx.defer(
            "close workspace settings subscriptions",
            move || async move {
                state.0.lock().unwrap_or_else(|e| e.into_inner()).clear();
                Ok::<_, Infallible>(())
            },
        )?;
        Ok(())
    }
}
