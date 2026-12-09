//! 使用真实回环监听验证两种传输返回相同的队列容量。

use super::{RunningService, command, http_submit, submit};
use codeagent_plugin_configuration_and_feature_flags::ProfileExt as _;

#[tokio::test]
async fn both_transports_report_the_effective_capacity_when_admission_is_full() {
    let profile = codeagent_plugin_configuration_and_feature_flags::Profile::from_yaml(
        "test",
        "session:\n  queue_limit: 1\n",
    )
    .unwrap();
    let service = RunningService::start_with_profile(false, &profile).await;
    let mut socket = service.connect("alpha").await;
    let accepted = command(&mut socket, &submit("alpha", "first")).await;
    assert_eq!(accepted["type"], "turn_accepted");

    // 同一被拒绝请求没有持久回执，两个入口应各自得出同一个容量判断。
    let frame = command(&mut socket, &submit("alpha", "full")).await;
    let (response, problem) = http_submit(service.addr, "alpha", "full").await;
    assert!(response.starts_with(b"HTTP/1.1 429"));
    assert_eq!(frame["type"], "error");
    assert_eq!(frame["request_id"], "full");
    assert_eq!(frame["payload"], problem);
    assert_eq!(problem["code"], "queue_full");
    assert_eq!(problem["details"]["queue_capacity"], "1");
    assert_eq!(problem["retryable"], true);

    drop(socket);
    service.shutdown().await;
}
