//! 初始装配必须在合成调用通过后才发布完整的签名插件批次。

use super::*;
use std::path::Path;

#[tokio::test]
async fn a_failing_tool_probe_leaves_no_route_or_composition_reservation() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path();
    let trust = trust();
    install(
        data,
        &trust,
        "probe.bad-tool",
        "tool",
        "uppercase",
        "",
        ("unreachable", &[]),
    );
    install(
        data,
        &trust,
        "probe.a-companion",
        "tool",
        "count_characters",
        "ok",
        ("", &["probe.replacement"]),
    );
    install(
        data,
        &trust,
        "probe.replacement",
        "tool",
        "uppercase",
        "ok",
        ("", &[]),
    );
    let mut service = LocalService::open_with_installed_plugins(
        data,
        loopback(),
        TOKEN,
        &Profile::default(),
        trust,
    )
    .await
    .unwrap();
    let bindings = [
        WasiTextBinding::parse("uppercase=probe.bad-tool@1.0.0").unwrap(),
        WasiTextBinding::parse("count_characters=probe.a-companion@1.0.0").unwrap(),
    ];
    let error = service
        .configure_wasi(&bindings)
        .await
        .expect_err("a trapping component must not pass startup");
    assert!(error.to_string().contains("probe.bad-tool"), "{error}");

    // 若失败批次留下了临时路由或装配位置，此处会被拦截或拒绝配置。
    let replacement = WasiTextBinding::parse("uppercase=probe.replacement@1.0.0").unwrap();
    service.configure_wasi(&[replacement]).await.unwrap();
}

fn trust() -> TrustedKeyRing {
    let mut trust = TrustedKeyRing::default();
    trust
        .insert(
            "fixture",
            SigningKey::from_bytes(&[0x23; 32])
                .verifying_key()
                .to_bytes(),
        )
        .unwrap();
    trust
}

fn install(
    data: &Path,
    trust: &TrustedKeyRing,
    id: &str,
    role: &str,
    name: &str,
    reply: &str,
    program: (&str, &[&str]),
) {
    let bytes = signed_capability_fixture_with_program(
        id,
        "1.0.0",
        role,
        &[name],
        reply,
        "allowlisted",
        program,
    );
    let archive = data.join(format!("{id}.zip"));
    std::fs::write(&archive, bytes).unwrap();
    install_local_plugin(data, &archive, trust).unwrap();
}
