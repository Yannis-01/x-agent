//! 服务和插件测试共用的受理请求。
use core_contracts::{CancellationToken, SessionId};
use session_state_contracts::*;
use std::sync::Arc;

/// 构造一条兼容的客户输入。
pub fn prompt(id: &str) -> EnqueueRequest {
    EnqueueRequest {
        session_id: SessionId::from("sid"),
        id: id.into(),
        principal: "launcher".into(),
        owner: "agent_runtime".into(),
        kind: WorkKind::Prompt,
        source: WorkSource::Client,
        display: Some(WorkDisplay { text: id.into() }),
        payload: WorkPayload::Prompt {
            mode: PromptMode::Steer,
            key: "model".into(),
            data: Arc::new(()),
        },
    }
}

/// 构造手动压缩意图。
pub fn command() -> EnqueueRequest {
    EnqueueRequest {
        owner: "compact".into(),
        kind: WorkKind::Command("compact".into()),
        payload: WorkPayload::Command {
            intent: "digest".into(),
        },
        ..prompt("C")
    }
}

/// 模拟真实调用者对首项的申请。
pub fn claim(head: &str) -> AcquireRequest {
    let mut request = AcquireRequest {
        session_id: SessionId::from("sid"),
        principal: "launcher".into(),
        owner: "agent_runtime".into(),
        target: AcquireTarget::StartPrompt {
            head: head.into(),
            cancel: CancellationToken::new(),
        },
    };
    if head == "C" {
        request.owner = "compact".into();
        request.target = AcquireTarget::Command {
            name: "compact".into(),
            intent: "digest".into(),
        };
    }
    request
}
