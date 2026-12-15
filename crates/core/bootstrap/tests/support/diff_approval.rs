//! 仅对当前集成测试的临时服务、指定工具调用回复一次审批。
use super::request;
use serde_json::json;
use std::{net::SocketAddr, time::Duration};

/// 等一条待审批请求并回复「允许一次」；调用自己先完成（不需要审批）时直接返回。
///
/// 真实会话里写文件可能要求用户确认；黑盒测试用 HTTP 审批接口扮演这个用户。审批不是必然发生的
/// （权限模式允许时工具直接执行），所以调用先结束就不必再等。
pub async fn approve_pending<T>(
    address: SocketAddr,
    call_id: &str,
    call: &tokio::task::JoinHandle<T>,
) {
    for _ in 0_u32..200_u32 {
        if call.is_finished() {
            return;
        }
        let (status, pending) = request(address, "GET", "/api/v1/permission", None).await;
        assert_eq!(status, 200, "{pending}");
        let id = pending.as_array().and_then(|requests| {
            requests
                .iter()
                .find(|request| request["callID"].as_str() == Some(call_id))
                .and_then(|request| request["id"].as_str())
                .map(str::to_owned)
        });
        if let Some(id) = id {
            let (status, body) = request(
                address,
                "POST",
                &format!("/api/v1/permission/{id}/reply"),
                Some(json!({ "reply": "once" })),
            )
            .await;
            assert_eq!(status, 200, "approve {call_id}: {body}");
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("no pending approval for {call_id}");
}
