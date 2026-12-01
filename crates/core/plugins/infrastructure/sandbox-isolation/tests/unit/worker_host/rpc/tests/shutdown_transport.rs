//! 本机 Worker 传输排空及对端未结束请求体的回归用例。

use super::*;
use std::task::Poll;
use tonic::{
    Request, Status,
    client::Grpc,
    codec::{Codec, DecodeBuf, Decoder, EncodeBuf, Encoder},
};

#[tokio::test]
async fn authenticated_peer_with_unfinished_body_cannot_block_host_shutdown() {
    let host =
        LocalWorkerHost::new(expected(), Arc::new(ReadOnlyFixture::default()), |_| {}).unwrap();
    let (client_io, server_io) = tokio::io::duplex(16 * 1024);
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(host.serve(LocalWorkerIo::in_process(server_io), async {
        let _ = stopped.await;
    }));
    let channel = connect_channel(client_io).await;
    let mut client = WorkerClient::new(channel.clone());
    assert!(
        client
            .handshake(handshake())
            .await
            .unwrap()
            .into_inner()
            .accepted
    );

    let (polled, body_started) = oneshot::channel();
    let incomplete = tokio::spawn(async move {
        let mut polled = Some(polled);
        let mut raw = Grpc::new(channel);
        raw.ready().await.unwrap();
        // 使用同一条已握手连接发出 Invoke 的请求头。请求体一直等待完整消息。
        let body = futures_util::stream::poll_fn(move |_| {
            if let Some(polled) = polled.take() {
                let _ = polled.send(());
            }
            Poll::<Option<()>>::Pending
        });
        raw.streaming(
            Request::new(body),
            "/codeagent.v1.worker.Worker/Invoke".parse().unwrap(),
            PendingBodyCodec,
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(2), body_started)
        .await
        .unwrap()
        .unwrap();
    client
        .health(wire::HealthRequest {
            request_id: "body-still-live".into(),
        })
        .await
        .unwrap();
    assert!(!incomplete.is_finished());

    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(2), server)
        .await
        .expect("对端未发送完整请求体，宿主仍须完成停机")
        .unwrap()
        .unwrap();
    assert!(incomplete.await.unwrap().is_err());
}

// 回归只需要保留未结束的 HTTP/2 body，无需编码测试消息。
#[derive(Clone, Copy)]
struct PendingBodyCodec;

impl Codec for PendingBodyCodec {
    type Encode = ();
    type Decode = ();
    type Encoder = Self;
    type Decoder = Self;

    fn encoder(&mut self) -> Self::Encoder {
        *self
    }
    fn decoder(&mut self) -> Self::Decoder {
        *self
    }
}

impl Encoder for PendingBodyCodec {
    type Item = ();
    type Error = Status;

    fn encode(&mut self, (): (), _: &mut EncodeBuf<'_>) -> Result<(), Status> {
        unreachable!("测试流不产生完整消息")
    }
}

impl Decoder for PendingBodyCodec {
    type Item = ();
    type Error = Status;

    fn decode(&mut self, _: &mut DecodeBuf<'_>) -> Result<Option<()>, Status> {
        unreachable!("不完整请求不产生成功响应")
    }
}
