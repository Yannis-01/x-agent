//! Only explicit user choices reach this path. Never hold a session metadata
//! write guard while writing preferences, publishing settings or reading routes.
use super::*;
use model_selection_contracts::ModelSync;

impl Selection {
    pub(super) async fn remember_selection(
        &self,
        id: &SessionId,
        caller: Option<ModelRouteScope>,
        scope: Option<ModelRouteScope>,
        model: &ModelRef,
    ) -> ModelSync {
        let _serial = self.preferences.lock().await;
        let Ok(store) = self.transcript() else {
            return ModelSync::default();
        };
        // A later switch may already have overtaken this response.
        if store.get(id).await.ok().flatten().as_ref() != Some(model) {
            return ModelSync::default();
        }
        // A project-only choice must not update either user default.
        let sync_user = scope.as_ref().is_none_or(|route| {
            route.workspace_id.is_none()
                || self
                    .config
                    .catalog
                    .is_available_for(&ModelRouteScope::new(&route.owner_id, None), model)
        });
        let selection = self.clone();
        let choice = model.clone();
        let result = tokio::task::spawn_blocking(move || {
            if !sync_user {
                return false;
            }
            let owner = caller
                .as_ref()
                .map_or(TurnAdmissionScope::Launcher, |scope| {
                    TurnAdmissionScope::Owner(&scope.owner_id)
                });
            let saved = selection.config.store.read_default(owner);
            matches!(saved, Ok(Some(ref current)) if current == &choice)
                || selection.update_default(owner, Some(&choice)).is_ok()
        })
        .await;
        let preference = result.unwrap_or(false);
        let (user, project) = match &self.config.settings_sync {
            Some(sync) => sync(scope, model.clone(), sync_user).await,
            None => (false, false),
        };
        ModelSync {
            preference,
            user,
            project,
        }
    }
}
