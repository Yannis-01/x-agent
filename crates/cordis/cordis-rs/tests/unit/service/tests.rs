use super::*;

struct Counter(u64);
impl Service for Counter {
    const NAME: &'static str = "test.counter";
}

struct ForeignCounter;
impl Service for ForeignCounter {
    const NAME: &'static str = Counter::NAME;
}

struct Sink;
impl Service for Sink {
    const NAME: &'static str = "test.sink";
}

const RUNTIME: u64 = 1;

#[test]
fn explicit_realms_are_exact_and_stay_within_one_runtime() {
    let shared = ServiceView::root(RUNTIME);
    let realm = shared.new_realm::<Counter>(1);
    let private = shared.with_realm::<Counter>(realm).unwrap();
    let also_private = shared.with_realm::<Counter>(realm).unwrap();
    let other = ServiceView::root(RUNTIME + 1);
    let mut store = ServiceStore::default();

    let public = store.candidate(shared.key::<Counter>(), Arc::new(Counter(5)));
    store.validate_batch(std::slice::from_ref(&public)).unwrap();
    store.publish_batch(std::slice::from_ref(&public));

    assert_eq!(
        store.lookup::<Counter>(shared.key::<Counter>()).unwrap().0,
        5
    );
    assert!(matches!(
        store.lookup::<Counter>(also_private.key::<Counter>()),
        Err(ServiceLookupError::Missing { .. })
    ));
    let local = store.candidate(private.key::<Counter>(), Arc::new(Counter(8)));
    store.validate_batch(std::slice::from_ref(&local)).unwrap();
    store.publish_batch(std::slice::from_ref(&local));

    assert_eq!(
        store
            .lookup::<Counter>(also_private.key::<Counter>())
            .unwrap()
            .0,
        8
    );
    assert!(matches!(
        other.with_realm::<Counter>(realm),
        Err(ServiceRealmError::ForeignRuntime)
    ));
    assert!(matches!(
        shared.with_realm::<Sink>(realm),
        Err(ServiceRealmError::WrongService { .. })
    ));
}

#[test]
fn conflicting_batch_cannot_publish_or_bind_a_name_partially() {
    let view = ServiceView::root(RUNTIME);
    let mut store = ServiceStore::default();
    let candidate = [
        store.candidate(view.key::<Sink>(), Arc::new(Sink)),
        store.candidate(view.key::<Counter>(), Arc::new(Counter(1))),
        store.candidate(view.key::<ForeignCounter>(), Arc::new(ForeignCounter)),
    ];

    assert!(matches!(
        store.validate_batch(&candidate),
        Err(ServicePublishError::TypeConflict { .. })
    ));
    assert!(matches!(
        store.lookup::<Sink>(view.key::<Sink>()),
        Err(ServiceLookupError::Missing { .. })
    ));
    let accepted = store.candidate(view.key::<ForeignCounter>(), Arc::new(ForeignCounter));
    store
        .validate_batch(std::slice::from_ref(&accepted))
        .unwrap();
    store.publish_batch(std::slice::from_ref(&accepted));
    store.withdraw(accepted.key, accepted.occurrence).unwrap();
    assert!(matches!(
        store.lookup::<Counter>(view.key::<Counter>()),
        Err(ServiceLookupError::TypeConflict { .. })
    ));
}

#[test]
fn exact_withdrawal_preserves_successor_and_existing_arc_handles() {
    let view = ServiceView::root(RUNTIME);
    let mut store = ServiceStore::default();
    let key = view.key::<Counter>();
    let first = store.candidate(key, Arc::new(Counter(12)));
    store.validate_batch(std::slice::from_ref(&first)).unwrap();
    store.publish_batch(std::slice::from_ref(&first));
    let old = store.lookup::<Counter>(key).unwrap();

    let second = store.candidate(key, Arc::new(Counter(13)));
    assert!(matches!(
        store.validate_batch(std::slice::from_ref(&second)),
        Err(ServicePublishError::Duplicate { .. })
    ));
    store.withdraw(first.key, first.occurrence).unwrap();
    store.validate_batch(std::slice::from_ref(&second)).unwrap();
    store.publish_batch(std::slice::from_ref(&second));

    assert!(store.withdraw(first.key, first.occurrence).is_none());
    assert_eq!(old.0, 12);
    assert_eq!(store.lookup::<Counter>(key).unwrap().0, 13);
}

#[tokio::test]
async fn dependency_notifications_follow_exact_position_and_resolve_latest_identity() {
    let public = ServiceView::root(RUNTIME);
    let private = public
        .with_realm::<Counter>(public.new_realm::<Counter>(1))
        .unwrap();
    let mut store = ServiceStore::default();
    let spec = InjectSpec::none()
        .optional::<Sink>()
        .optional::<Counter>()
        .require::<Counter>();
    let deps = public.bind(&spec);
    let other_deps = private.bind(&InjectSpec::none().require::<Counter>());
    let mut dependent = store.subscribe(&deps);
    let other = store.subscribe(&other_deps);
    let missing = store.resolve(&deps);
    assert_eq!(
        missing
            .iter()
            .filter_map(DependencyTarget::missing_name)
            .collect::<Vec<_>>(),
        [Counter::NAME]
    );

    let public_counter = store.candidate(public.key::<Counter>(), Arc::new(Counter(7)));
    let optional_sink = store.candidate(public.key::<Sink>(), Arc::new(Sink));
    store
        .validate_batch(&[public_counter.clone(), optional_sink.clone()])
        .unwrap();
    store.publish_batch(&[public_counter.clone(), optional_sink.clone()]);
    let notifications = store.notifications([public_counter.key, optional_sink.key]);
    assert_eq!(index::DependencyIndex::listener_count(&notifications), 1);
    assert!(!dependent.receiver.has_changed().unwrap());
    notifications.notify();

    assert!(dependent.changed().await);
    assert!(!other.receiver.has_changed().unwrap());
    let available = store.resolve(&deps);
    assert_ne!(available, missing);
    assert!(
        available
            .iter()
            .all(|target| target.missing_name().is_none())
    );

    store
        .withdraw(optional_sink.key, optional_sink.occurrence)
        .unwrap();
    store.notifications([optional_sink.key]).notify();
    assert!(dependent.changed().await);
    assert_ne!(store.resolve(&deps), available);
    store.unsubscribe(&dependent);
    assert!(
        index::DependencyIndex::listener_count(
            &store.notifications([public_counter.key, optional_sink.key])
        ) == 0
    );
}

#[test]
fn typed_intercepts_follow_insertion_order_and_are_context_local() {
    let shared = ServiceView::root(RUNTIME);
    let derived = shared
        .with_intercept::<Counter>(1u32)
        .with_intercept::<Sink>(2u32)
        .with_intercept::<Counter>(3u32)
        .with_intercept::<Counter>("different config type");

    let entries: Vec<_> = derived
        .intercepts::<Counter, u32>()
        .into_iter()
        .map(|n| *n)
        .collect();
    assert_eq!(entries, [1, 3]);
    assert!(shared.intercepts::<Counter, u32>().is_empty());
}

#[test]
fn matching_dependency_specs_ignore_order_and_merge_optional_into_required() {
    let declared = InjectSpec::none().require::<Counter>().optional::<Sink>();
    let prepared = InjectSpec::none()
        .optional::<Sink>()
        .optional::<Counter>()
        .require::<Counter>();

    assert!(declared.same_requirements(&prepared));
    assert!(
        !declared.same_requirements(&InjectSpec::none().optional::<Counter>().optional::<Sink>())
    );
    assert!(
        !InjectSpec::none()
            .require::<Counter>()
            .optional::<ForeignCounter>()
            .valid()
    );
}
