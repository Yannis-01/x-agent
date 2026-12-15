//! 验证在线选版不能绕过同一精确 WASI 包已有的断路器。

use super::*;
use crate::wasi_tool::admin_client::{command, manage};
use codeagent_plugin_configuration_and_feature_flags::ProfileExt as _;

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn rollback_cannot_publish_a_wasi_candidate_during_cooldown() {
    let fixture = Fixture::start(30).await;
    submit_and_wait(fixture.address, &fixture.store, "trip", "Failed").await;
    assert_eq!(
        view(fixture.address, PLUGIN).await["wasi_health"]["state"],
        "unavailable"
    );
    confirm(
        fixture.address,
        PLUGIN,
        "upgrade",
        "upgrade",
        0,
        "2.0.0",
        &fixture.pins[1],
    )
    .await;
    let mut rollback = command("rollback-too-early", 1, "1.0.0", &fixture.pins[0]);
    let (status, preview) = manage(fixture.address, PLUGIN, "rollback", &rollback).await;
    assert_eq!(status, 202, "{preview}");
    rollback["confirmation_token"] = preview["confirmation_token"].clone();
    let (status, reply) = manage(fixture.address, PLUGIN, "rollback", &rollback).await;
    assert_eq!(status, 503, "{reply}");
    let still_current = view(fixture.address, PLUGIN).await;
    assert_eq!(still_current["revision"], 1);
    assert_eq!(still_current["active_package_sha256"], fixture.pins[1]);
    assert_eq!(still_current["wasi_health"]["state"], "ready");
    fixture.stop().await;
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn a_cooled_wasi_candidate_can_recover_without_an_active_or_retired_route() {
    let fixture = Fixture::start(1).await;
    submit_and_wait(fixture.address, &fixture.store, "trip", "Failed").await;
    confirm(
        fixture.address,
        PLUGIN,
        "disable",
        "disable",
        0,
        "1.0.0",
        &fixture.pins[0],
    )
    .await;
    assert_eq!(
        view(fixture.address, PLUGIN).await["wasi_health"]["state"],
        "not_selected"
    );
    // 停用会丢弃热历史，后台探测不会再次找到该包。
    tokio::time::sleep(Duration::from_secs(2)).await;
    confirm(
        fixture.address,
        PLUGIN,
        "rollback",
        "resume-cooled",
        1,
        "1.0.0",
        &fixture.pins[0],
    )
    .await;
    let restored = view(fixture.address, PLUGIN).await;
    assert_eq!(restored["active_package_sha256"], fixture.pins[0]);
    assert_eq!(restored["wasi_health"]["state"], "ready");
    submit_and_wait(fixture.address, &fixture.store, "after", "Completed").await;
    fixture.stop().await;
}

pub(super) struct Fixture {
    pub(super) address: SocketAddr,
    pub(super) pins: [String; 2],
    pub(super) store: SqliteStore,
    stop: oneshot::Sender<()>,
    service: tokio::task::JoinHandle<std::io::Result<()>>,
    model: tokio::task::JoinHandle<()>,
    _data: tempfile::TempDir,
}

impl Fixture {
    pub(super) async fn start(cooldown_seconds: u64) -> Self {
        let data = tempfile::tempdir().unwrap();
        let mut trust = TrustedKeyRing::default();
        trust
            .insert(
                "fixture",
                SigningKey::from_bytes(&[0x23; 32])
                    .verifying_key()
                    .to_bytes(),
            )
            .unwrap();
        let pins = [
            (
                "1.0.0",
                "local.get 1 i32.const 1024 i32.gt_u if unreachable end",
            ),
            ("2.0.0", ""),
        ]
        .map(|(version, program)| {
            let path = data.path().join(format!("circuit-{version}.zip"));
            std::fs::write(
                &path,
                signed_capability_fixture_with_program(
                    PLUGIN,
                    version,
                    "tool",
                    &["uppercase", "count_characters"],
                    "fixture response",
                    "allowlisted",
                    (program, &[]),
                ),
            )
            .unwrap();
            install_local_plugin(data.path(), &path, &trust)
                .unwrap()
                .receipt
                .package_sha256
        });
        let profile = Profile::from_yaml(
            "fixture",
            &format!("runtime:\n  plugin_health:\n    cooldown_seconds: {cooldown_seconds}\n"),
        )
        .unwrap();
        let mut service = LocalService::open_with_installed_plugins(
            data.path(),
            loopback(),
            TOKEN,
            &profile,
            trust,
        )
        .await
        .unwrap();
        let bindings = ["uppercase", "count_characters"]
            .map(|op| WasiTextBinding::parse(&format!("{op}={PLUGIN}@1.0.0")).unwrap());
        service.configure_wasi(&bindings, None).await.unwrap();
        let listener = tokio::net::TcpListener::bind(loopback()).await.unwrap();
        let provider =
            LoopbackModelProvider::new(listener.local_addr().unwrap(), "wasi-circuit", None)
                .unwrap()
                .with_text_tools(vec![
                    TextOperation::Uppercase,
                    TextOperation::CountCharacters,
                ]);
        let router = Router::new().route("/v1/chat/completions", post(model_reply));
        let model = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let address = service.local_addr().unwrap();
        let gateway = service.artifact_gateway();
        let (stop, stopped) = oneshot::channel();
        let service =
            tokio::spawn(
                service.serve_with_loopback_model(provider, gateway, None, async {
                    let _ = stopped.await;
                }),
            );
        let store = SqliteStore::open(data.path().join("db/codeagent.sqlite")).unwrap();
        Self {
            address,
            pins,
            store,
            stop,
            service,
            model,
            _data: data,
        }
    }

    pub(super) async fn stop(self) {
        self.stop.send(()).unwrap();
        self.service.await.unwrap().unwrap();
        self.model.abort();
    }
}
