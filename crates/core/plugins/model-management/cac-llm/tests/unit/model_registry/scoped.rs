use super::*;
use model_access_contracts::services::AdapterRegistration;

fn target(id: &str) -> ModelRef {
    ModelRef {
        provider_id: Some(id.into()),
        ..model()
    }
}

fn registration(id: &str, revision: u8, sends: &Arc<AtomicUsize>) -> AdapterRegistration {
    (
        ModelProviderInfo {
            id: id.into(),
            ..provider()
        },
        adapters(revision, sends),
    )
}

#[tokio::test]
async fn same_scope_leases_update_replace_and_release_independently() {
    let runtime = ModelRegistry::new(target("missing"), vec![], BTreeMap::new());
    let scope = ModelRouteScope::new("owner", Some("project".into()));
    let first = Arc::new(AtomicUsize::new(0));
    let second = Arc::new(AtomicUsize::new(0));
    let a = runtime
        .register_scoped_adapters(&scope, vec![registration("a", 1, &first)], vec![])
        .unwrap();
    let mut prepared_a = runtime.bind_model_for(&scope, &target("a")).unwrap();
    let b = runtime
        .register_scoped_adapters(&scope, vec![registration("b", 2, &second)], vec![])
        .unwrap();
    let mut prepared_b = runtime.bind_model_for(&scope, &target("b")).unwrap();
    assert_eq!(runtime.providers_for(&scope).len(), 2);
    assert_eq!(runtime.default_for(&scope), Some(target("a")));
    assert!(
        runtime
            .providers_for(&ModelRouteScope::new("other", scope.workspace_id.clone()))
            .is_empty()
    );
    let (mut info, mut routes) = registration("b", 2, &second);
    info.models.push("added".into());
    routes.insert("added".into(), routes["model"].clone());
    b.update_catalog(info, routes).unwrap();
    let added = ModelRef {
        model_id: "added".into(),
        ..target("b")
    };
    assert!(runtime.resolve_for(&scope, &added).is_some());
    assert_eq!(
        collect_bound(&mut prepared_a, request(), context())
            .await
            .unwrap()
            .usage,
        USAGE
    );
    let mut stale = runtime.bind_model_for(&scope, &target("a")).unwrap();
    a.replace(vec![registration("a", 3, &first)], vec![])
        .unwrap();
    assert!(matches!(
        stale.dispatch_chunks(request(), context()),
        Err(ErrorCategory::Unavailable)
    ));
    drop(a);
    assert!(runtime.resolve_for(&scope, &target("a")).is_none());
    assert_eq!(runtime.default_for(&scope), Some(target("b")));
    assert!(runtime.resolve_for(&scope, &added).is_some());
    assert_eq!(
        collect_bound(&mut prepared_b, request(), context())
            .await
            .unwrap()
            .usage,
        USAGE
    );
    assert_eq!(
        (
            first.load(Ordering::Relaxed),
            second.load(Ordering::Relaxed)
        ),
        (1, 1)
    );
    drop(b);
    assert!(runtime.providers_for(&scope).is_empty());
    assert!(runtime.registry.read().unwrap().scoped.is_empty());
}

#[test]
fn conflicts_are_atomic_and_unlisted_providers_still_have_an_owner() {
    let runtime = ModelRegistry::new(model(), vec![], BTreeMap::new());
    let scope = ModelRouteScope::new("owner", None);
    let sends = Arc::new(AtomicUsize::new(0));
    let reg = |id| registration(id, 1, &sends);
    let a = runtime
        .register_scoped_adapters(&scope, vec![reg("a")], vec![])
        .unwrap();
    let b = runtime
        .register_scoped_adapters_with_visibility(&scope, vec![reg("b")], vec![], &["b".into()])
        .unwrap();
    let mut prepared = runtime.bind_model_for(&scope, &target("a")).unwrap();
    assert!(matches!(
        runtime.register_scoped_adapters(&scope, vec![reg("c"), reg("b")], vec![]),
        Err(ErrorCategory::Conflict)
    ));
    assert_eq!(
        a.replace(vec![reg("c"), reg("b")], vec![]),
        Err(ErrorCategory::Conflict)
    );
    let (info, routes) = reg("b");
    assert_eq!(a.update_catalog(info, routes), Err(ErrorCategory::Conflict));
    assert_eq!(runtime.providers_for(&scope), vec![reg("a").0]);
    assert!(runtime.resolve_for(&scope, &target("c")).is_none());
    assert!(runtime.resolve_for(&scope, &target("b")).is_some());
    assert!(prepared.dispatch_chunks(request(), context()).is_ok());
    // One source relinquishes the ID but keeps a lower-layer mask. Its late
    // discovery result must not update the new owner's registration.
    b.replace(vec![], vec!["b".into()]).unwrap();
    a.replace(vec![reg("b")], vec![]).unwrap();
    let (mut late, routes) = reg("b");
    late.name = "Stale".into();
    assert_eq!(b.update_catalog(late, routes), Err(ErrorCategory::Conflict));
    assert_eq!(runtime.providers_for(&scope), vec![reg("b").0]);
    drop(b);
    assert!(runtime.bind_model_for(&scope, &target("b")).is_ok());
}

#[test]
fn masks_only_hide_lower_layers_regardless_of_registration_order() {
    for mask_first in [false, true] {
        let runtime = ModelRegistry::new(model(), vec![], BTreeMap::new());
        let user = ModelRouteScope::new("owner", None);
        let project = ModelRouteScope::new("owner", Some("project".into()));
        let sends = Arc::new(AtomicUsize::new(0));
        let _global = runtime
            .register_adapter(provider(), adapters(1, &sends))
            .unwrap();
        let _user = runtime
            .register_scoped_adapters(&user, vec![(provider(), adapters(2, &sends))], vec![])
            .unwrap();
        let mask = || {
            runtime
                .register_scoped_adapters(&project, vec![], vec![provider().id])
                .unwrap()
        };
        let publish = || {
            runtime
                .register_scoped_adapters(&project, vec![(provider(), adapters(3, &sends))], vec![])
                .unwrap()
        };
        let (mask, source) = if mask_first {
            (mask(), publish())
        } else {
            let source = publish();
            (mask(), source)
        };
        let identity = |scope| {
            runtime
                .resolve_for(scope, &model())
                .unwrap()
                .approval_provider_identity()
                .unwrap()
                .config_digest
        };
        assert_ne!(identity(&project), identity(&user));
        assert_eq!(runtime.providers_for(&project), vec![provider()]);
        assert_eq!(runtime.default_for(&project), Some(model()));
        drop(source);
        assert!(runtime.providers_for(&project).is_empty());
        assert!(runtime.bind_model_for(&project, &model()).is_err());
        assert!(runtime.default_for(&project).is_none());
        drop(mask);
        assert_eq!(identity(&project), identity(&user));
        assert_eq!(runtime.providers_for(&project), vec![provider()]);
    }
}

#[test]
fn retiring_runtime_invalidates_every_scoped_owner() {
    let runtime = ModelRegistry::new(model(), vec![], BTreeMap::new());
    let scope = ModelRouteScope::new("owner", Some("project".into()));
    let sends = Arc::new(AtomicUsize::new(0));
    let mut bindings = ["a", "b"].map(|id| {
        let handle = runtime
            .register_scoped_adapters(&scope, vec![registration(id, 1, &sends)], vec![])
            .unwrap();
        let route = runtime.bind_model_for(&scope, &target(id)).unwrap();
        (handle, route)
    });
    runtime.retire();
    for (handle, route) in &mut bindings {
        assert!(matches!(
            route.dispatch_chunks(request(), context()),
            Err(ErrorCategory::Unavailable)
        ));
        assert_eq!(
            handle.replace(vec![], vec![]),
            Err(ErrorCategory::Unavailable)
        );
    }
}
