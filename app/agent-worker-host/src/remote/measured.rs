//! 只读 Provider 的终态文本和 Protobuf 用量回执共用一元调用传输。

use super::{PeerResult, ReadOnlyRemote, RemoteError, decode_reply, unary_status};
use agent_worker_protocol::worker as wire;
use std::future::Future;
use tokio::time::Instant;

pub struct MeasuredText {
    pub text: String,
    pub usage: wire::Usage,
}

impl ReadOnlyRemote {
    pub async fn invoke_measured(
        &self,
        request: wire::InvokeRequest,
        deadline: Instant,
        cancelled: impl Future<Output = ()>,
    ) -> Result<MeasuredText, RemoteError> {
        let request_id = request.request_id.clone();
        self.invoke_transport(
            request,
            deadline,
            cancelled,
            false,
            |mut client, request| async move {
                match client.invoke(request).await {
                    Ok(reply) => {
                        let mut reply = reply.into_inner();
                        let usage = reply.usage.take();
                        match decode_reply(&request_id, reply) {
                            Ok(text) => match usage {
                                Some(usage) => {
                                    PeerResult::Terminal(Ok(MeasuredText { text, usage }))
                                }
                                None => PeerResult::RejectPeer(RemoteError::InvalidReply),
                            },
                            Err(RemoteError::InvalidReply) => {
                                PeerResult::RejectPeer(RemoteError::InvalidReply)
                            }
                            Err(error) => PeerResult::Terminal(Err(error)),
                        }
                    }
                    Err(status) => unary_status(status),
                }
            },
        )
        .await
    }
}
