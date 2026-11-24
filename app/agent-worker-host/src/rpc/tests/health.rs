//! 通过实际 RPC 校验 Worker 健康指标和熔断接纳规则。

use super::*;

#[tonic::async_trait]
impl ReadOnlyWorker for HealthFixture {
    async fn invoke(&self, _: &str, input: Vec<u8>) -> Result<Vec<u8>, WorkerReadError> {
        if input == b"wait" {
            std::future::pending::<()>().await;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        if input == b"fail" {
            return Err(WorkerReadError);
        }
        Ok(input)
    }
}

#[tokio::test]
async fn timed_out_probe_frees_the_lease_and_allows_later_recovery() {
    let (client_io, server_io) = tokio::io::duplex(16 * 1024);
    let cooldown = Duration::from_millis(25);
    let host = LocalWorkerHost::with_health_policy(
        expected(),
        HealthFixture,
        |_| {},
        WorkerHealthPolicy {
            cooldown,
            ..WorkerHealthPolicy::default()
        },
    )
    .unwrap();
    let task =
        tokio::spawn(host.serve(LocalWorkerIo::in_process(server_io), std::future::pending()));
    let mut client = connect(client_io).await;
    client.handshake(handshake()).await.unwrap();
    let initial = client
        .invoke(invocation("fail", b"fail"))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(initial.status, "failed");
    tokio::time::sleep(cooldown).await;

    let mut request = invocation("probe-1", b"wait");
    request.deadline_unix_ms = unix_ms() + 100;
    let timed_out = client.invoke(request).await.unwrap().into_inner();
    assert_eq!(timed_out.status, "timed_out");
    let health_request = wire::HealthRequest {
        request_id: "health".into(),
    };
    let report = client
        .health(health_request.clone())
        .await
        .unwrap()
        .into_inner();
    assert_eq!(report.status, "unhealthy");
    assert_eq!(report.resource_usage.unwrap().active_calls, 0);
    assert_eq!(report.error_rate, 1.0);
    tokio::time::sleep(cooldown).await;

    for id in ["probe-2", "recovery-1", "recovery-2"] {
        let response = client
            .invoke(invocation(id, b"pass"))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(response.status, "completed");
    }
    let report = client.health(health_request).await.unwrap().into_inner();
    assert_eq!(report.status, "healthy");
    assert_eq!(report.error_rate, 0.4);
    drop(client);
    task.await.unwrap().unwrap();
}

pub(super) struct HealthFixture;

#[tokio::test]
async fn rpc_reports_worker_errors_and_latency_and_rejects_new_calls_during_cooldown() {
    let (client_io, server_io) = tokio::io::duplex(16 * 1024);
    let host = LocalWorkerHost::new(expected(), HealthFixture, |_| {}).unwrap();
    let task =
        tokio::spawn(host.serve(LocalWorkerIo::in_process(server_io), std::future::pending()));
    let mut client = connect(client_io).await;
    client.handshake(handshake()).await.unwrap();

    for (id, input, status) in [("ok", b"pass", "completed"), ("error", b"fail", "failed")] {
        let response = client
            .invoke(invocation(id, input))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(response.status, status);
    }
    let report = client
        .health(wire::HealthRequest {
            request_id: "health".into(),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(report.status, "unhealthy");
    assert_eq!(report.error_rate, 0.5);
    assert!(report.p95_latency_ms >= 10.0);
    assert_eq!(
        client
            .invoke(invocation("blocked", b"pass"))
            .await
            .unwrap_err()
            .code(),
        Code::Unavailable
    );
    drop(client);
    task.await.unwrap().unwrap();
}
