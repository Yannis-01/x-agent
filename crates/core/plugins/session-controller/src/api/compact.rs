//! Session Controller 对手动 Compact 命令的参数校验和意图摘要。

use core_wire::requests::session::SessionSummarizeBody;
use sha2::{Digest, Sha256};

/// 只使用稳定的业务参数，省略 `auto` 和显式 `false` 表达同一手动意图。
pub fn compact_intent(body: &SessionSummarizeBody) -> String {
    let fields = (
        &body.provider_id,
        &body.model_id,
        body.auto.unwrap_or(false),
        &body.direction,
        &body.message_id,
        &body.custom_instructions,
    );
    let canonical = serde_json::to_vec(&fields).expect("compact arguments are JSON scalars");
    format!("{:x}", Sha256::digest(canonical))
}

/// 定向压缩要求同时提供方向与消息锚点，避免无效命令长期阻挡后续输入。
pub fn valid_arguments(body: &SessionSummarizeBody) -> bool {
    !body.provider_id.trim().is_empty()
        && !body.model_id.trim().is_empty()
        && body.direction.is_some() == body.message_id.is_some()
        && body
            .message_id
            .as_ref()
            .is_none_or(|id| !id.trim().is_empty())
}
