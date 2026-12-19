//! Only explicit user choices reach this path. Never hold a session metadata
//! write guard while writing preferences, publishing settings or reading routes.
use super::*;
use model_selection_contracts::ModelSync;

impl Selection {
    pub(super) async fn remember_selection(
        &self,
        id: &SessionId,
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
        // Session switches never change personal defaults, even if the
        // project is missing or its settings cannot be written.
        let (Some(scope), Some(sync)) = (
            scope.filter(|route| route.workspace_id.is_some()),
            &self.config.settings_sync,
        ) else {
            return ModelSync::default();
        };
        let (_, project) = sync(Some(scope), model.clone(), false).await;
        ModelSync {
            project,
            ..ModelSync::default()
        }
    }
}
