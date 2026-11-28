use super::*;

#[tokio::test]
async fn registration_metadata_does_not_keep_a_runtime_alive() {
    let runtime = crate::Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context().with_extension(String::from("tag"));
    let inner = Arc::downgrade(&context.inner);
    let view = WeakContext::new(&context);
    assert_eq!(
        *view.upgrade().unwrap().extension::<String>().unwrap(),
        "tag"
    );
    drop(context);
    drop(runtime);
    assert!(inner.upgrade().is_none());
    assert!(view.upgrade().is_none());
}
