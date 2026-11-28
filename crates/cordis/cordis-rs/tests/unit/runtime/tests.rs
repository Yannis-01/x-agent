use super::*;

#[tokio::test]
async fn builtin_logger_and_cached_service_do_not_form_a_runtime_reference_cycle() {
    let runtime = Runtime::new(Handle::current());
    let weak = Arc::downgrade(&runtime.inner);
    let logger = runtime
        .context()
        .lookup_service::<crate::LoggerService>()
        .unwrap();
    drop(runtime);
    assert!(
        weak.upgrade().is_none(),
        "a builtin service must not retain its owning Runtime"
    );
    logger
        .named("retained")
        .info("standalone state remains usable");
    assert_eq!(logger.buffer().len(), 1);
}
