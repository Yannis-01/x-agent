//! 验证维护门禁与重入限制先于组件检查。

use super::*;

#[tokio::test]
async fn manual_health_rejects_overlap_without_starting_a_second_probe() {
    let (data, context) = local_context().await;
    let permit = context.permits.clone().try_acquire_owned().unwrap();
    let response = check(Extension(context.clone()), None, WriteJson(Command {})).await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    drop(permit);

    let response = check(Extension(context), None, WriteJson(Command {})).await;
    assert_eq!(response.status(), StatusCode::OK);
    drop(data);
}

#[tokio::test]
async fn manual_health_rejects_maintenance_before_acquiring_the_permit() {
    let (_data, mut context) = local_context().await;
    context.maintenance = true;
    let _permit = context.permits.clone().try_acquire_owned().unwrap();
    let response = check(Extension(context), None, WriteJson(Command {})).await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
}

async fn local_context() -> (tempfile::TempDir, Context) {
    let data = tempfile::tempdir().unwrap();
    let service = LocalService::open(
        data.path(),
        ([127, 0, 0, 1], 0).into(),
        "manual-health-test-fixture",
    )
    .await
    .unwrap();
    let context = Context::for_service(&service, PluginAdminRegistry::default(), None);
    (data, context)
}
