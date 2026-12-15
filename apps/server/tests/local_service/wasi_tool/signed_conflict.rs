//! 签名清单只需一侧声明冲突，启动和切流都应检查联合活动集合。

use super::{
    admin_client::{command, confirm, manage, view},
    *,
};
use std::{io, path::Path};

const UPPER: &str = "fixture.conflict-upper";
const COUNT: &str = "fixture.conflict-count";

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn startup_rejects_one_sided_signed_conflicts_in_both_directions() {
    for (upper_conflicts, count_conflicts) in [(&[COUNT][..], &[][..]), (&[][..], &[UPPER][..])] {
        let temp = tempfile::tempdir().unwrap();
        let trust = trust();
        install(
            temp.path(),
            &trust,
            UPPER,
            "1.0.0",
            "uppercase",
            upper_conflicts,
        );
        install(
            temp.path(),
            &trust,
            COUNT,
            "1.0.0",
            "count_characters",
            count_conflicts,
        );

        // 只安装而未配置另一个包时，冲突声明不能阻止单包启动。
        let single = open(temp.path(), trust.clone(), false).await.unwrap();
        let provider =
            LoopbackModelProvider::new("127.0.0.1:1".parse().unwrap(), "unused", None).unwrap();
        single
            .serve_with_loopback_model(provider, NoTools, None, std::future::ready(()))
            .await
            .unwrap();
        let error = open(temp.path(), trust, true)
            .await
            .err()
            .expect("both signed routes must conflict");
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn upgrade_rechecks_conflicts_at_confirmation_and_uses_the_exact_rollback_target() {
    let temp = tempfile::tempdir().unwrap();
    let trust = trust();
    let original = install(temp.path(), &trust, UPPER, "1.0.0", "uppercase", &[]);
    let replacement = install(temp.path(), &trust, UPPER, "2.0.0", "uppercase", &[COUNT]);
    let count = install(temp.path(), &trust, COUNT, "1.0.0", "count_characters", &[]);
    let service = open(temp.path(), trust, true).await.unwrap();
    let address = service.local_addr().unwrap();
    let provider =
        LoopbackModelProvider::new("127.0.0.1:1".parse().unwrap(), "unused", None).unwrap();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(
        service.serve_with_loopback_model(provider, NoTools, None, async {
            let _ = stopped.await;
        }),
    );

    let initial = view(address, UPPER).await;
    let upgrade = command("conflicting-upgrade", 0, "2.0.0", &replacement);
    let (status, body) = manage(address, UPPER, "upgrade", &upgrade).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(view(address, UPPER).await, initial);
    confirm(
        address,
        COUNT,
        "disable",
        "disable-count",
        0,
        "1.0.0",
        &count,
    )
    .await;
    let mut stale = command("preview-before-conflict", 0, "2.0.0", &replacement);
    let (status, body) = manage(address, UPPER, "upgrade", &stale).await;
    assert_eq!(status, 202, "{body}");
    stale["confirmation_token"] = body["confirmation_token"].clone();
    confirm(
        address,
        COUNT,
        "rollback",
        "restore-before-confirmation",
        1,
        "1.0.0",
        &count,
    )
    .await;
    let (status, body) = manage(address, UPPER, "upgrade", &stale).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(view(address, UPPER).await, initial);
    confirm(
        address,
        COUNT,
        "disable",
        "disable-count-again",
        2,
        "1.0.0",
        &count,
    )
    .await;
    confirm(
        address,
        UPPER,
        "upgrade",
        "upgrade-upper",
        0,
        "2.0.0",
        &replacement,
    )
    .await;
    assert_eq!(
        view(address, UPPER).await["active_package_sha256"],
        replacement
    );
    let restore_count = command("restore-conflicting-count", 3, "1.0.0", &count);
    let (status, body) = manage(address, COUNT, "rollback", &restore_count).await;
    assert_eq!(status, 409, "{body}");
    confirm(
        address,
        UPPER,
        "rollback",
        "restore-upper",
        1,
        "1.0.0",
        &original,
    )
    .await;
    confirm(
        address,
        COUNT,
        "rollback",
        "restore-count",
        3,
        "1.0.0",
        &count,
    )
    .await;

    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
}

fn trust() -> TrustedKeyRing {
    let mut trust = TrustedKeyRing::default();
    let key = SigningKey::from_bytes(&[0x23; 32])
        .verifying_key()
        .to_bytes();
    trust.insert("fixture", key).unwrap();
    trust
}

fn install(
    data: &Path,
    trust: &TrustedKeyRing,
    id: &str,
    version: &str,
    operation: &str,
    conflicts: &[&str],
) -> String {
    let archive = data.join(format!("{id}-{version}.zip"));
    let bytes = signed_capability_fixture_with_program(
        id,
        version,
        "tool",
        &[operation],
        "probe result",
        "allowlisted",
        ("", conflicts),
    );
    std::fs::write(&archive, &bytes).unwrap();
    install_local_plugin(data, &archive, trust).unwrap();
    hex::encode(Sha256::digest(bytes))
}

async fn open(data: &Path, trust: TrustedKeyRing, include_count: bool) -> io::Result<LocalService> {
    LocalService::open_with_runtime(
        data,
        loopback(),
        TOKEN,
        &Profile::default(),
        trust,
        async |service| {
            let mut bindings =
                vec![WasiTextBinding::parse(&format!("uppercase={UPPER}@1.0.0")).unwrap()];
            if include_count {
                bindings.push(
                    WasiTextBinding::parse(&format!("count_characters={COUNT}@1.0.0")).unwrap(),
                );
            }
            service.configure_wasi(&bindings, None).await
        },
        |_| Ok(()),
    )
    .await
}
