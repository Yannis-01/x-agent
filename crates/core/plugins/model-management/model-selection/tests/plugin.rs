use agent_runtime_contracts::TurnAdmissionScope;
use codeagent_plugin_model_selection::{ModelSelectionPlugin, SelectionConfig};
use codeagent_plugin_session_management::storage::SqliteStore;
use cordis_plugin_sdk::{PreparedPlugin, Runtime, ServiceVisibility, sdk::PropertyContextExt};
use core_contracts::{ModelRef, ModelRole, ModelRouteScope};
use model_access_contracts::{
    ModelSelectionBackend, ModelSelectionCatalog, ModelSelectionCommit, ModelSelectionError,
};
use model_selection_contracts::services::ModelSelector;
use std::sync::Arc;
use tokio::runtime::Handle;

const OWNER: TurnAdmissionScope<'static> = TurnAdmissionScope::Owner("local-user");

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

fn create_session(store: &SqliteStore, session_id: &str, initial_model: &ModelRef) {
    store
        .create_local_session_with_model(session_id, Some(initial_model))
        .unwrap();
}

#[tokio::test]
async fn project_default_is_scoped_and_respects_explicit_choices() {
    let store = SqliteStore::open_in_memory().unwrap();
    let user = model_ref("user", "main");
    let project = model_ref("project", "alternate");
    let scope = ModelRouteScope::new("local-user", Some("workspace-local".into()));
    let config = SelectionConfig::new(
        Arc::new(store.clone()),
        Arc::new(TestCatalog {
            default: user.clone(),
            alternatives: vec![project.clone()],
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
            create_session(&store, "manual", &user);
            assert_eq!(selector.current("manual", OWNER).unwrap().model, user);
            assert_eq!(selector.restore_default("manual", OWNER).unwrap(), project);
            selector.set_default(OWNER, Some(&user)).unwrap();
            assert_eq!(selector.initial_model_for(OWNER, &scope).unwrap(), user);
            assert_eq!(selector.current("manual", OWNER).unwrap().model, project);
        })
        .unwrap();
}

#[tokio::test]
async fn manual_choice_and_personal_default_keep_separate_lifetimes() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("storage.sqlite");
    let store = SqliteStore::open(&database).unwrap();
    // 验证旧版本无选模行的会话也保持部署默认。
    store.create_legacy_local_session("legacy").unwrap();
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
                    Arc::new(store.clone()),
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
    create_session(&store, "before", &selector.initial_model(OWNER).unwrap());
    create_session(&store, "switched", &selector.initial_model(OWNER).unwrap());
    assert_eq!(
        selector.select_for_session(
            "switched",
            TurnAdmissionScope::Owner("different-owner"),
            &alternative,
        ),
        Err(ModelSelectionError::SessionNotFound)
    );
    let model_id_only = ModelRef {
        provider_id: None,
        model_id: alternative.model_id.clone(),
    };
    selector
        .select_for_session("switched", OWNER, &model_id_only)
        .unwrap();
    selector
        .select_for_session("switched", OWNER, &alternative)
        .unwrap();
    context
        .get::<ModelSelector>()
        .unwrap()
        .call(|selector, _| {
            assert_eq!(
                selector.resolve_role_for_session("switched", ModelRole::Small),
                Ok(alternative.clone())
            );
            assert_eq!(
                selector.resolve_role(ModelRole::Small, None, None),
                Ok(small.clone())
            );
            assert_eq!(
                selector.resolve_role_for_session("legacy", ModelRole::Small),
                Ok(small.clone())
            );
            assert_eq!(
                selector.resolve_role_for_session("missing", ModelRole::Small),
                Err(ModelSelectionError::SessionNotFound)
            );
            assert_eq!(
                ModelSelectionBackend::resolve_role(
                    selector,
                    ModelRole::Small,
                    Some("switched"),
                    Some(OWNER),
                ),
                Ok(alternative.clone())
            );
            assert_eq!(
                ModelSelectionBackend::resolve_role(
                    selector,
                    ModelRole::Small,
                    Some("switched"),
                    Some(TurnAdmissionScope::Owner("different-owner")),
                ),
                Err(ModelSelectionError::SessionNotFound)
            );
        })
        .unwrap();
    let switched = store.read_events("switched", 0, 20).unwrap();
    let switches: Vec<_> = switched
        .iter()
        .filter(|event| event.event_type == "ModelSwitched")
        .collect();
    assert_eq!(switches.len(), 1);
    assert_eq!(
        selector.current("switched", OWNER).unwrap().revision,
        Some(2)
    );
    assert_eq!(selector.default_preference(OWNER).unwrap(), None);
    selector.set_default(OWNER, Some(&model_id_only)).unwrap();
    assert_eq!(
        selector
            .default_preference(TurnAdmissionScope::Launcher)
            .unwrap(),
        Some(alternative.clone())
    );
    assert_eq!(selector.current("legacy", OWNER).unwrap().model, default);
    assert_eq!(selector.current("before", OWNER).unwrap().model, default);
    let initial = selector.initial_model(OWNER).unwrap();
    assert_eq!(initial, alternative);
    create_session(&store, "after", &initial);
    create_session(&store, "restored", &default);
    assert_eq!(
        selector.restore_default("restored", OWNER).unwrap(),
        alternative
    );
    selector.set_default(OWNER, None).unwrap();
    assert_eq!(selector.current("after", OWNER).unwrap().model, alternative);
    assert_eq!(selector.initial_model(OWNER).unwrap(), default);
    assert_eq!(
        selector.restore_default("restored", OWNER).unwrap(),
        default
    );
    selector.set_default(OWNER, Some(&alternative)).unwrap();
    fiber.dispose().await.unwrap();
    assert_eq!(
        selector.set_default(OWNER, None),
        Err(ModelSelectionError::Unavailable)
    );

    drop(selector);
    drop(store);
    let reopened = SqliteStore::open(&database).unwrap();
    let fiber = context
        .spawn(
            PreparedPlugin::prepare(
                ModelSelectionPlugin,
                SelectionConfig::new(
                    Arc::new(reopened),
                    Arc::new(TestCatalog {
                        default: default.clone(),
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
        .call(|selector, _| {
            assert_eq!(
                selector.default_preference(OWNER).unwrap(),
                Some(alternative.clone())
            );
            assert_eq!(selector.initial_model(OWNER).unwrap(), default);
            assert_eq!(
                selector.restore_default("before", OWNER),
                Err(ModelSelectionError::ModelUnavailable)
            );
            assert_eq!(
                selector.set_default(OWNER, Some(&alternative)),
                Err(ModelSelectionError::ModelUnavailable)
            );
            assert_eq!(
                selector.current("switched", OWNER).unwrap().model,
                alternative
            );
            assert_eq!(selector.current("before", OWNER).unwrap().model, default);
            assert_eq!(selector.current("after", OWNER).unwrap().model, alternative);
        })
        .unwrap();
    fiber.dispose().await.unwrap();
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
    let store = Arc::new(SqliteStore::open_in_memory().unwrap());
    let original = model_ref("first", "original");
    let stale = model_ref("first", "old-write");
    let next = model_ref("second", "new-write");
    create_session(&store, "session", &original);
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
    let pending = tokio::task::spawn_blocking(move || {
        old_selector.select_for_session("session", OWNER, &stale)
    });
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
        .call(|selector, _| selector.select_for_session("session", OWNER, &next))
        .unwrap()
        .unwrap();
    resume.send(()).unwrap();
    assert_eq!(
        pending.await.unwrap(),
        Err(ModelSelectionError::Unavailable)
    );
    assert_eq!(
        selector
            .call(|selector, _| selector.current("session", OWNER))
            .unwrap()
            .unwrap()
            .model,
        next
    );
    new.dispose().await.unwrap();
}
