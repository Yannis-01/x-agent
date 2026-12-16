use super::*;
use codeagent_plugin_configuration_and_feature_flags::Profile;
use codeagent_plugin_extension_management::TrustedKeyRing;
use core_bootstrap_runtime::{ReasonCode, StatusFile};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
};

#[tokio::test]
async fn revoked_managed_binding_skips_republication_without_blocking_other_credentials() {
    let directory = tempfile::tempdir().unwrap();
    let service = LocalService::open(directory.path(), "127.0.0.1:0".parse().unwrap(), "launcher")
        .await
        .unwrap();
    let original = LauncherCredentials::from_service(&service)
        .unwrap()
        .unwrap();
    assert!(
        service
            .device_credentials()
            .unwrap()
            .revoke_device(&original.device_id)
            .unwrap()
    );
    // 原签发器仍持有设备凭据和实例锁，重启时仅使用已经持久化的撤销记录。
    drop(original);
    let address = service.local_addr().unwrap();
    service.serve_until(async {}).await.unwrap();
    let restarted = LocalService::open(directory.path(), address, "launcher")
        .await
        .unwrap();
    assert!(
        LauncherCredentials::from_service(&restarted)
            .unwrap()
            .is_none()
    );
    assert!(
        LauncherCredentials::browser_bootstrap(&restarted)
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn profile_operator_publishes_only_its_own_managed_scope() {
    let directory = tempfile::tempdir().unwrap();
    let service = LocalService::open(directory.path(), "127.0.0.1:0".parse().unwrap(), "launcher")
        .await
        .unwrap();
    let operator = LauncherCredentials::profile_operator(&service)
        .unwrap()
        .unwrap();
    let credentials = service.device_credentials().unwrap();
    let address = service.local_addr().unwrap();
    operator
        .issue(|target, token, expires| {
            assert_eq!(target, address);
            assert!(expires > 0);
            let principal = credentials
                .authenticate(token, TokenScope::ProfileManage)
                .unwrap()
                .unwrap();
            assert_eq!(principal.scopes, [TokenScope::ProfileManage]);
            for scope in [
                TokenScope::Read,
                TokenScope::Write,
                TokenScope::Approve,
                TokenScope::PluginManage,
                TokenScope::Bootstrap,
            ] {
                assert!(credentials.authenticate(token, scope).unwrap().is_none());
            }
            Ok(())
        })
        .unwrap();
}

#[tokio::test]
async fn managed_bootstrap_has_only_the_delegation_permissions_in_its_own_device_slot() {
    let directory = tempfile::tempdir().unwrap();
    let service = LocalService::open(directory.path(), "127.0.0.1:0".parse().unwrap(), "launcher")
        .await
        .unwrap();
    let issuer = LauncherCredentials::browser_bootstrap(&service)
        .unwrap()
        .unwrap();
    let ordinary = LauncherCredentials::from_service(&service)
        .unwrap()
        .unwrap();
    let credentials = service.device_credentials().unwrap();
    issuer
        .issue(|address, secret, _| {
            assert_eq!(address, service.local_addr().unwrap());
            let principal = credentials
                .authenticate(secret, TokenScope::Bootstrap)
                .unwrap()
                .unwrap();
            assert_eq!(
                principal.scopes,
                [TokenScope::Read, TokenScope::Write, TokenScope::Bootstrap]
            );
            assert_ne!(principal.device_id, ordinary.device_id);
            assert!(
                credentials
                    .authenticate(secret, TokenScope::Approve)
                    .unwrap()
                    .is_none()
            );
            assert!(
                credentials
                    .authenticate(secret, TokenScope::PluginManage)
                    .unwrap()
                    .is_none()
            );
            Ok(())
        })
        .unwrap();
}

#[tokio::test]
async fn plugin_operator_cannot_use_approval_or_ordinary_device_permissions() {
    let directory = tempfile::tempdir().unwrap();
    let service = LocalService::open(directory.path(), "127.0.0.1:0".parse().unwrap(), "launcher")
        .await
        .unwrap();
    let operator = LauncherCredentials::plugin_operator(&service)
        .unwrap()
        .unwrap();
    let credentials = service.device_credentials().unwrap();
    operator
        .issue(|_, token, _| {
            let principal = credentials
                .authenticate(token, TokenScope::PluginManage)
                .unwrap()
                .unwrap();
            assert_eq!(principal.scopes, [TokenScope::PluginManage]);
            for scope in [
                TokenScope::Read,
                TokenScope::Write,
                TokenScope::Approve,
                TokenScope::Bootstrap,
            ] {
                assert!(credentials.authenticate(token, scope).unwrap().is_none());
                assert!(
                    credentials
                        .issue_token(
                            &principal.device_id,
                            &[scope, TokenScope::PluginManage],
                            MAX_TOKEN_TTL
                        )
                        .is_err()
                );
            }
            Ok(())
        })
        .unwrap();
}

#[tokio::test]
async fn operator_publisher_never_creates_an_ordinary_or_launcher_credential() {
    let directory = tempfile::tempdir().unwrap();
    let service = LocalService::open(directory.path(), "127.0.0.1:0".parse().unwrap(), "launcher")
        .await
        .unwrap();
    let operator = LauncherCredentials::approval_operator(&service)
        .unwrap()
        .unwrap();
    let ordinary = LauncherCredentials::from_service(&service)
        .unwrap()
        .unwrap();
    let credentials = service.device_credentials().unwrap();
    operator
        .issue(|address, token, expires| {
            assert_eq!(address, service.local_addr().unwrap());
            assert!(expires > 0);
            let principal = credentials
                .authenticate(token, TokenScope::Approve)
                .unwrap()
                .unwrap();
            assert_eq!(principal.scopes, [TokenScope::Approve]);
            assert_ne!(principal.device_id, ordinary.device_id);
            for scope in [TokenScope::Read, TokenScope::Write, TokenScope::Bootstrap] {
                assert!(credentials.authenticate(token, scope).unwrap().is_none());
            }
            Ok(())
        })
        .unwrap();
}

#[tokio::test]
async fn issued_token_is_loopback_bound_and_uses_device_permissions() {
    let dir = tempfile::tempdir().unwrap();
    let service = LocalService::open(dir.path(), "127.0.0.1:0".parse().unwrap(), "launcher")
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let registrar = LauncherCredentials::from_service(&service)
        .unwrap()
        .unwrap();
    let mut captured = None;
    registrar
        .issue(|target, value, expiry| {
            assert_eq!(target, address);
            assert!(expiry > 0);
            captured = Some(value.to_owned());
            Ok(())
        })
        .unwrap();
    let token = captured.unwrap();
    let registry = service.device_credentials().unwrap();
    assert!(
        registry
            .authenticate(&token, TokenScope::Read)
            .unwrap()
            .is_some()
    );
    assert!(
        registry
            .authenticate(&token, TokenScope::Write)
            .unwrap()
            .is_some()
    );
    assert!(
        registry
            .authenticate(&token, TokenScope::Bootstrap)
            .unwrap()
            .is_none()
    );

    let (stop, stopped) = oneshot::channel::<()>();
    let running = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let mut socket = TcpStream::connect(address).await.unwrap();
    socket.write_all(format!("GET /api/v1/status HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
    let mut reply = String::new();
    socket.read_to_string(&mut reply).await.unwrap();
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    let _ = stop.send(());
    running.await.unwrap().unwrap();
}

#[tokio::test]
async fn failed_publish_revokes_new_token_but_keeps_the_previous_token_valid() {
    let dir = tempfile::tempdir().unwrap();
    let service = LocalService::open(dir.path(), "127.0.0.1:0".parse().unwrap(), "launcher")
        .await
        .unwrap();
    let registrar = LauncherCredentials::from_service(&service)
        .unwrap()
        .unwrap();
    let mut good = String::new();
    registrar
        .issue(|_, token, _| {
            good = token.into();
            Ok(())
        })
        .unwrap();
    let mut failed = String::new();
    assert!(
        registrar
            .issue(|_, token, _| {
                failed = token.into();
                Err(io::Error::other("fake store failed"))
            })
            .is_err()
    );
    let registry = service.device_credentials().unwrap();
    assert_ne!(good, failed);
    assert!(
        registry
            .authenticate(&good, TokenScope::Read)
            .unwrap()
            .is_some()
    );
    assert!(
        registry
            .authenticate(&failed, TokenScope::Read)
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn failed_initial_credential_write_preserves_the_last_successful_service_start() {
    let dir = tempfile::tempdir().unwrap();
    let status_file = StatusFile::new(dir.path());
    let mut old = status_file.publish(ReasonCode::Ready).unwrap();
    old.occurred_at -= 60;
    old.last_successful_start = Some(old.occurred_at);
    std::fs::write(
        dir.path().join("service-status.json"),
        serde_json::to_vec(&old).unwrap(),
    )
    .unwrap();
    let result = LocalService::open_with_launcher(
        dir.path(),
        "127.0.0.1:0".parse().unwrap(),
        "launcher",
        &Profile::default(),
        TrustedKeyRing::default(),
        |service| {
            LauncherCredentials::from_service(service)?
                .unwrap()
                .issue(|_, _, _| {
                    let preparing = status_file.read().unwrap().unwrap();
                    assert_eq!(preparing.last_successful_start, old.last_successful_start);
                    Err(io::Error::other("fake store failed"))
                })
        },
    )
    .await;
    assert!(result.is_err());
    let failed = status_file.read().unwrap().unwrap();
    assert!(matches!(failed.reason_code, ReasonCode::InvalidCredential));
    assert_eq!(failed.last_successful_start, old.last_successful_start);
}

#[tokio::test]
async fn token_published_before_failed_recovery_cannot_authenticate_a_later_instance() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("db/codeagent.sqlite");
    let status_file = StatusFile::new(directory.path());
    let mut fake_slot = None;
    let mut restore_view = None;
    let failed = LocalService::open_with_launcher(
        directory.path(),
        "127.0.0.1:0".parse().unwrap(),
        "launcher",
        &Profile::default(),
        TrustedKeyRing::default(),
        |service| {
            let registry = service.device_credentials().unwrap();
            LauncherCredentials::from_service(service)?
                .unwrap()
                .issue(|address, value, _| {
                    let issued = registry
                        .authenticate(value, TokenScope::Read)
                        .unwrap()
                        .unwrap();
                    fake_slot = Some((address, issued.token_id, value.to_owned()));
                    Ok(())
                })?;
            // 在凭据已写入替身、只读预检通过后，令正式恢复查询遇到数据库错误。
            rusqlite::Connection::open(&database)
                .and_then(|connection| {
                    restore_view = Some(connection.query_row(
                        "SELECT sql FROM sqlite_schema WHERE type = 'view' AND name = 'turn_queue_links'",
                        [],
                        |row| row.get::<_, String>(0),
                    )?);
                    connection.execute_batch("DROP VIEW turn_queue_links")
                })
                .map_err(io::Error::other)
        },
    )
    .await;
    let failure = failed.err().expect("recovery must fail");
    let failed_status = status_file.read().unwrap().unwrap();
    assert!(
        matches!(failed_status.reason_code, ReasonCode::RuntimeUnavailable),
        "{failed_status:?}: {failure}"
    );
    assert!(failed_status.last_successful_start.is_none());
    let (address, token_id, token) = fake_slot.unwrap();
    assert!(TcpStream::connect(address).await.is_err());
    let connection = rusqlite::Connection::open(&database).unwrap();
    let persisted: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM access_tokens WHERE token_id = ?1)",
            [token_id],
            |row| row.get(0),
        )
        .unwrap();
    assert!(persisted, "fixture must retain the failed instance's token");
    // 正式迁移校验只确认已应用脚本；撤销这项刻意注入的损坏后，再检查令牌纪元。
    connection.execute_batch(&restore_view.unwrap()).unwrap();
    drop(connection);

    let restarted = LocalService::open(directory.path(), address, "launcher")
        .await
        .unwrap();
    // 同一监听地址重新启动后，失败实例签发的令牌仍受实例纪元隔离。
    assert!(
        restarted
            .device_credentials()
            .unwrap()
            .authenticate(&token, TokenScope::Read)
            .unwrap()
            .is_none()
    );
}
