//! 将已约束的只读文本调用转换成 Worker 逻辑协议。

use codeagent_plugin_agent_runtime_v2::v1::agent_loop::{TextToolCall, TextToolOutcome};
use core_contracts::{CallContext, ErrorCategory};
use external_wire::worker::{InvokeRequest, InvokeResponse};
use prost::Message;
use sha2::{Digest, Sha256};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub(crate) fn call_envelope(
    call: &TextToolCall,
    context: &CallContext,
    capability: &str,
) -> Result<InvokeRequest, ErrorCategory> {
    if call.text.len() > 64 * 1024 {
        return Err(ErrorCategory::ResourceExhausted);
    }
    read_only_envelope(
        call.text.as_bytes().to_vec(),
        &call.call_id,
        context,
        capability,
    )
}

pub(crate) fn read_only_envelope(
    input: Vec<u8>,
    call_id: &str,
    context: &CallContext,
    capability: &str,
) -> Result<InvokeRequest, ErrorCategory> {
    let (Some(session), Some(turn), Some(workspace)) =
        (&context.session_id, &context.turn_id, &context.workspace_id)
    else {
        return Err(ErrorCategory::PermissionDenied);
    };
    if context.is_cancelled() {
        return Err(ErrorCategory::Cancelled);
    }
    let remaining = context
        .deadline
        .checked_duration_since(Instant::now())
        .ok_or(ErrorCategory::Timeout)?;
    let deadline = SystemTime::now()
        .checked_add(remaining)
        .and_then(|deadline| deadline.duration_since(UNIX_EPOCH).ok())
        .and_then(|deadline| i64::try_from(deadline.as_millis()).ok())
        .ok_or(ErrorCategory::Timeout)?;
    // 每次调用独立生成标识，保留 Turn 的 trace 用于关联。
    let mut nonce = [0; 32];
    getrandom::fill(&mut nonce).map_err(|_| ErrorCategory::Unavailable)?;
    let request_id = format!("read-only-{}", hex::encode(&nonce[..16]));
    let idempotency_key = context
        .idempotency_key
        .as_ref()
        .map(|key| {
            // 作用域和调用标识均参与摘要，避免把原始幂等键交给插件。
            let mut digest = Sha256::new();
            digest.update(b"codeagent.read-only-tool.v1\0");
            for segment in [
                session.as_str(),
                turn.as_str(),
                capability,
                key.as_str(),
                call_id,
            ] {
                digest.update((segment.len() as u64).to_be_bytes());
                digest.update(segment.as_bytes());
            }
            format!("{:x}", digest.finalize())
        })
        .unwrap_or_else(|| request_id.clone());
    Ok(InvokeRequest {
        request_id,
        trace_id: context.trace_id.to_string(),
        session_id: session.to_string(),
        turn_id: turn.to_string(),
        capability: capability.to_owned(),
        input,
        deadline_unix_ms: deadline,
        cancellation_token: hex::encode(&nonce[16..]),
        idempotency_key,
        subject_id: Some(context.subject_id.to_string()),
        workspace_id: Some(workspace.to_string()),
    })
}

pub(crate) fn parse_result(
    request_id: &str,
    output: &[u8],
) -> Result<TextToolOutcome, ErrorCategory> {
    String::from_utf8(completed_output(request_id, output)?)
        .map(TextToolOutcome::Completed)
        .map_err(|_| ErrorCategory::Unavailable)
}

pub(crate) fn completed_output(request_id: &str, output: &[u8]) -> Result<Vec<u8>, ErrorCategory> {
    let response = InvokeResponse::decode(output).map_err(|_| ErrorCategory::Unavailable)?;
    if response.request_id != request_id
        || response.side_effect_state != "None"
        || response.status != "completed"
        || response.error.is_some()
    {
        return Err(ErrorCategory::Unavailable);
    }
    Ok(response.output)
}
