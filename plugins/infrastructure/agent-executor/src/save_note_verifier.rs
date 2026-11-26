//! 固定形态的 Worker 确认。审批、写入与持久对账由受信任宿主负责。

use agent_worker_host_contracts::remote::{ReadOnlyRemote, RemoteError};
use agent_worker_protocol::worker::InvokeRequest;
use tokio::time::Instant;

pub const SAVE_NOTE_CAPABILITY: &str = "executor.save_note";

#[derive(Clone)]
pub struct SaveNoteVerifier {
    remote: ReadOnlyRemote,
}

impl SaveNoteVerifier {
    pub fn new(remote: impl Into<ReadOnlyRemote>) -> Self {
        Self {
            remote: remote.into(),
        }
    }

    /// 应用层先校验作用域、策略和审批，并提交调用意图，再发送批准正文的摘要。
    /// Worker 确认不构成持久回执。真正的写入及其证据只能由应用层提交。
    pub async fn verify(
        &self,
        mut request: InvokeRequest,
        note_sha256: &str,
        deadline: Instant,
        cancelled: impl Future<Output = ()> + Send,
    ) -> Result<(), RemoteError> {
        if request.capability != SAVE_NOTE_CAPABILITY {
            return Err(RemoteError::PermissionDenied);
        }
        if !request.input.is_empty()
            || note_sha256.len() != 64
            || !note_sha256
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(RemoteError::InvalidReply);
        }
        if request
            .subject_id
            .as_deref()
            .is_none_or(|subject| subject.trim().is_empty())
            || request
                .workspace_id
                .as_deref()
                .is_none_or(|workspace| workspace.trim().is_empty())
        {
            return Err(RemoteError::PermissionDenied);
        }
        // 既有传输核对响应身份、截止时间、取消与无副作用声明。
        request.input = note_sha256.as_bytes().to_vec();
        let output = self.remote.invoke(request, deadline, cancelled).await?;
        if output != note_sha256 {
            return Err(RemoteError::InvalidReply);
        }
        Ok(())
    }
}
