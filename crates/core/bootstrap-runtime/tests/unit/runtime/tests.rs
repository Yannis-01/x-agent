use super::{default_workers, resolve, workers_from};

#[test]
fn worker_default_caps_at_two_and_floors_at_one() {
    assert_eq!(default_workers(0), 1);
    assert_eq!(default_workers(1), 1);
    assert_eq!(default_workers(8), 2);
    assert_eq!(default_workers(20), 2);
}

#[test]
fn resolve_falls_back_on_missing_or_invalid_values() {
    assert_eq!(resolve(None, 8, 1, 64), 8);
    assert_eq!(resolve(Some(""), 8, 1, 64), 8);
    assert_eq!(resolve(Some("abc"), 8, 1, 64), 8);
    assert_eq!(resolve(Some("-3"), 8, 1, 64), 8);
}

#[test]
fn resolve_clamps_into_the_supported_range() {
    assert_eq!(resolve(Some("0"), 8, 1, 64), 1);
    assert_eq!(resolve(Some("2"), 8, 1, 64), 2);
    assert_eq!(resolve(Some("999"), 8, 1, 64), 64);
}

#[test]
fn product_variable_overrides_legacy() {
    assert_eq!(workers_from(Some("4"), Some("16"), 20), 4);
}

#[test]
fn product_variable_clamps_to_supported_range() {
    assert_eq!(workers_from(Some("0"), None, 20), 1);
    assert_eq!(workers_from(Some("999"), None, 20), 64);
}

#[test]
fn valid_legacy_value_honored_when_product_unset() {
    assert_eq!(workers_from(None, Some("16"), 20), 16);
    // 高于产品上限的有效旧值按原样沿用，保持升级前语义
    assert_eq!(workers_from(None, Some("128"), 20), 128);
}

#[test]
fn invalid_or_missing_legacy_falls_back_to_default() {
    assert_eq!(workers_from(Some("abc"), Some("-2"), 20), 2);
    assert_eq!(workers_from(None, Some("0"), 20), 2);
    assert_eq!(workers_from(None, Some("abc"), 20), 2);
    assert_eq!(workers_from(None, Some("-2"), 20), 2);
    assert_eq!(workers_from(None, None, 20), 2);
    assert_eq!(workers_from(None, None, 2), 2);
}

#[test]
fn invalid_product_falls_through_to_legacy() {
    assert_eq!(workers_from(Some("abc"), Some("16"), 20), 16);
    assert_eq!(workers_from(Some(""), Some("16"), 20), 16);
}

#[test]
fn launcher_drives_io_tasks_and_blocking_discovery_without_server_workers() {
    super::run_launcher(async {
        assert_eq!(
            tokio::runtime::Handle::current().runtime_flavor(),
            tokio::runtime::RuntimeFlavor::CurrentThread
        );
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            let discovered = tokio::task::spawn_blocking(|| 42).await.unwrap();
            sender.send(discovered).unwrap();
        });
        assert_eq!(receiver.await.unwrap(), 42);
        task.await.unwrap();
        Ok(())
    })
    .unwrap();
}

#[test]
fn runtime_configures_allocator_idempotently_and_runs_blocking_tasks() {
    const MARKER: &str = "runtime-startup-trim-marker";
    super::configure_process_allocator();
    super::configure_process_allocator();
    super::release_startup_memory();
    super::release_startup_memory();
    let value = super::run(async {
        let computed = tokio::task::spawn_blocking(|| 7 * 6)
            .await
            .map_err(std::io::Error::other)?;
        Ok(computed)
    })
    .unwrap();
    assert_eq!(value, 42);
    assert_eq!(MARKER, "runtime-startup-trim-marker");
}
