//! 在隔离容器中启动模型夹具，验证真实服务的网络、流式协议和持久恢复边界。

use super::*;
use testcontainers::{
    GenericBuildableImage, ImageExt,
    core::{BuildImageOptions, IntoContainerPort, WaitFor},
    runners::{AsyncBuilder, AsyncRunner},
};

const MODEL_PORT: u16 = 8080;
const RESPONSE_TEXT: &str = "container fixture output";

#[tokio::test]
#[ignore = "需要 Docker 与已编译的 Linux 静态模型夹具"]
async fn containerized_provider_preserves_completed_output_and_drops_interrupted_output() {
    let context = std::env::var_os("CODEAGENT_MODEL_CONTAINER_CONTEXT")
        .expect("set CODEAGENT_MODEL_CONTAINER_CONTEXT to the prepared fixture build context");
    let context = std::fs::canonicalize(context).unwrap();
    let image = GenericBuildableImage::new("codeagent/model-stream-fixture", "local")
        .with_file(context, ".")
        .build_image_with(BuildImageOptions::new())
        .await
        .unwrap()
        .with_exposed_port(MODEL_PORT.tcp())
        .with_wait_for(WaitFor::message_on_stdout("model fixture listening"));

    for (mode, terminal, expected) in [
        ("complete", "TurnCompleted", Some(RESPONSE_TEXT)),
        ("interrupted", "TurnFailed", None),
    ] {
        let model = image
            .clone()
            .with_cmd([mode])
            .with_mapped_port(0, MODEL_PORT.tcp())
            .with_host_config_modifier(|host| {
                // 由 Docker 原子分配回环端口，避免预占空闲端口造成竞争。
                let bindings = host.port_bindings.as_mut().unwrap();
                let binding = bindings.get_mut("8080/tcp").unwrap().as_mut().unwrap();
                binding[0].host_ip = Some("127.0.0.1".into());
                binding[0].host_port = Some(String::new());
            })
            .start()
            .await
            .unwrap();
        let port = model.get_host_port_ipv4(MODEL_PORT).await.unwrap();
        assert_ne!(port, 0);
        check_provider(SocketAddr::from(([127, 0, 0, 1], port)), terminal, expected).await;
        model.rm().await.unwrap();
    }
}

async fn check_provider(model: SocketAddr, terminal: &str, expected: Option<&str>) {
    let data = tempfile::tempdir().unwrap();
    let service = start_service(data.path(), model).await;
    let addr = service.addr;
    let job = service.serve();
    create_session(addr, SESSION).await;
    let mut events = Sse::open(addr, SESSION, LAUNCHER, None).await;
    let turn = submit(addr).await;
    let finished = timeout(DEADLINE, async {
        loop {
            let event = events.next_for_session().await;
            if matches!(event.event_type(), Some("TurnCompleted" | "TurnFailed")) {
                break event;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(finished.event_type(), Some(terminal));
    assert_eq!(finished.turn_id(), Some(turn.as_str()));
    let replay = history(addr, SESSION, LAUNCHER).await;
    let fact = replay
        .iter()
        .find(|event| event["turn_id"] == turn && event["event_type"] == terminal)
        .unwrap();
    finished.assert_fact(fact);
    assert!(replay.iter().all(|event| event["event_type"] != "Token"));
    assert_eq!(assistant_text(data.path(), &turn).as_deref(), expected);
    drop(events);
    job.stop().await;
}
