//! 每个只读外部调用携带当前私有状态，Worker 仅返回受约束的宿主写入提议。

use super::{
    FRAME_OVERHEAD, MAX_TEXT_BYTES, PeerResult, ReadOnlyRemote, RemoteError, decode_reply,
    migration::verify_body, unary_status, wire,
};
use std::future::Future;
use tokio::time::Instant;

const MAX_STATEFUL_FRAME: usize = 2 * MAX_TEXT_BYTES + FRAME_OVERHEAD;

pub struct StatefulTextSnapshot<'a> {
    pub activation_revision: u64,
    pub state_revision: u64,
    pub state_digest: &'a str,
    pub json: &'a [u8],
}

pub struct StatefulTextReply {
    pub text: String,
    pub proposal: Option<Vec<u8>>,
}

impl ReadOnlyRemote {
    pub async fn invoke_stateful_text(
        &self,
        request: wire::InvokeRequest,
        snapshot: StatefulTextSnapshot<'_>,
        deadline: Instant,
        cancelled: impl Future<Output = ()>,
    ) -> Result<StatefulTextReply, RemoteError> {
        let target = self
            .migration
            .as_ref()
            .ok_or(RemoteError::PermissionDenied)?;
        if target.restored_revision.get().copied() != Some(snapshot.activation_revision) {
            return Err(RemoteError::PermissionDenied);
        }
        verify_body(snapshot.json, snapshot.state_digest)?;
        let request_id = request.request_id.clone();
        self.invoke_transport(
            request,
            deadline,
            cancelled,
            true,
            |client, request| async move {
                let message = request.map(|call| wire::StatefulTextRequest {
                    call: Some(call),
                    package_digest: target.package_digest.clone(),
                    schema_digest: target.schema_digest.clone(),
                    activation_revision: Some(snapshot.activation_revision),
                    state_revision: Some(snapshot.state_revision),
                    state_digest: snapshot.state_digest.to_owned(),
                    state: snapshot.json.to_vec(),
                });
                let reply = match client
                    .max_encoding_message_size(MAX_STATEFUL_FRAME)
                    .max_decoding_message_size(MAX_STATEFUL_FRAME)
                    .invoke_stateful_text(message)
                    .await
                {
                    Ok(reply) => reply.into_inner(),
                    Err(status) => return unary_status(status),
                };
                if reply.package_digest != target.package_digest
                    || reply.schema_digest != target.schema_digest
                    || reply.activation_revision != Some(snapshot.activation_revision)
                    || reply.state_revision != Some(snapshot.state_revision)
                    || reply.state_digest != snapshot.state_digest
                {
                    return PeerResult::RejectPeer(RemoteError::InvalidReply);
                }
                let proposal = match (reply.state_proposal, reply.proposal_digest) {
                    (None, None) => None,
                    (Some(bytes), Some(digest)) if verify_body(&bytes, &digest).is_ok() => {
                        Some(bytes)
                    }
                    _ => return PeerResult::RejectPeer(RemoteError::InvalidReply),
                };
                let Some(result) = reply.result else {
                    return PeerResult::RejectPeer(RemoteError::InvalidReply);
                };
                if result.usage.is_some() {
                    return PeerResult::RejectPeer(RemoteError::InvalidReply);
                }
                match decode_reply(&request_id, result) {
                    Ok(text) => PeerResult::Terminal(Ok(StatefulTextReply { text, proposal })),
                    Err(error) if proposal.is_none() && error != RemoteError::InvalidReply => {
                        PeerResult::Terminal(Err(error))
                    }
                    Err(_) => PeerResult::RejectPeer(RemoteError::InvalidReply),
                }
            },
        )
        .await
    }
}
