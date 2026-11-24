//! 使用内存双工流验证生成的客户端和服务端可互操作。

use agent_worker_protocol::worker::{
    CancelRequest, CancelResponse, CapabilitiesRequest, CapabilitiesResponse, HandshakeRequest,
    HandshakeResponse, HealthReport, HealthRequest, InvokeChunk, InvokeRequest, InvokeResponse,
    ShutdownRequest, ShutdownResponse, StateMigrationRequest, StateMigrationResponse,
    worker_client::WorkerClient,
    worker_server::{Worker, WorkerServer},
};
use hyper_util::rt::TokioIo;
use std::{io, time::Duration};
use tokio_stream::{Iter, StreamExt, iter, once, pending};
use tonic::{Request, Response, Status, transport};
use tower::service_fn;

struct TestWorker;

#[tonic::async_trait]
impl Worker for TestWorker {
    type InvokeStreamStream = Iter<std::vec::IntoIter<Result<InvokeChunk, Status>>>;

    async fn handshake(
        &self,
        request: Request<HandshakeRequest>,
    ) -> Result<Response<HandshakeResponse>, Status> {
        let request = request.into_inner();
        Ok(Response::new(HandshakeResponse {
            accepted: true,
            protocol_version: request.protocol_version,
            launch_nonce: request.launch_nonce,
            request_id: request.request_id,
            ..Default::default()
        }))
    }

    async fn invoke_stream(
        &self,
        request: Request<InvokeRequest>,
    ) -> Result<Response<Self::InvokeStreamStream>, Status> {
        let request = request.into_inner();
        Ok(Response::new(iter(vec![
            Ok(InvokeChunk {
                request_id: request.request_id.clone(),
                stream_sequence: 1,
                chunk: request.input,
                ..Default::default()
            }),
            Ok(InvokeChunk {
                request_id: request.request_id,
                stream_sequence: 2,
                terminal_status: "completed".into(),
                ..Default::default()
            }),
        ])))
    }

    async fn capabilities(
        &self,
        _: Request<CapabilitiesRequest>,
    ) -> Result<Response<CapabilitiesResponse>, Status> {
        Err(Status::unimplemented("test fixture"))
    }

    async fn invoke(&self, _: Request<InvokeRequest>) -> Result<Response<InvokeResponse>, Status> {
        Err(Status::unimplemented("test fixture"))
    }

    async fn cancel(&self, _: Request<CancelRequest>) -> Result<Response<CancelResponse>, Status> {
        Err(Status::unimplemented("test fixture"))
    }

    async fn health(&self, _: Request<HealthRequest>) -> Result<Response<HealthReport>, Status> {
        Err(Status::unimplemented("test fixture"))
    }

    async fn migrate_state(
        &self,
        _: Request<StateMigrationRequest>,
    ) -> Result<Response<StateMigrationResponse>, Status> {
        Err(Status::unimplemented("test fixture"))
    }

    async fn restore_state(
        &self,
        _: Request<agent_worker_protocol::worker::StateRestoreRequest>,
    ) -> Result<Response<agent_worker_protocol::worker::StateRestoreResponse>, Status> {
        Err(Status::unimplemented("test fixture"))
    }

    async fn invoke_stateful_text(
        &self,
        _: Request<agent_worker_protocol::worker::StatefulTextRequest>,
    ) -> Result<Response<agent_worker_protocol::worker::StatefulTextResponse>, Status> {
        Err(Status::unimplemented("test fixture"))
    }

    async fn shutdown(
        &self,
        _: Request<ShutdownRequest>,
    ) -> Result<Response<ShutdownResponse>, Status> {
        Err(Status::unimplemented("test fixture"))
    }
}

#[tokio::test]
async fn generated_worker_round_trips_handshake_and_ordered_stream() {
    let (client_io, server_io) = tokio::io::duplex(8 * 1024);
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        transport::Server::builder()
            .add_service(WorkerServer::new(TestWorker))
            .serve_with_incoming_shutdown(
                once(Ok::<_, io::Error>(server_io)).chain(pending()),
                async {
                    let _ = stopped.await;
                },
            )
            .await
            .unwrap();
    });

    let exchanged =
        tokio::time::timeout(Duration::from_secs(5), async move {
            let mut client_io = Some(client_io);
            // Endpoint URI 只提供 gRPC authority，连接由内存双工流返回。
            let channel =
                transport::Endpoint::from_static("http://codeagent.local")
                    .connect_with_connector(service_fn(move |_| {
                        std::future::ready(client_io.take().map(TokioIo::new).ok_or_else(|| {
                            io::Error::other("only one test connection is available")
                        }))
                    }))
                    .await
                    .unwrap();
            let mut client = WorkerClient::new(channel);
            let response = client
                .handshake(HandshakeRequest {
                    request_id: Some("connect-1".into()),
                    launch_nonce: vec![0x00, 0xFF],
                    protocol_version: "codeagent.v1.worker".into(),
                    ..Default::default()
                })
                .await
                .unwrap()
                .into_inner();
            assert!(response.accepted);
            assert_eq!(response.request_id.as_deref(), Some("connect-1"));
            assert_eq!(response.launch_nonce, [0x00, 0xFF]);

            let mut stream = client
                .invoke_stream(InvokeRequest {
                    request_id: "stream-1".into(),
                    input: b"test".to_vec(),
                    ..Default::default()
                })
                .await
                .unwrap()
                .into_inner();
            let chunk = stream.message().await.unwrap().unwrap();
            assert_eq!(chunk.request_id, "stream-1");
            assert_eq!(chunk.stream_sequence, 1);
            assert_eq!(chunk.chunk, b"test");
            let terminal = stream.message().await.unwrap().unwrap();
            assert_eq!(terminal.stream_sequence, 2);
            assert_eq!(terminal.terminal_status, "completed");
            assert!(stream.message().await.unwrap().is_none());
        })
        .await;
    let _ = stop.send(());
    exchanged.expect("Worker gRPC exchange timed out");
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap();
}
