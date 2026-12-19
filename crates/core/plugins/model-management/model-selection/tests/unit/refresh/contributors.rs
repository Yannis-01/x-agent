use super::*;

#[tokio::test]
async fn completions_are_correlated_ordered_and_released() {
    let registry = Completions::default();
    let first = request(None, Trigger::ForceRefresh);
    let second = request(None, Trigger::ForceRefresh);
    let done = |req: &CatalogRefreshRequest, phase| ModelCatalogRefreshFinished {
        scope: req.scope.clone(),
        refresh_id: req.refresh_id.clone(),
        provider_id: "source".into(),
        trigger: req.trigger,
        phase,
        outcome: Outcome::Success,
        revision: 1,
    };
    let mut batch = Batch::default();
    for req in [&first, &second] {
        batch
            .tickets
            .push(registry.register(req, "source".into()).unwrap());
    }
    let event = done(&first, Phase::CatalogReady);
    registry.finish(ModelCatalogRefreshFinished {
        provider_id: "other".into(),
        ..event.clone()
    });
    registry.finish(ModelCatalogRefreshFinished {
        scope: Some(core_contracts::ModelRouteScope::new(
            "owner".to_owned(),
            None,
        )),
        ..event.clone()
    });
    registry.finish(ModelCatalogRefreshFinished {
        trigger: Trigger::IdleTimer,
        ..event.clone()
    });
    registry.finish(done(&first, Phase::AuxiliaryReady));
    assert!(matches!(
        batch.tickets[0].catalog.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    registry.finish(event.clone());
    registry.finish(event.clone());
    assert!(matches!(
        batch.tickets[1].catalog.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    registry.finish(done(&second, Phase::CatalogReady));
    batch.catalog().await.unwrap();
    assert!(batch.has_auxiliary());
    assert!(matches!(
        batch.tickets[0].auxiliary.as_mut().unwrap().try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    registry.finish(done(&second, Phase::AuxiliaryReady));
    registry.finish(ModelCatalogRefreshFinished {
        outcome: Outcome::Failed,
        ..done(&first, Phase::AuxiliaryReady)
    });
    assert!(batch.auxiliary().await.is_err());
    drop(batch);
    registry.finish(event);
    assert!(registry.0.lock().unwrap().is_empty());
}

#[test]
fn stale_and_unchanged_revisions_do_not_republish() {
    let (coordinator, _) = super::super::Coordinator::new(None, None, None);
    let change = |revision, hash: &str| {
        coordinator.changed_revision(ModelCatalogUpdated {
            provider_id: "source".into(),
            scope: None,
            revision,
            content_sha256: hash.into(),
        })
    };
    assert!(change(2, "a"));
    assert!(!change(1, "b"));
    assert!(!change(2, "b"));
    assert!(!change(3, "a"));
    assert!(change(4, "b"));
}

#[test]
fn timer_only_schedules_distinct_opted_in_scopes_per_source() {
    use model_access_contracts::services::{CatalogContribution, CatalogContributor};
    #[derive(Default)]
    struct Source(Vec<Scope>, Mutex<Vec<CatalogRefreshRequest>>);
    impl CatalogContributor for Source {
        fn contribute(&self, _: Option<&core_contracts::ModelRouteScope>) -> CatalogContribution {
            Default::default()
        }
        fn refresh_scopes(&self) -> Vec<Scope> {
            self.0.clone()
        }
        fn refresh(&self, req: CatalogRefreshRequest) -> RefreshDisposition {
            self.1.lock().unwrap().push(req);
            RefreshDisposition::Completed
        }
    }
    let scope = Some(core_contracts::ModelRouteScope::new(
        "owner".to_owned(),
        Some("workspace".into()),
    ));
    let active = Arc::new(Source(
        vec![scope.clone(), None, scope.clone()],
        Default::default(),
    ));
    let other = Arc::new(Source(vec![scope.clone()], Default::default()));
    let passive = Arc::new(Source::default());
    schedule_active(&CatalogContributorService(vec![
        active.clone(),
        other.clone(),
        passive.clone(),
    ]));
    let calls = active.1.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].scope, None);
    assert_eq!(calls[1].scope, scope);
    assert!(calls.iter().all(|r| r.trigger == Trigger::IdleTimer));
    let other = other.1.lock().unwrap();
    assert_eq!(other.len(), 1);
    assert_ne!(calls[1].refresh_id, other[0].refresh_id);
    assert!(passive.1.lock().unwrap().is_empty());
}
