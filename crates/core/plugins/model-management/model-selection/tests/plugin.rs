use agent_runtime_contracts::TurnAdmissionScope;
use codeagent_plugin_model_selection::{ModelSelectionPlugin, SelectionConfig};
use cordis_plugin_sdk::{PreparedPlugin, Runtime, ServiceVisibility, sdk::PropertyContextExt};
use core_contracts::{ModelRef, ModelRole, ModelRouteScope};
use model_access_contracts::{
    ModelSelectionBackend, ModelSelectionCatalog, ModelSelectionCommit, ModelSelectionError,
};
mod support;
use model_selection_contracts::services::ModelSelector;
use std::sync::Arc;
use support::Preferences;
use tokio::runtime::Handle;

const OWNER: TurnAdmissionScope<'static> = TurnAdmissionScope::Owner("local-user");

#[test]
fn explicit_turn_override_skips_the_session_selector_and_has_no_stored_revision() {
    use codeagent_plugin_model_selection::choose_for_admission;
    let requested = model_ref("custom", "requested");
    let chosen = choose_for_admission(
        || panic!("explicit overrides do not read session state"),
        "session",
        OWNER,
        Some(&requested),
    )
    .unwrap();
    assert_eq!(chosen.model, requested);
    assert!(chosen.stored.is_none());
    assert!(chosen.revision.is_none());
    assert!(matches!(
        choose_for_admission(|| None, "session", OWNER, None),
        Err(ModelSelectionError::Unavailable)
    ));
}

struct TestCatalog {
    default: ModelRef,
    alternatives: Vec<ModelRef>,
    small_models: Vec<ModelRef>,
}

impl ModelSelectionCatalog for TestCatalog {
    fn deployment_default(&self) -> &ModelRef {
        &self.default
    }

    fn is_available(&self, model: &ModelRef) -> bool {
        *model == self.default
            || self.alternatives.contains(model)
            || self.small_models.contains(model)
    }

    fn role_model(
        &self,
        _scope: Option<&ModelRouteScope>,
        preferred_provider: Option<&str>,
        role: ModelRole,
    ) -> Option<ModelRef> {
        if role == ModelRole::Classifier {
            return None;
        }
        if role == ModelRole::Small {
            return self
                .small_models
                .iter()
                .find(|model| model.provider_id.as_deref() == preferred_provider)
                .cloned();
        }
        Some(
            self.alternatives
                .iter()
                .find(|model| model.provider_id.as_deref() == preferred_provider)
                .unwrap_or(&self.default)
                .clone(),
        )
    }

    fn commit_if_available(
        &self,
        model: &ModelRef,
        commit: ModelSelectionCommit<'_>,
    ) -> Result<(), ModelSelectionError> {
        if !self.is_available(model) {
            return Err(ModelSelectionError::ModelUnavailable);
        }
        commit()
    }
}

fn model_ref(provider_id: &str, model_id: &str) -> ModelRef {
    ModelRef {
        provider_id: Some(provider_id.into()),
        model_id: model_id.into(),
    }
}

#[tokio::test]
async fn available_project_selection_precedes_personal_and_deployment_defaults() {
    let personal = model_ref("user", "personal");
    let user = model_ref("user", "main");
    let project = model_ref("project", "alternate");
    let scope = ModelRouteScope::new("local-user", Some("workspace-local".into()));
    let config = SelectionConfig::new(
        Arc::new(Preferences::default()),
        Arc::new(TestCatalog {
            default: user.clone(),
            alternatives: vec![project.clone(), personal.clone()],
            small_models: vec![],
        }),
    )
    .with_project_default({
        let project = project.clone();
        let scope = scope.clone();
        move |routes| {
            Ok(Some(if routes == &scope {
                project.clone()
            } else {
                model_ref("missing", "absent")
            }))
        }
    });
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let _fiber = context
        .spawn(PreparedPlugin::prepare(ModelSelectionPlugin, config).unwrap())
        .await
        .unwrap();
    let selector = context.get::<ModelSelector>().unwrap();
    selector
        .call(|selector, _| {
            assert_eq!(selector.initial_model(OWNER).unwrap(), user);
            assert_eq!(selector.initial_model_for(OWNER, &scope).unwrap(), project);
            let sibling = ModelRouteScope::new("local-user", Some("other".into()));
            assert_eq!(selector.initial_model_for(OWNER, &sibling).unwrap(), user);
            selector.set_default(OWNER, Some(&personal)).unwrap();
            assert_eq!(selector.initial_model_for(OWNER, &scope).unwrap(), project);
            assert_eq!(selector.initial_model_for(OWNER, &sibling).unwrap(), personal);
        })
        .unwrap();
}

#[tokio::test]
async fn preferences_and_role_defaults_do_not_require_session_storage() {
    let default = model_ref("first", "model-a");
    let alternative = model_ref("second", "model-b");
    let small = model_ref("first", "small-model");
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let fiber = context
        .spawn(
            PreparedPlugin::prepare(
                ModelSelectionPlugin,
                SelectionConfig::new(
                    Arc::new(Preferences::default()),
                    Arc::new(TestCatalog {
                        default: default.clone(),
                        alternatives: vec![alternative.clone()],
                        small_models: vec![small.clone()],
                    }),
                )
                .with_model_resolver({
                    let alternative = alternative.clone();
                    Arc::new(move |scope, model| {
                        assert_eq!(scope.unwrap().owner_id, "local-user");
                        assert!(model.provider_id.is_none());
                        (model.model_id == alternative.model_id).then(|| alternative.clone())
                    })
                }),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let selector = context
        .reflect()
        .get::<ModelSelector>(ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    assert_eq!(selector.default_preference(OWNER).unwrap(), None);
    let model_id_only = ModelRef {
        provider_id: None,
        model_id: alternative.model_id.clone(),
    };
    selector.set_default(OWNER, Some(&model_id_only)).unwrap();
    assert_eq!(
        selector.default_preference(OWNER).unwrap(),
        Some(alternative.clone())
    );
    assert_eq!(selector.initial_model(OWNER).unwrap(), alternative);
    assert_eq!(
        selector.resolve_role(ModelRole::Small, None, Some(OWNER)),
        Ok(small)
    );
    selector.set_default(OWNER, None).unwrap();
    assert_eq!(selector.initial_model(OWNER).unwrap(), default);

    // Even when the session service is absent, do not consult legacy SQL.
    let local = TurnAdmissionScope::Launcher;
    assert!(matches!(
        selector.current("s", local),
        Err(ModelSelectionError::Unavailable)
    ));
    assert_eq!(
        selector.select_for_session("s", local, &alternative),
        Err(ModelSelectionError::Unavailable)
    );
    assert_eq!(
        selector.restore_default("s", local),
        Err(ModelSelectionError::Unavailable)
    );
    assert_eq!(
        selector.resolve_role_for_session("s", ModelRole::Small),
        Err(ModelSelectionError::Unavailable)
    );
    assert!(matches!(
        selector.current("s", OWNER),
        Err(ModelSelectionError::SessionNotFound)
    ));
    fiber.dispose().await.unwrap();
    assert_eq!(
        selector.set_default(OWNER, None),
        Err(ModelSelectionError::Unavailable)
    );
}

struct PausedCatalog {
    default: ModelRef,
    entered: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    resume: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

impl ModelSelectionCatalog for PausedCatalog {
    fn deployment_default(&self) -> &ModelRef {
        &self.default
    }

    fn is_available(&self, _: &ModelRef) -> bool {
        true
    }

    fn commit_if_available(
        &self,
        _: &ModelRef,
        commit: ModelSelectionCommit<'_>,
    ) -> Result<(), ModelSelectionError> {
        self.entered
            .lock()
            .unwrap()
            .take()
            .unwrap()
            .send(())
            .unwrap();
        self.resume.lock().unwrap().recv().unwrap();
        commit()
    }
}

#[tokio::test]
async fn write_validating_during_retirement_cannot_overwrite_the_next_generation() {
    let store = Arc::new(Preferences::default());
    let original = model_ref("first", "original");
    let stale = model_ref("first", "old-write");
    let next = model_ref("second", "new-write");

    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let (entered, waiting) = tokio::sync::oneshot::channel();
    let (resume, paused) = std::sync::mpsc::channel();
    let old = context
        .spawn(
            PreparedPlugin::prepare(
                ModelSelectionPlugin,
                SelectionConfig::new(
                    store.clone(),
                    Arc::new(PausedCatalog {
                        default: original,
                        entered: std::sync::Mutex::new(Some(entered)),
                        resume: std::sync::Mutex::new(paused),
                    }),
                ),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    // The paused backend write must outlive Cordis withdrawal so its own commit fence is tested.
    let old_selector = context
        .reflect()
        .get::<ModelSelector>(ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let pending =
        tokio::task::spawn_blocking(move || old_selector.set_default(OWNER, Some(&stale)));
    waiting.await.unwrap();
    old.dispose().await.unwrap();

    let new = context
        .spawn(
            PreparedPlugin::prepare(
                ModelSelectionPlugin,
                SelectionConfig::new(
                    store.clone(),
                    Arc::new(TestCatalog {
                        default: next.clone(),
                        alternatives: Vec::new(),
                        small_models: Vec::new(),
                    }),
                ),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let selector = context.get::<ModelSelector>().unwrap();
    selector
        .call(|selector, _| selector.set_default(OWNER, Some(&next)))
        .unwrap()
        .unwrap();
    resume.send(()).unwrap();
    assert_eq!(
        pending.await.unwrap(),
        Err(ModelSelectionError::Unavailable)
    );
    assert_eq!(
        selector
            .call(|selector, _| selector.default_preference(OWNER))
            .unwrap()
            .unwrap()
            .unwrap(),
        next
    );
    new.dispose().await.unwrap();
}
