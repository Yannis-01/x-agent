use super::{TOKEN, get_response};
use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::Query,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
#[cfg(unix)]
use codeagent_plugin_updates_and_operations::release_install::{ActivationOutcome, PrepareOutcome};
use codeagent_plugin_updates_and_operations::release_install::{
    Phase, ReleaseInstall, native_target,
};
use codeagent_sdk::{ClientOptions, FetchClient, TransportBody, v1, v2};
use ed25519_dalek::{Signer, SigningKey};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Cursor, Write},
    net::SocketAddr,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    process::{Child, Command},
    sync::Notify,
    task::JoinHandle,
    time::{sleep, timeout},
};
use updates_and_operations_contracts::wire::{
    ApplyRequest, CHECK_PATH, DOWNLOAD_PATH, DownloadRequest, INSTALL_PATH, InstallRequest,
    InstallResult, PREPARE_PATH, UpdateCheck, UpdateFrame, UpdateKind,
};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

const VERSION: &str = "0.2.0";
const CALENDAR_VERSION: &str = "1.2605.04.01";
const REVISION: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

#[cfg(windows)]
#[tokio::test]
#[ignore = "needs the native Windows CI Authenticode test certificate and signed fixture"]
async fn failed_windows_corefull_prepare_uses_the_signed_catalog_installer() {
    let path = std::env::var_os("CODEAGENT_TEST_AUTHENTICODE_INSTALLER").unwrap();
    let bytes = Bytes::from(fs::read(path).unwrap());
    let digest = Sha256::digest(&bytes);
    let signature = fixture_signing_key().sign(
        &[
            b"codeagent.release-windows-installer.v1\0".as_slice(),
            digest.as_slice(),
        ]
        .concat(),
    );
    let installer = CatalogInstaller {
        bytes,
        package_type: "Windows".into(),
        asset: "legacy.exe",
        signature: Some(signature.to_bytes()),
    };
    let fixture =
        Fixture::with_catalog("4.0.0", VERSION, "Windows-corefull".into(), Some(installer)).await;
    fixture.state.bad_signature.store(true, Ordering::SeqCst);
    let server = fixture.start(0).await;
    let offer = server.client.check_update().await.unwrap().offer.unwrap();
    assert!(offer.package.download_url.contains("native.zip"));
    let frames = read_frames(server.client.prepare_update().await.unwrap()).await;
    assert!(
        matches!(
            frames.last().unwrap(),
            UpdateFrame::Complete {
                success: true,
                should_exit: Some(false),
                ..
            }
        ),
        "{frames:?}"
    );
    let status = fixture.install().status().unwrap();
    assert_eq!(status.state, Phase::Staged);
    assert_eq!(status.generation, 2);
    assert!(status.candidate.is_none());
    assert_eq!(
        server
            .client
            .check_update()
            .await
            .unwrap()
            .staged_version
            .as_deref(),
        Some("4.0.0")
    );
    assert!(fixture.root.join("updates/staged-installer.exe").is_file());
    assert_eq!(fixture.state.archive_requests.load(Ordering::SeqCst), 1);
    server.stop().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn failed_linux_corefull_updates_activate_the_signed_legacy_installer() {
    use codeagent_plugin_updates_and_operations::release_install::{Build, native_package_type};
    use std::os::unix::fs::PermissionsExt;

    let bytes = Bytes::from_static(include_bytes!(
        "../../../../../crates/core/plugins/infrastructure/updates-and-operations/tests/fixtures/linux_installer/upgrade.run"
    ));
    let domain = match std::env::consts::ARCH {
        "x86_64" => b"codeagent.release-linux-x64-installer.v1\0".as_slice(),
        "aarch64" => b"codeagent.release-linux-arm64-installer.v1\0".as_slice(),
        arch => panic!("unsupported fixture target {arch}"),
    };
    let digest = Sha256::digest(&bytes);
    let signature = fixture_signing_key().sign(&[domain, digest.as_slice()].concat());
    let installer = CatalogInstaller {
        bytes,
        package_type: native_package_type(),
        asset: "legacy.run",
        signature: Some(signature.to_bytes()),
    };
    let platform = format!("{}-corefull", installer.package_type);
    enum Transfer {
        Prepare,
        Apply,
        Silent,
    }
    for transfer in [Transfer::Prepare, Transfer::Apply, Transfer::Silent] {
        let applying = matches!(transfer, Transfer::Apply);
        let silent = matches!(transfer, Transfer::Silent);
        let fixture =
            Fixture::with_catalog("4.0.0", VERSION, platform.clone(), Some(installer.clone()))
                .await;
        let install = fixture.install();
        let old = Build {
            version: "3.0.0".into(),
            commit_id: "aaaaaaa".into(),
        };
        let version_dir = fixture.root.join("versions/3.0.0/aaaaaaa");
        fs::create_dir_all(version_dir.join("bin")).unwrap();
        let old_binary = version_dir.join("bin/codeagent-core");
        fs::write(&old_binary, b"#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(old_binary, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(version_dir.join("install.complete"), b"ok").unwrap();
        for name in ["current.json", "previous.json"] {
            fs::write(fixture.root.join(name), serde_json::to_vec(&old).unwrap()).unwrap();
        }
        fs::write(
            fixture.root.join("release-public-key.hex"),
            hex::encode(fixture.state.public_key),
        )
        .unwrap();
        fs::write(
            fixture.root.join("codeagent-linux-installer-fixture"),
            b"healthy",
        )
        .unwrap();

        fixture
            .state
            .bad_signature
            .store(matches!(transfer, Transfer::Prepare), Ordering::SeqCst);
        fixture
            .state
            .fail_download
            .store(!matches!(transfer, Transfer::Prepare), Ordering::SeqCst);
        if silent {
            fixture.stage_archive("5.0.0");
            *fixture.state.force_rule.lock().unwrap() = CatalogForceRule::NoTarget;
        }
        let server = fixture.start(if silent { 55 } else { 0 }).await;
        if silent {
            timeout(Duration::from_secs(5), async {
                while fixture.state.force_requests.load(Ordering::SeqCst) < 3 {
                    sleep(Duration::from_millis(30)).await;
                }
            })
            .await
            .unwrap();
            assert_eq!(
                install.status().unwrap().candidate.unwrap().version,
                "5.0.0"
            );
            *fixture.state.force_rule.lock().unwrap() = CatalogForceRule::Package;
            let mark = fixture.wait_for_silent_stage().await;
            assert_eq!(mark["candidate_version"], "4.0.0");
            assert_eq!(fixture.silent_failures()["count"], 0);
        } else {
            let check = server.client.check_update().await.unwrap();
            let offer = check.offer.unwrap();
            assert!(offer.package.download_url.contains("native.zip"));
            let stream = if applying {
                assert!(
                    server
                        .client
                        .has_feature(
                            server.address,
                            updates_and_operations_contracts::wire::APPLY_FEATURE
                        )
                        .await
                );
                server
                    .client
                    .apply_update(&ApplyRequest {
                        offer_id: check.offer_id.unwrap(),
                    })
                    .await
                    .unwrap()
            } else {
                server.client.prepare_update().await.unwrap()
            };
            let frames = read_frames(stream).await;
            assert!(
                matches!(frames.last().unwrap(), UpdateFrame::Complete { success: true, receipt, .. }
                if receipt.as_ref().is_none_or(|receipt| {
                    receipt.installed_version == "4.0.0" && receipt.staged && !receipt.should_exit
                }) && receipt.is_some() == applying),
                "{frames:?}"
            );
        }
        let staged = install.status().unwrap();
        assert_eq!(staged.generation, if silent { 4 } else { 2 });
        assert_eq!(staged.state, Phase::Staged);
        assert!(staged.candidate.is_none());
        assert_eq!(fixture.state.archive_requests.load(Ordering::SeqCst), 1);
        assert_eq!(install.current().unwrap().as_ref(), Some(&old));
        server.stop().await;

        assert_eq!(
            install.activate_pending().unwrap(),
            ActivationOutcome::Committed
        );
        assert_eq!(install.current().unwrap().unwrap().version, "4.0.0");
        assert_eq!(install.previous().unwrap().as_ref(), Some(&old));
        assert!(!fixture.root.join("updates/staged-installer.run").exists());
    }
}

#[tokio::test]
async fn confirmed_apply_rejects_an_offer_replaced_with_a_new_build_of_the_same_version() {
    let fixture = Fixture::new(VERSION, VERSION).await;
    let server = fixture.start(0).await;
    let client = &server.client;
    let old = client.check_update().await.unwrap();
    fixture.state.change_revision.store(true, Ordering::SeqCst);
    let replacement = client.check_update().await.unwrap();
    assert_eq!(
        old.update.as_ref().unwrap().version,
        replacement.update.as_ref().unwrap().version
    );
    assert_ne!(old.offer_id, replacement.offer_id);

    let invalid = client
        .apply_update(&ApplyRequest {
            offer_id: "invalid".into(),
        })
        .await;
    assert!(matches!(invalid, Err((StatusCode::BAD_REQUEST, _))));
    let stream = client
        .apply_update(&ApplyRequest {
            offer_id: old.offer_id.unwrap(),
        })
        .await
        .unwrap();
    assert_failure(&read_frames(stream).await, "update_offer_changed");
    assert_eq!(fixture.state.archive_requests.load(Ordering::SeqCst), 0);
    let state = fixture.install().status().unwrap();
    assert_eq!(state.state, Phase::Idle);
    assert_eq!(state.generation, 0);
    server.stop().await;
}

#[tokio::test]
async fn changing_authenticated_profile_requires_reconfirming_the_same_signed_build() {
    use codeagent_plugin_updates_and_operations::{OnlineUpdateConfig, ReleaseQueryConfig};
    use core_bootstrap::LocalService;
    use identity_and_credentials_contracts::services::{
        AuthenticatedUserProfile, AuthenticatedUserProfilePublisher,
    };

    let fixture = Fixture::new(VERSION, VERSION).await;
    let profile = Arc::new(AuthenticatedUserProfilePublisher::default());
    let publish = |account: &str| {
        profile.publish(Some(AuthenticatedUserProfile {
            account: account.into(),
            department: "sample-department".into(),
        }))
    };
    publish("sample-a");
    let service = LocalService::open(&fixture.data, "127.0.0.1:0".parse().unwrap(), TOKEN)
        .await
        .unwrap()
        .with_authenticated_user_profile(profile.clone())
        .with_release_query(ReleaseQueryConfig {
            version: "0.1.0".into(),
            commit_id: None,
            build_time: None,
            package_type: fixture.state.package_type.clone(),
            client_type: "cli3.x".into(),
            disable_update: false,
            force_endpoint: Some(format!("http://{}/force", fixture.catalog).parse().unwrap()),
            latest_endpoint: None,
            access_endpoint: None,
            online: Some(OnlineUpdateConfig {
                root: fixture.root.clone(),
                public_key: fixture.state.public_key,
                updater: None,
                launcher_managed: false,
                initial_delay: Duration::ZERO,
                interval: None,
            }),
        });
    let address = service.local_addr().unwrap();
    let (stop, signal) = tokio::sync::oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = signal.await;
    }));
    let client = UpdateClient::connect(address).await;
    let before = client.check_update().await.unwrap();
    let old = ApplyRequest {
        offer_id: before.offer_id.unwrap(),
    };
    let package = &before.offer.as_ref().unwrap().package;
    let download = DownloadRequest {
        url: package.download_url.clone(),
        sha256: package.sha256.clone(),
        dest_path: None,
    };
    let frames = read_frames(client.download_update(&download).await.unwrap()).await;
    let Some(UpdateFrame::Complete {
        local_path: Some(local_path),
        success: true,
        ..
    }) = frames.last()
    else {
        panic!("signed download failed: {frames:?}");
    };
    let install = InstallRequest {
        local_path: local_path.clone(),
    };

    publish("sample-b");
    let frames = read_frames(client.apply_update(&old).await.unwrap()).await;
    assert_failure(&frames, "update_offer_changed");
    assert!(matches!(
        client.install_update(&install).await,
        Err((StatusCode::CONFLICT, _))
    ));
    assert_eq!(fixture.state.archive_requests.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.install().status().unwrap().state, Phase::Idle);

    let after = client.check_update().await.unwrap();
    assert_eq!(before.offer, after.offer);
    let offer_id = after.offer_id.unwrap();
    assert_ne!(old.offer_id, offer_id);
    let frames = read_frames(client.download_update(&download).await.unwrap()).await;
    assert!(
        matches!(
            frames.last(),
            Some(UpdateFrame::Complete {
                success: true,
                local_path: Some(_),
                ..
            })
        ),
        "{frames:?}"
    );
    assert_eq!(fixture.state.archive_requests.load(Ordering::SeqCst), 2);

    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), running)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn confirmed_apply_of_the_active_build_completes_without_downloading() {
    let fixture = Fixture::new(VERSION, VERSION).await;
    let install = fixture.install();
    let (archive, signature, public_key) = signed_archive(VERSION);
    assert_eq!(
        install
            .prepare(archive.as_ref(), &signature, &public_key, None, None)
            .unwrap(),
        PrepareOutcome::Staged
    );
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::Committed
    );
    let generation = install.status().unwrap().generation;
    fixture.state.fail_download.store(true, Ordering::SeqCst);
    let server = fixture.start(0).await;
    let offer_id = server
        .client
        .check_update()
        .await
        .unwrap()
        .offer_id
        .unwrap();
    let stream = server
        .client
        .apply_update(&ApplyRequest { offer_id })
        .await
        .unwrap();
    let frames = read_frames(stream).await;
    assert!(
        matches!(frames.as_slice(), [UpdateFrame::Complete {
        success: true, receipt: Some(receipt), ..
    }] if receipt.activated && !receipt.staged && !receipt.should_exit),
        "{frames:?}"
    );
    assert_eq!(fixture.state.archive_requests.load(Ordering::SeqCst), 0);
    assert_eq!(install.status().unwrap().generation, generation);
    assert!(!fixture.root.join("updates/restart.json").exists());
    server.stop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn forced_downgrade_withdraws_a_different_stage_before_download_or_restart() {
    let fixture = Fixture::new("2.0.0", "2.0.0").await;
    *fixture.state.force_rule.lock().unwrap() = CatalogForceRule::NoTarget;
    let install = fixture.install();
    for version in ["1.0.0", "3.0.0"] {
        fixture.stage_archive(version);
        assert_eq!(
            install.activate_pending().unwrap(),
            ActivationOutcome::Committed
        );
    }
    let current = install.current().unwrap();
    let previous = install.previous().unwrap();
    fixture.stage_archive("4.0.0");
    let before = install.status().unwrap();
    let obsolete = fixture.root.join("versions/4.0.0").join(REVISION);
    let just_staged = fixture.root.join("updates/just-staged.json");
    fs::write(
        &just_staged,
        br#"{"timestamp":123,"candidate_version":"4.0.0"}"#,
    )
    .unwrap();

    let server = fixture.start(0).await;
    let client = &server.client;
    fixture.state.reject_query.store(true, Ordering::SeqCst);
    let check = client.check_update().await.unwrap();
    assert_eq!(check.staged_version.as_deref(), Some("4.0.0"));
    assert!(check.offer.is_none());
    assert!(obsolete.is_dir());

    fixture.state.reject_query.store(false, Ordering::SeqCst);
    *fixture.state.force_rule.lock().unwrap() = CatalogForceRule::Package;
    let directed = client.check_update().await.unwrap();
    let offer = directed.offer.unwrap();
    assert_eq!(offer.kind, UpdateKind::Forced);
    assert_eq!(offer.package.package_version, "2.0.0");
    assert!(directed.staged_version.is_none());
    let withdrawn = install.status().unwrap();
    assert_eq!(withdrawn.state, Phase::Idle);
    assert_eq!(withdrawn.generation, before.generation + 1);
    assert_eq!(withdrawn.failure_count, before.failure_count);
    assert!(!obsolete.exists());
    assert!(!just_staged.exists());
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::Unchanged
    );
    assert_eq!(install.current().unwrap(), current);
    assert_eq!(install.previous().unwrap(), previous);

    let request = ApplyRequest {
        offer_id: directed.offer_id.unwrap(),
    };
    let force_queries = fixture.state.force_requests.load(Ordering::SeqCst);
    fixture.state.reject_query.store(true, Ordering::SeqCst);
    fixture.state.fail_download.store(true, Ordering::SeqCst);
    let result = read_frames(client.apply_update(&request).await.unwrap()).await;
    assert_failure(&result, "update_download_failed");
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::Unchanged
    );
    assert_eq!(install.current().unwrap(), current);
    assert_eq!(install.previous().unwrap(), previous);

    fixture.state.fail_download.store(false, Ordering::SeqCst);
    let result = read_frames(client.apply_update(&request).await.unwrap()).await;
    assert!(
        matches!(result.last(), Some(UpdateFrame::Complete { success: true, receipt: Some(receipt), .. })
            if receipt.installed_version == "2.0.0" && receipt.staged),
        "{result:?}"
    );
    assert_eq!(
        fixture.state.force_requests.load(Ordering::SeqCst),
        force_queries
    );
    assert_eq!(fixture.state.archive_requests.load(Ordering::SeqCst), 2);
    server.stop().await;

    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::Committed
    );
    assert_eq!(install.current().unwrap().unwrap().version, "2.0.0");
    assert_eq!(install.previous().unwrap(), current);
}

#[tokio::test]
async fn startup_force_is_reused_by_direct_prepare_with_silent_polling_disabled() {
    let fixture = Fixture::new(VERSION, VERSION).await;
    let server = fixture.start(0).await;
    timeout(Duration::from_secs(3), async {
        while fixture.state.force_requests.load(Ordering::SeqCst) == 0 {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("Core must query the force rule before prepare");
    let expected = match (
        option_env!("CODEAGENT_BUILD_COMMIT"),
        option_env!("CODEAGENT_BUILD_TIME"),
    ) {
        (None, None) => option_env!("CODEAGENT_PR_BUILD_COMMIT")
            .zip(option_env!("CODEAGENT_PR_BUILD_TIME"))
            .unwrap_or_default(),
        (revision, time) => (revision.unwrap_or_default(), time.unwrap_or_default()),
    };
    let (revision, time) = fixture.state.force_build.lock().unwrap().clone();
    assert_eq!(
        (revision.as_str(), time.as_str()),
        expected,
        "Release checks must use the build identity embedded in the executable"
    );
    assert_eq!(fixture.state.archive_requests.load(Ordering::SeqCst), 0);

    let frames = read_frames(server.client.prepare_update().await.unwrap()).await;
    assert!(matches!(
        frames.last().unwrap(),
        UpdateFrame::Complete { success: true, .. }
    ));
    let install = fixture.install();
    assert_eq!(install.status().unwrap().state, Phase::Staged);
    assert_eq!(
        install.status().unwrap().candidate.unwrap().version,
        VERSION
    );
    assert_eq!(fixture.state.force_requests.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.state.archive_requests.load(Ordering::SeqCst), 1);
    server.stop().await;
}

#[tokio::test]
async fn startup_forced_complete_release_prepares_before_the_regular_poll() {
    let fixture = Fixture::new(VERSION, VERSION).await;
    fixture.state.hold_download.store(true, Ordering::SeqCst);
    let server = fixture.start_with_launcher(60_000, 60_000, false).await;
    timeout(Duration::from_secs(5), async {
        while fixture.state.archive_requests.load(Ordering::SeqCst) == 0 {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("A forced complete package must start before the normal polling delay");

    let check = server.client.check_update().await.unwrap();
    assert!(check.background_preparation);
    assert_eq!(check.offer.unwrap().kind, UpdateKind::Forced);
    assert!(check.offer_id.is_some());
    assert_eq!(fixture.state.force_requests.load(Ordering::SeqCst), 1);
    assert_eq!(
        fixture.install().status().unwrap().state,
        Phase::Downloading
    );
    fixture.state.release_download.notify_one();

    let mark = fixture.wait_for_silent_stage().await;
    assert_eq!(mark["candidate_version"], VERSION);
    assert_eq!(fixture.state.archive_requests.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.state.force_requests.load(Ordering::SeqCst), 1);
    let check = server.client.check_update().await.unwrap();
    assert_eq!(check.staged_version.as_deref(), Some(VERSION));
    assert!(check.offer.is_none());
    assert!(!check.background_preparation);
    server.stop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_forced_rule_for_the_active_build_revokes_an_in_flight_background_download() {
    let fixture = Fixture::new(VERSION, VERSION).await;
    let install = fixture.install();
    fixture.stage_archive("0.1.0");
    let outcome = install.activate_pending().unwrap();
    assert_eq!(
        outcome,
        ActivationOutcome::Committed,
        "status after activation: {:?}",
        install.status().unwrap()
    );
    let current = install.current().unwrap();
    let previous = install.previous().unwrap();
    fixture.state.hold_download.store(true, Ordering::SeqCst);
    let server = fixture.start_with_launcher(60_000, 60_000, false).await;
    timeout(Duration::from_secs(5), async {
        while fixture.state.archive_requests.load(Ordering::SeqCst) == 0 {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("The old archive must be in flight before the rule changes");
    let pending = install.status().unwrap();
    assert_eq!(pending.state, Phase::Downloading);
    assert!(server.client.check_update().await.unwrap().offer.is_some());

    *fixture.state.force_rule.lock().unwrap() = CatalogForceRule::Active;
    let check = server.client.check_update().await.unwrap();
    assert!(check.force_update_cleared);
    assert!(check.offer.is_none() && check.staged_version.is_none());
    assert_eq!(install.status().unwrap().generation, pending.generation + 1);
    fixture.state.release_download.notify_one();

    let outcome = timeout(Duration::from_secs(8), async {
        loop {
            match install.activate_pending() {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    sleep(Duration::from_millis(20)).await;
                }
                result => break result.unwrap(),
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(outcome, ActivationOutcome::Unchanged);
    let revoked = install.status().unwrap();
    assert_eq!(revoked.state, Phase::Idle);
    assert_eq!(revoked.generation, pending.generation + 1);
    assert_eq!(revoked.failure_count, pending.failure_count);
    assert_eq!(install.current().unwrap(), current);
    assert_eq!(install.previous().unwrap(), previous);
    assert!(!fixture.root.join("updates/just-staged.json").exists());
    assert!(!fixture.root.join("updates/restart.json").exists());
    assert!(
        !fixture
            .root
            .join("versions")
            .join(VERSION)
            .join(REVISION)
            .exists()
    );
    server.stop().await;
}

#[tokio::test]
async fn a_superseding_forced_release_is_prepared_without_waiting_for_another_poll() {
    let replacement_version = "0.3.0";
    let fixture = Fixture::new(VERSION, VERSION).await;
    let (archive, signature, _) = signed_archive(replacement_version);
    *fixture.state.replacement.lock().unwrap() = Some(CatalogReplacement {
        version: replacement_version,
        archive,
        signature,
    });
    fixture.state.hold_download.store(true, Ordering::SeqCst);
    let server = fixture.start_with_launcher(60_000, 60_000, false).await;
    fixture.wait_for_archive_request().await;
    let initial = fixture.install().status().unwrap();
    let check = server.client.check_update().await.unwrap();
    assert_eq!(check.offer.unwrap().package.package_version, VERSION);

    *fixture.state.force_rule.lock().unwrap() = CatalogForceRule::Replacement;
    let check = server.client.check_update().await.unwrap();
    assert_eq!(
        check.offer.unwrap().package.package_version,
        replacement_version
    );
    let mark = fixture.wait_for_silent_stage().await;
    fixture.state.release_download.notify_one();

    assert_eq!(mark["candidate_version"], replacement_version);
    let state = fixture.install().status().unwrap();
    assert_eq!(state.generation, initial.generation + 2);
    assert_eq!(state.state, Phase::Staged);
    assert_eq!(state.failure_count, initial.failure_count);
    assert_eq!(fixture.state.force_requests.load(Ordering::SeqCst), 2);
    assert_eq!(fixture.state.archive_requests.load(Ordering::SeqCst), 2);
    assert!(
        !fixture
            .root
            .join("versions")
            .join(VERSION)
            .join(REVISION)
            .exists()
    );
    server.stop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn refreshed_force_revokes_a_confirmed_apply_before_it_requests_restart() {
    let fixture = Fixture::new(VERSION, VERSION).await;
    fixture.install();
    let launcher = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(fixture.root.join("launcher.lock"))
        .unwrap();
    launcher.try_lock().unwrap();
    let server = fixture.start_with_launcher(0, 0, true).await;
    let offer = server.client.check_update().await.unwrap();
    fixture.state.hold_download.store(true, Ordering::SeqCst);
    let stream = server
        .client
        .apply_update(&ApplyRequest {
            offer_id: offer.offer_id.unwrap(),
        })
        .await
        .unwrap();
    fixture.wait_for_archive_request().await;
    let pending = fixture.install().status().unwrap();

    *fixture.state.force_rule.lock().unwrap() = CatalogForceRule::Active;
    let check = server.client.check_update().await.unwrap();
    assert!(check.offer.is_none());
    let frames = timeout(Duration::from_secs(5), read_frames(stream))
        .await
        .unwrap();
    fixture.state.release_download.notify_one();
    assert_failure(&frames, "update_offer_changed");
    let state = fixture.install().status().unwrap();
    assert_eq!(state.state, Phase::Idle);
    assert_eq!(state.generation, pending.generation + 1);
    assert_eq!(state.failure_count, pending.failure_count);
    assert!(!fixture.root.join("updates/restart.json").exists());
    server.stop().await;
}

#[tokio::test]
async fn unsupported_background_release_reaches_the_manual_failure_prompt() {
    let fixture = Fixture::new(VERSION, VERSION).await;
    *fixture.state.force_rule.lock().unwrap() = CatalogForceRule::InvalidSignatureUrl;
    let server = fixture.start(55).await;
    let check = timeout(Duration::from_secs(4), async {
        loop {
            let check = server.client.check_update().await.unwrap();
            if check.silent_update_failed {
                break check;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("An automatically selected package that cannot be prepared must count as a failure");
    assert_eq!(fixture.silent_failures()["count"], 3);
    assert_eq!(check.offer.unwrap().kind, UpdateKind::Forced);
    assert!(!check.background_preparation);
    assert_eq!(fixture.state.archive_requests.load(Ordering::SeqCst), 0);
    server.stop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn stale_force_preserves_pending_stage_and_a_fresh_downgrade_can_withdraw_it() {
    use codeagent_plugin_updates_and_operations::{OnlineUpdateConfig, ReleaseQueryConfig};
    use core_bootstrap::LocalService;

    let fixture = Fixture::new("2.0.0", "2.0.0").await;
    *fixture.state.force_rule.lock().unwrap() = CatalogForceRule::Timed("2026-11-24T10:00:00Z");
    let install = fixture.install();
    fixture.stage_archive("3.0.0");
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::Committed
    );
    fixture.stage_archive("4.0.0");
    let generation = install.status().unwrap().generation;
    let service = LocalService::open(&fixture.data, "127.0.0.1:0".parse().unwrap(), TOKEN)
        .await
        .unwrap()
        .with_release_query(ReleaseQueryConfig {
            version: "3.0.0".into(),
            commit_id: Some(REVISION.into()),
            build_time: Some("2026-11-25T00:00:00Z".into()),
            package_type: fixture.state.package_type.clone(),
            client_type: "cli3.x".into(),
            disable_update: true,
            force_endpoint: Some(format!("http://{}/force", fixture.catalog).parse().unwrap()),
            latest_endpoint: None,
            access_endpoint: None,
            online: Some(OnlineUpdateConfig {
                root: fixture.root.clone(),
                public_key: fixture.state.public_key,
                updater: None,
                launcher_managed: false,
                initial_delay: Duration::ZERO,
                interval: None,
            }),
        });
    let address = service.local_addr().unwrap();
    let (stop, signal) = tokio::sync::oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = signal.await;
    }));
    let client = UpdateClient::connect(address).await;

    let check = client.check_update().await.unwrap();
    assert_eq!(check.staged_version.as_deref(), Some("4.0.0"));
    assert!(check.offer.is_none());
    assert_eq!(install.status().unwrap().generation, generation);

    *fixture.state.force_rule.lock().unwrap() = CatalogForceRule::Timed("2026-11-26T00:00:00Z");
    let check = client.check_update().await.unwrap();
    let offer = check.offer.unwrap();
    assert_eq!(offer.kind, UpdateKind::Forced);
    assert_eq!(offer.package.package_version, "2.0.0");
    assert!(check.staged_version.is_none());
    assert_eq!(install.status().unwrap().generation, generation + 1);
    assert_eq!(install.status().unwrap().state, Phase::Idle);
    assert_eq!(install.current().unwrap().unwrap().version, "3.0.0");
    assert_eq!(fixture.state.archive_requests.load(Ordering::SeqCst), 0);

    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), running)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn startup_current_build_rule_cancels_a_stage_and_preserves_the_rollback_build() {
    let fixture = Fixture::new(VERSION, VERSION).await;
    *fixture.state.force_rule.lock().unwrap() = CatalogForceRule::Active;
    let install = fixture.install();
    for version in ["0.0.1", "0.1.0"] {
        fixture.stage_archive(version);
        assert_eq!(
            install.activate_pending().unwrap(),
            ActivationOutcome::Committed
        );
    }
    let current = install.current().unwrap();
    let previous = install.previous().unwrap();
    let previous_path = fixture.root.join("versions/0.0.1").join(REVISION);
    fixture.stage_archive("0.0.1");
    let before = install.status().unwrap().generation;

    let server = fixture.start(0).await;
    timeout(Duration::from_secs(8), async {
        loop {
            let state = install.status().unwrap();
            if state.generation > before && state.state == Phase::Idle {
                break;
            }
            sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(install.status().unwrap().state, Phase::Idle);
    assert!(previous_path.join("install.complete").is_file());
    let check = server.client.check_update().await.unwrap();
    assert!(check.offer.is_none());
    assert!(check.staged_version.is_none());
    let requests = fixture.state.force_requests.load(Ordering::SeqCst);
    fixture.state.reject_query.store(true, Ordering::SeqCst);
    let frames = read_frames(server.client.prepare_update().await.unwrap()).await;
    assert_failure(&frames, "update_not_available");
    assert_eq!(
        fixture.state.force_requests.load(Ordering::SeqCst),
        requests
    );
    assert_eq!(fixture.state.archive_requests.load(Ordering::SeqCst), 0);
    server.stop().await;
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::Unchanged
    );
    assert_eq!(install.current().unwrap(), current);
    assert_eq!(install.previous().unwrap(), previous);
}

#[cfg(unix)]
#[tokio::test]
async fn scheduled_force_rule_invalidates_an_earlier_update_confirmation() {
    let fixture = Fixture::new(VERSION, VERSION).await;
    *fixture.state.force_rule.lock().unwrap() = CatalogForceRule::Deadline;
    let server = fixture.start(250).await;
    let client = &server.client;
    let offered = client.check_update().await.unwrap();
    assert_eq!(offered.offer.unwrap().kind, UpdateKind::Available);
    let request = ApplyRequest {
        offer_id: offered.offer_id.unwrap(),
    };

    let install = fixture.install();
    let (archive, signature, public_key) = signed_archive("4.0.0");
    timeout(Duration::from_secs(5), async {
        loop {
            match install.prepare(archive.as_ref(), &signature, &public_key, None, None) {
                Ok(PrepareOutcome::Staged) => break,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    sleep(Duration::from_millis(30)).await;
                }
                result => panic!("could not create pending stage: {result:?}"),
            }
        }
    })
    .await
    .unwrap();
    *fixture.state.force_rule.lock().unwrap() = CatalogForceRule::Active;
    timeout(Duration::from_secs(5), async {
        while install.status().unwrap().state != Phase::Idle {
            sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();

    let frames = timeout(Duration::from_secs(5), async {
        loop {
            let frames = read_frames(client.apply_update(&request).await.unwrap()).await;
            if !matches!(frames.last(), Some(UpdateFrame::Complete { error_code: Some(code), .. }) if code == "update_busy") {
                break frames;
            }
            sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    assert_failure(&frames, "update_offer_changed");
    assert_eq!(fixture.state.archive_requests.load(Ordering::SeqCst), 0);
    assert_eq!(install.status().unwrap().state, Phase::Idle);
    server.stop().await;
}

#[tokio::test]
async fn force_only_clearance_rejects_a_withdrawn_force_and_preserves_an_ordinary_offer() {
    let fixture = Fixture::new(VERSION, VERSION).await;
    *fixture.state.force_rule.lock().unwrap() = CatalogForceRule::NoTarget;
    let server = fixture.start(0).await;
    let client = &server.client;
    assert_eq!(
        client.check_update().await.unwrap().offer.unwrap().kind,
        UpdateKind::Available
    );
    *fixture.state.force_rule.lock().unwrap() = CatalogForceRule::Package;
    let forced = client.check_update().await.unwrap();
    assert_eq!(forced.offer.unwrap().kind, UpdateKind::Forced);
    let old = ApplyRequest {
        offer_id: forced.offer_id.unwrap(),
    };

    *fixture.state.force_rule.lock().unwrap() = CatalogForceRule::NoTarget;
    let path = format!("{CHECK_PATH}?forceOnly=true");
    let (status, _, body) = get_response(server.address, &path, true).await;
    assert_eq!(status, 200, "{body}");
    let clearance: UpdateCheck = serde_json::from_str(&body).unwrap();
    assert!(clearance.force_update_cleared && clearance.offer.is_none());
    let frames = read_frames(client.apply_update(&old).await.unwrap()).await;
    assert_failure(&frames, "update_offer_changed");
    assert_eq!(fixture.state.archive_requests.load(Ordering::SeqCst), 0);

    let ordinary = client.check_update().await.unwrap();
    assert_eq!(ordinary.offer.unwrap().kind, UpdateKind::Available);
    let confirmed = ApplyRequest {
        offer_id: ordinary.offer_id.unwrap(),
    };
    // The catalog would select a different build if the force-only request replaced the cache.
    fixture.state.change_revision.store(true, Ordering::SeqCst);
    let (status, _, body) = get_response(server.address, &path, true).await;
    assert_eq!(status, 200, "{body}");
    let clearance: UpdateCheck = serde_json::from_str(&body).unwrap();
    assert!(clearance.force_update_cleared && clearance.offer.is_none());
    let frames = read_frames(client.apply_update(&confirmed).await.unwrap()).await;
    assert!(
        matches!(frames.last(), Some(UpdateFrame::Complete {
            success: true, receipt: Some(result), ..
        }) if result.installed_version == VERSION && result.staged),
        "{frames:?}"
    );
    assert_eq!(fixture.state.archive_requests.load(Ordering::SeqCst), 1);
    server.stop().await;
}

#[tokio::test]
async fn an_empty_forced_result_does_not_cancel_an_ordinary_preparation() {
    let fixture = Fixture::new(VERSION, VERSION).await;
    *fixture.state.force_rule.lock().unwrap() = CatalogForceRule::NoTarget;
    fixture.state.hold_download.store(true, Ordering::SeqCst);
    let server = fixture.start(0).await;
    let client = &server.client;
    let offer_id = client.check_update().await.unwrap().offer_id.unwrap();
    let stream = client
        .apply_update(&ApplyRequest { offer_id })
        .await
        .unwrap();
    timeout(Duration::from_secs(5), async {
        while fixture.state.archive_requests.load(Ordering::SeqCst) == 0 {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the ordinary download must be in flight before the rule is re-read");

    // 明确的空强更结果只撤回强更目标，不能取消正在准备的普通更新。
    let cleared = client.check_update().await.unwrap();
    assert!(cleared.force_update_cleared);
    fixture.state.release_download.notify_one();
    let frames = read_frames(stream).await;
    assert!(
        matches!(
            frames.last(),
            Some(UpdateFrame::Complete { success: true, .. })
        ),
        "{frames:?}"
    );
    assert_eq!(fixture.install().status().unwrap().state, Phase::Staged);
    server.stop().await;
}

#[tokio::test]
async fn confirmed_apply_delivers_the_receipt_and_shuts_down_managed_core() {
    let fixture = Fixture::new(VERSION, VERSION).await;
    let install = fixture.install();
    let launcher = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(fixture.root.join("updates/launcher.lock"))
        .unwrap();
    launcher.try_lock().unwrap();
    let mut server = fixture.start_with_launcher(0, 0, true).await;
    let offer_id = server
        .client
        .check_update()
        .await
        .unwrap()
        .offer_id
        .unwrap();
    let stream = server
        .client
        .apply_update(&ApplyRequest { offer_id })
        .await
        .unwrap();
    let frames = read_frames(stream).await;
    assert!(
        matches!(frames.last().unwrap(), UpdateFrame::Complete {
        success: true, should_exit: Some(true), receipt: Some(receipt), ..
    } if receipt.should_exit && receipt.staged && receipt.installed_version == VERSION),
        "{frames:?}"
    );
    assert!(
        timeout(Duration::from_secs(8), server.child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    server.stdout.await.unwrap();
    let restart: Value =
        serde_json::from_slice(&fs::read(fixture.root.join("updates/restart.json")).unwrap())
            .unwrap();
    assert_eq!(restart["generation"], install.status().unwrap().generation);
}

#[tokio::test]
async fn managed_restart_is_requested_after_the_client_disconnects() {
    let fixture = Fixture::new(VERSION, VERSION).await;
    let install = fixture.install();
    let launcher = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(fixture.root.join("updates/launcher.lock"))
        .unwrap();
    launcher.try_lock().unwrap();
    let mut server = fixture.start_with_launcher(0, 0, true).await;
    let offer_id = server
        .client
        .check_update()
        .await
        .unwrap()
        .offer_id
        .unwrap();
    let stream = server
        .client
        .apply_update(&ApplyRequest { offer_id })
        .await
        .unwrap();
    drop(stream);

    assert!(
        timeout(Duration::from_secs(8), server.child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    server.stdout.await.unwrap();
    let restart: Value =
        serde_json::from_slice(&fs::read(fixture.root.join("updates/restart.json")).unwrap())
            .unwrap();
    assert_eq!(restart["generation"], install.status().unwrap().generation);
}

#[tokio::test]
async fn downloads_signed_archive_reports_progress_and_only_installs_its_receipt() {
    let fixture = Fixture::new(VERSION, VERSION).await;
    let server = fixture.start(0).await;
    let client = &server.client;
    assert!(
        client
            .has_feature(
                server.address,
                updates_and_operations_contracts::wire::FEATURE
            )
            .await
    );
    let check = client.check_update().await.unwrap();
    let update = check.update.unwrap();
    assert_eq!(update.version, VERSION);
    assert_eq!(
        update.sha256.as_deref(),
        Some(fixture.state.digest.as_str())
    );
    let offer = check.offer.unwrap();
    assert_eq!(offer.kind, UpdateKind::Forced);

    for request in [
        DownloadRequest {
            url: format!("http://{}/unlisted.zip", fixture.catalog),
            sha256: None,
            dest_path: None,
        },
        DownloadRequest {
            url: offer.package.download_url.clone(),
            sha256: Some("0".repeat(64)),
            dest_path: None,
        },
        DownloadRequest {
            url: offer.package.download_url.clone(),
            sha256: None,
            dest_path: Some("../outside.zip".into()),
        },
    ] {
        let frames = read_frames(client.download_update(&request).await.unwrap()).await;
        assert_failure(&frames, "invalid_update_request");
        assert!(matches!(
            frames.last().unwrap(),
            UpdateFrame::Complete { local_path: Some(path), should_exit: None, .. } if path.is_empty()
        ));
    }
    assert_eq!(fixture.state.archive_requests.load(Ordering::SeqCst), 0);

    let frames = read_frames(
        client
            .download_update(&DownloadRequest {
                url: update.download_url,
                sha256: update.sha256,
                dest_path: Some("chosen-name.zip".into()),
            })
            .await
            .unwrap(),
    )
    .await;
    let local_path = match frames.last().unwrap() {
        UpdateFrame::Complete {
            success: true,
            local_path: Some(path),
            ..
        } => path.clone(),
        frame => panic!("unexpected terminal frame: {frame:?}"),
    };
    assert!(frames.iter().any(|frame| matches!(frame, UpdateFrame::Progress { downloaded, total, .. } if *downloaded > 0 && *total > 0)));
    assert_eq!(
        Path::new(&local_path).file_name().unwrap(),
        "chosen-name.zip"
    );
    assert!(Path::new(&local_path).is_file());
    assert_eq!(fixture.install().status().unwrap().state, Phase::Idle);

    let arbitrary = client
        .install_update(&InstallRequest {
            local_path: fixture.root.join("unrelated.zip").to_string_lossy().into(),
        })
        .await;
    assert!(arbitrary.is_err());
    let operation_lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(fixture.root.join("updates/operation.lock"))
        .unwrap();
    operation_lock.try_lock().unwrap();
    let conflict = client
        .install_update(&InstallRequest {
            local_path: local_path.clone(),
        })
        .await;
    assert!(matches!(
        conflict,
        Err((StatusCode::CONFLICT, problem)) if problem["error"]["error_code"] == "update_busy"
    ));
    operation_lock.unlock().unwrap();
    drop(operation_lock);

    let result = client
        .install_update(&InstallRequest {
            local_path: local_path.clone(),
        })
        .await
        .unwrap();
    assert!(result.success && result.staged && !result.should_exit);
    assert_eq!(result.installed_version, VERSION);
    assert_eq!(result.previous_version, None);
    assert!(!result.activated);
    assert!(!Path::new(&local_path).exists());
    assert_eq!(fixture.install().status().unwrap().state, Phase::Staged);
    assert!(fixture.install().current().unwrap().is_none());
    assert_eq!(fixture.state.force_requests.load(Ordering::SeqCst), 1);
    assert_eq!(
        client
            .check_update()
            .await
            .unwrap()
            .staged_version
            .as_deref(),
        Some(VERSION)
    );
    assert_eq!(fixture.state.force_requests.load(Ordering::SeqCst), 2);
    assert_eq!(fixture.state.archive_requests.load(Ordering::SeqCst), 1);
    assert!(
        fs::read_dir(fixture.root.join("updates/downloads"))
            .unwrap()
            .next()
            .is_none()
    );
    server.stop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn install_receipt_reports_previous_version_and_recognizes_the_active_build() {
    let fixture = Fixture::new(VERSION, VERSION).await;
    let install = fixture.install();
    let previous = "0.1.5";
    let (archive, signature, public_key) = signed_archive(previous);
    assert_eq!(
        install
            .prepare(archive.as_ref(), &signature, &public_key, None, None)
            .unwrap(),
        PrepareOutcome::Staged
    );
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::Committed,
        "{:#}",
        install.diagnose().unwrap()
    );

    for (previous_version, activated) in [(previous, false), (VERSION, true)] {
        let server = fixture.start(0).await;
        let update = server.client.check_update().await.unwrap().update.unwrap();
        let frames = read_frames(
            server
                .client
                .download_update(&DownloadRequest {
                    url: update.download_url,
                    sha256: update.sha256,
                    dest_path: None,
                })
                .await
                .unwrap(),
        )
        .await;
        let Some(UpdateFrame::Complete {
            success: true,
            local_path: Some(local_path),
            ..
        }) = frames.last()
        else {
            panic!("no download receipt: {frames:?}");
        };
        let result = server
            .client
            .install_update(&InstallRequest {
                local_path: local_path.clone(),
            })
            .await
            .unwrap();
        assert_eq!(result.installed_version, VERSION);
        assert_eq!(result.previous_version.as_deref(), Some(previous_version));
        assert_eq!(result.activated, activated);
        assert_eq!(result.staged, !activated);
        assert_eq!(
            install.current().unwrap().unwrap().version,
            previous_version
        );
        server.stop().await;
        if !activated {
            assert_eq!(
                install.activate_pending().unwrap(),
                ActivationOutcome::Committed
            );
        }
    }
}

#[tokio::test]
async fn prepare_rejects_bad_signatures_and_signed_builds_that_differ_from_the_catalog() {
    // These spellings share precedence. The signed asset must match the exact catalog string.
    let fixture = Fixture::new(CALENDAR_VERSION, "1.2605.4.1").await;
    let server = fixture.start(0).await;
    let client = &server.client;
    fixture.state.bad_signature.store(true, Ordering::SeqCst);
    let bad_signature = read_frames(client.prepare_update().await.unwrap()).await;
    assert_failure(&bad_signature, "update_verification_failed");
    assert!(matches!(
        bad_signature.last().unwrap(),
        UpdateFrame::Complete {
            local_path: None,
            should_exit: Some(false),
            ..
        }
    ));
    assert_eq!(fixture.install().status().unwrap().state, Phase::Failed);

    fixture.state.bad_signature.store(false, Ordering::SeqCst);
    let conflicting_build = read_frames(client.prepare_update().await.unwrap()).await;
    assert_failure(&conflicting_build, "update_verification_failed");
    assert_eq!(fixture.install().status().unwrap().state, Phase::Failed);
    assert!(fixture.install().current().unwrap().is_none());
    assert!(
        fs::read_dir(fixture.root.join("updates/downloads"))
            .unwrap()
            .next()
            .is_none()
    );

    server.stop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn ordinary_calendar_release_can_be_confirmed_staged_and_activated() {
    let fixture = Fixture::new(CALENDAR_VERSION, CALENDAR_VERSION).await;
    *fixture.state.force_rule.lock().unwrap() = CatalogForceRule::NoTarget;
    let install = fixture.install();
    fixture.stage_archive(VERSION);
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::Committed
    );

    let server = fixture.start(0).await;
    let check = server.client.check_update().await.unwrap();
    let offer = check.offer.unwrap();
    assert_eq!(offer.kind, UpdateKind::Available);
    assert_eq!(offer.package.package_version, CALENDAR_VERSION);
    let frames = read_frames(
        server
            .client
            .apply_update(&ApplyRequest {
                offer_id: check.offer_id.unwrap(),
            })
            .await
            .unwrap(),
    )
    .await;
    assert!(
        matches!(
            frames.last().unwrap(),
            UpdateFrame::Complete { success: true, receipt: Some(receipt), .. }
            if receipt.installed_version == CALENDAR_VERSION
                && receipt.previous_version.as_deref() == Some(VERSION)
                && receipt.staged
        ),
        "{frames:?}"
    );
    assert_eq!(install.current().unwrap().unwrap().version, VERSION);
    assert_eq!(
        install.status().unwrap().candidate.unwrap().version,
        CALENDAR_VERSION
    );
    server.stop().await;

    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::Committed
    );
    assert_eq!(
        install.current().unwrap().unwrap().version,
        CALENDAR_VERSION
    );
    assert_eq!(install.previous().unwrap().unwrap().version, VERSION);
    assert_eq!(install.launch(&["--health-check"], || false).unwrap(), 0);
    assert_eq!(fixture.state.archive_requests.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn prepare_reuses_the_forced_offer_and_stages_only_once() {
    let fixture = Fixture::new(VERSION, VERSION).await;
    fixture.state.hold_after_first.store(true, Ordering::SeqCst);
    let server = fixture.start(0).await;
    let client = &server.client;
    assert!(client.check_update().await.unwrap().offer.is_some());
    fixture.state.reject_query.store(true, Ordering::SeqCst);
    let mut first = client.prepare_update().await.unwrap();
    assert!(matches!(
        first.next_frame().await,
        Some(UpdateFrame::Progress { .. })
    ));
    let second = read_frames(client.prepare_update().await.unwrap()).await;
    assert_failure(&second, "update_busy");
    fixture.state.continue_download.notify_one();
    let frames = read_frames(first).await;
    assert!(matches!(
        frames.last().unwrap(),
        UpdateFrame::Complete {
            success: true,
            should_exit: Some(false),
            ..
        }
    ));
    let retry = read_frames(client.prepare_update().await.unwrap()).await;
    assert!(matches!(
        retry.as_slice(),
        [UpdateFrame::Complete { success: true, .. }]
    ));
    assert_eq!(fixture.install().status().unwrap().state, Phase::Staged);
    assert_eq!(fixture.state.force_requests.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.state.archive_requests.load(Ordering::SeqCst), 1);
    server.stop().await;
}

#[tokio::test]
async fn silent_retries_stop_after_three_failures_survive_restart_and_expire() {
    let fixture = Fixture::new(VERSION, VERSION).await;
    fixture.state.bad_signature.store(true, Ordering::SeqCst);
    let server = fixture.start(55).await;
    timeout(Duration::from_secs(8), async {
        loop {
            let check = server.client.check_update().await.unwrap();
            if check.silent_update_failed {
                assert!(!check.background_preparation);
                break;
            }
            sleep(Duration::from_millis(60)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(fixture.state.archive_requests.load(Ordering::SeqCst), 3);
    server.stop().await;

    let server = fixture.start(55).await;
    assert!(
        server
            .client
            .check_update()
            .await
            .unwrap()
            .silent_update_failed
    );
    sleep(Duration::from_millis(260)).await;
    assert_eq!(fixture.state.archive_requests.load(Ordering::SeqCst), 3);
    server.stop().await;

    let count_path = fixture.root.join("updates/silent-update-failures.json");
    let mut count: Value = serde_json::from_slice(&fs::read(&count_path).unwrap()).unwrap();
    count["timestamp"] = json!(0);
    fs::write(&count_path, serde_json::to_vec(&count).unwrap()).unwrap();

    fixture.state.bad_signature.store(false, Ordering::SeqCst);
    let server = fixture.start(55).await;
    fixture.wait_for_silent_stage().await;
    let staged = server.client.check_update().await.unwrap();
    assert_eq!(staged.staged_version.as_deref(), Some(VERSION));
    assert!(!staged.silent_update_failed);
    let count = fixture.silent_failures();
    assert_eq!(count["count"], 0);
    assert_eq!(count["last_result"], "success");
    assert_eq!(fixture.state.archive_requests.load(Ordering::SeqCst), 4);

    server.stop().await;
}

#[tokio::test]
async fn silent_scheduler_stages_a_newer_catalog_version_when_force_has_no_target() {
    let fixture = Fixture::new(VERSION, VERSION).await;
    *fixture.state.force_rule.lock().unwrap() = CatalogForceRule::NoTarget;
    let server = fixture.start(55).await;
    let mark = fixture.wait_for_silent_stage().await;
    assert_eq!(mark["candidate_version"], VERSION);
    assert_eq!(fixture.install().status().unwrap().state, Phase::Staged);
    assert_eq!(fixture.state.archive_requests.load(Ordering::SeqCst), 1);
    assert_eq!(
        server
            .client
            .check_update()
            .await
            .unwrap()
            .staged_version
            .as_deref(),
        Some(VERSION)
    );
    server.stop().await;
}

#[tokio::test]
async fn a_disable_deadline_allows_manual_check_but_suppresses_unattended_downloads() {
    let fixture = Fixture::new(VERSION, VERSION).await;
    *fixture.state.force_rule.lock().unwrap() = CatalogForceRule::Deadline;
    let server = fixture.start(55).await;
    timeout(Duration::from_secs(5), async {
        while fixture.state.force_requests.load(Ordering::SeqCst) < 3 {
            sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(fixture.state.archive_requests.load(Ordering::SeqCst), 0);
    assert!(server.client.check_update().await.unwrap().offer.is_some());
    assert_eq!(fixture.install().status().unwrap().state, Phase::Idle);
    server.stop().await;
}

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    data: PathBuf,
    catalog: SocketAddr,
    state: Arc<CatalogState>,
    backend: JoinHandle<()>,
}

struct CatalogState {
    archive: Bytes,
    signature: [u8; 64],
    public_key: [u8; 32],
    digest: String,
    catalog_version: String,
    package_type: String,
    installer: Option<CatalogInstaller>,
    replacement: Mutex<Option<CatalogReplacement>>,
    bad_signature: AtomicBool,
    fail_download: AtomicBool,
    hold_download: AtomicBool,
    release_download: Notify,
    hold_after_first: AtomicBool,
    continue_download: Notify,
    change_revision: AtomicBool,
    reject_query: AtomicBool,
    force_rule: Mutex<CatalogForceRule>,
    force_build: Mutex<(String, String)>,
    force_requests: AtomicUsize,
    archive_requests: AtomicUsize,
}

#[derive(Clone, Copy)]
enum CatalogForceRule {
    Package,
    Replacement,
    InvalidSignatureUrl,
    NoTarget,
    Deadline,
    #[cfg(unix)]
    Active,
    #[cfg(unix)]
    Timed(&'static str),
}

impl CatalogState {
    fn archive_offer(&self, catalog: SocketAddr) -> Value {
        json!({
            "downloadUrl": format!("http://{catalog}/native.zip?token=catalog-only"),
            "signatureUrl": format!("http://{catalog}/native.zip.sig?token=signature-only"),
            "packageVersion": self.catalog_version,
            "packageType": self.package_type,
            "commitId": if self.change_revision.load(Ordering::SeqCst) {
                "ddddddd"
            } else if self.installer.is_some() {
                "ccccccc"
            } else {
                "aaaaaaa"
            },
            "sha256": self.digest,
        })
    }
}

#[derive(Clone)]
struct CatalogInstaller {
    bytes: Bytes,
    package_type: String,
    asset: &'static str,
    signature: Option<[u8; 64]>,
}

struct CatalogReplacement {
    version: &'static str,
    archive: Bytes,
    signature: [u8; 64],
}

impl Fixture {
    async fn new(catalog_version: &str, archive_version: &str) -> Self {
        Self::with_catalog(
            catalog_version,
            archive_version,
            "Test-corefull".into(),
            None,
        )
        .await
    }

    async fn with_catalog(
        catalog_version: &str,
        archive_version: &str,
        package_type: String,
        installer: Option<CatalogInstaller>,
    ) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().canonicalize().unwrap();
        let (archive, signature, public_key) = signed_archive(archive_version);
        let state = Arc::new(CatalogState {
            digest: hex::encode(Sha256::digest(&archive)),
            archive,
            signature,
            public_key,
            catalog_version: catalog_version.into(),
            package_type,
            installer,
            replacement: Mutex::new(None),
            bad_signature: AtomicBool::new(false),
            fail_download: AtomicBool::new(false),
            hold_download: AtomicBool::new(false),
            release_download: Notify::new(),
            hold_after_first: AtomicBool::new(false),
            continue_download: Notify::new(),
            change_revision: AtomicBool::new(false),
            reject_query: AtomicBool::new(false),
            force_rule: Mutex::new(CatalogForceRule::Package),
            force_build: Mutex::default(),
            force_requests: AtomicUsize::new(0),
            archive_requests: AtomicUsize::new(0),
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let catalog = listener.local_addr().unwrap();
        let router = Router::new()
            .route("/force", get({
                let state = state.clone();
                move |Query(query): Query<BTreeMap<String, String>>| async move {
                    *state.force_build.lock().unwrap() =
                        (query["commitId"].clone(), query["buildTime"].clone());
                    state.force_requests.fetch_add(1, Ordering::SeqCst);
                    if state.reject_query.load(Ordering::SeqCst) {
                        return StatusCode::SERVICE_UNAVAILABLE.into_response();
                    }
                    let rule = *state.force_rule.lock().unwrap();
                    let response = match rule {
                        CatalogForceRule::Package | CatalogForceRule::InvalidSignatureUrl => {
                            let mut package = state.archive_offer(catalog);
                            package["data"] = package["downloadUrl"].take();
                            if matches!(rule, CatalogForceRule::InvalidSignatureUrl) {
                                package["signatureUrl"] = json!("not-a-url");
                            }
                            package
                        }
                        CatalogForceRule::Replacement => {
                            let replacement = state.replacement.lock().unwrap();
                            let replacement = replacement.as_ref().unwrap();
                            json!({
                                "data": format!("http://{catalog}/replacement.zip"),
                                "packageVersion": replacement.version,
                                "packageType": state.package_type,
                                "commitId": REVISION,
                                "sha256": hex::encode(Sha256::digest(&replacement.archive)),
                            })
                        }
                        #[cfg(unix)]
                        CatalogForceRule::Timed(build_time) => {
                            let mut package = state.archive_offer(catalog);
                            package["data"] = package["downloadUrl"].take();
                            package["buildTime"] = json!(build_time);
                            package
                        }
                        CatalogForceRule::NoTarget => json!({"code": 200, "data": null}),
                        CatalogForceRule::Deadline => json!({"code": 200, "data": "2099-01-01 00:00:00"}),
                        #[cfg(unix)]
                        CatalogForceRule::Active => json!({
                            "data": format!("http://{catalog}/native.zip"),
                            "packageVersion": query["packageVersion"],
                            "commitId": query.get("commitId").filter(|commit| !commit.is_empty()),
                            "packageType": query["packageType"],
                        }),
                    };
                    Json(response).into_response()
                }
            }))
            .route("/latest", get({
                let state = state.clone();
                move || async move {
                    let mut data = vec![state.archive_offer(catalog)];
                    data.extend(state.installer.iter().map(|installer| json!({
                        "packageVersion": state.catalog_version,
                        "packageType": installer.package_type,
                        "downloadUrl": format!("http://{catalog}/{}?token=installer", installer.asset),
                        "signatureUrl": installer.signature.map(|_| format!("http://{catalog}/legacy-signature?token=cover")),
                        "sha256": hex::encode(Sha256::digest(&installer.bytes)),
                    })));
                    Json(json!({ "data": data }))
                }
            }))
            .route("/{installer}", get({
                let state = state.clone();
                move |axum::extract::Path(installer): axum::extract::Path<String>| async move {
                    state.installer.as_ref().filter(|entry| entry.asset == installer).map_or_else(
                        || StatusCode::NOT_FOUND.into_response(),
                        |entry| entry.bytes.clone().into_response(),
                    )
                }
            }))
            .route("/legacy-signature", get({
                let state = state.clone();
                move || async move {
                    state.installer.as_ref().and_then(|entry| entry.signature).map_or_else(
                        || StatusCode::NOT_FOUND.into_response(),
                        |signature| signature.to_vec().into_response(),
                    )
                }
            }))
            .route("/native.zip", get({
                let state = state.clone();
                move |headers: HeaderMap| async move {
                    assert_no_rollout_headers(&headers);
                    state.archive_requests.fetch_add(1, Ordering::SeqCst);
                    if state.fail_download.load(Ordering::SeqCst) {
                        return StatusCode::SERVICE_UNAVAILABLE.into_response();
                    }
                    if state.hold_download.load(Ordering::SeqCst) {
                        state.release_download.notified().await;
                    }
                    let size = state.archive.len();
                    let chunks = futures_util::stream::unfold((state.archive.clone(), 0), {
                        let state = state.clone();
                        move |(bytes, start)| {
                        let state = state.clone();
                        async move {
                        if start == bytes.len() {
                            return None;
                        }
                        if start > 0 && state.hold_after_first.swap(false, Ordering::SeqCst) {
                            state.continue_download.notified().await;
                        }
                        let end = (start + 8192).min(bytes.len());
                        sleep(Duration::from_millis(23)).await;
                        Some((Ok::<_, io::Error>(bytes.slice(start..end)), (bytes, end)))
                        }
                        }
                    });
                    Response::builder()
                        .header(header::CONTENT_LENGTH, size)
                        .body(Body::from_stream(chunks)).unwrap()
                }
            }))
            .route("/native.zip.sig", get({
                let state = state.clone();
                move |headers: HeaderMap| async move {
                    assert_no_rollout_headers(&headers);
                    let mut signature = state.signature;
                    if state.bad_signature.load(Ordering::SeqCst) {
                        signature[0] ^= 1;
                    }
                    signature.to_vec()
                }
            }))
            .route("/replacement.zip", get({
                let state = state.clone();
                move || async move {
                    state.archive_requests.fetch_add(1, Ordering::SeqCst);
                    state.replacement.lock().unwrap().as_ref().unwrap().archive.clone()
                }
            }))
            .route("/replacement.zip.sig", get({
                let state = state.clone();
                move || async move {
                    state.replacement.lock().unwrap().as_ref().unwrap().signature.to_vec()
                }
            }));
        let backend = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self {
            _temp: temp,
            root: path.join("install"),
            data: path.join("service"),
            catalog,
            state,
            backend,
        }
    }

    fn install(&self) -> ReleaseInstall {
        ReleaseInstall::open(&self.root).unwrap()
    }

    #[cfg(unix)]
    fn stage_archive(&self, version: &str) {
        let (archive, signature, public_key) = signed_archive(version);
        assert_eq!(
            self.install()
                .prepare(archive.as_ref(), &signature, &public_key, None, None)
                .unwrap(),
            PrepareOutcome::Staged
        );
    }

    async fn wait_for_silent_stage(&self) -> Value {
        let path = self.root.join("updates/just-staged.json");
        timeout(Duration::from_secs(8), async {
            while !path.is_file() {
                sleep(Duration::from_millis(30)).await;
            }
        })
        .await
        .unwrap();
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    fn silent_failures(&self) -> Value {
        serde_json::from_slice(
            &fs::read(self.root.join("updates/silent-update-failures.json")).unwrap(),
        )
        .unwrap()
    }

    async fn wait_for_archive_request(&self) {
        timeout(Duration::from_secs(5), async {
            while self.state.archive_requests.load(Ordering::SeqCst) == 0 {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the selected archive request must be in flight");
    }

    async fn start(&self, interval_ms: u64) -> Server {
        self.start_with_launcher(0, interval_ms, false).await
    }

    async fn start_with_launcher(
        &self,
        initial_ms: u64,
        interval_ms: u64,
        managed: bool,
    ) -> Server {
        let mut command = Command::new(env!("CARGO_BIN_EXE_codeagent"));
        command
            .args(["--data-dir"])
            .arg(&self.data)
            .args(["--bind", "127.0.0.1:0"])
            .env("CODEAGENT_BEARER_TOKEN", TOKEN)
            .env("CODEAGENT_RELEASE_ROOT", &self.root)
            .env(
                "CODEAGENT_RELEASE_PUBLIC_KEY",
                hex::encode(self.state.public_key),
            )
            .env_remove("CODEAGENT_RELEASE_LAUNCHER")
            .env("CODEAGENT_UPDATE_PACKAGE_TYPE", &self.state.package_type)
            .env("CODEAGENT_BUILD_COMMIT", "runtime-override")
            .env("CODEAGENT_BUILD_TIME", "2000-01-01T00:00:00Z")
            .env("CODEAGENT_PR_BUILD_COMMIT", "runtime-pr-override")
            .env("CODEAGENT_PR_BUILD_TIME", "2000-01-02T00:00:00Z")
            .env("CODEAGENT3_ENTRYPOINT", "cli3.x")
            .env(
                "CODEAGENT3_SILENT_UPDATE_INITIAL_DELAY_MS",
                initial_ms.to_string(),
            )
            .env(
                "CODEAGENT3_SILENT_UPDATE_INTERVAL_MS",
                interval_ms.to_string(),
            )
            .env(
                "ENTERPRISE_ENDPOINT_PACKAGE_CHECK_UPDATE",
                format!("http://{}/force", self.catalog),
            )
            .env_remove("ENTERPRISE_ENDPOINT_PACKAGE_QUERY_LATEST")
            .env_remove("ENTERPRISE_ENDPOINT_PACKAGE_CHECK_VERSION_ACCESS");
        if managed {
            command.env("CODEAGENT_RELEASE_LAUNCHER", "1");
        }
        if self.state.installer.is_some()
            || !matches!(
                *self.state.force_rule.lock().unwrap(),
                CatalogForceRule::Package
            )
        {
            command.env(
                "ENTERPRISE_ENDPOINT_PACKAGE_QUERY_LATEST",
                format!("http://{}/latest", self.catalog),
            );
        }
        let mut child = command
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let address = timeout(Duration::from_secs(10), async {
            loop {
                let line = lines
                    .next_line()
                    .await
                    .unwrap()
                    .expect("Core exited before binding");
                if let Some(address) = line.strip_prefix("CodeAgent listening on http://") {
                    break address.parse::<SocketAddr>().unwrap();
                }
            }
        })
        .await
        .unwrap();
        let stdout =
            tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
        let client = UpdateClient::connect(address).await;
        Server {
            child,
            stdout,
            client,
            address,
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.backend.abort();
    }
}

fn assert_no_rollout_headers(headers: &HeaderMap) {
    assert!(!headers.contains_key("x-agent-client-version"));
    assert!(!headers.contains_key("x-agent-user-account"));
    assert!(!headers.contains_key("x-agent-user-department"));
}

struct Server {
    child: Child,
    stdout: JoinHandle<()>,
    client: UpdateClient,
    address: SocketAddr,
}

impl Server {
    async fn stop(mut self) {
        let mut socket = TcpStream::connect(self.address).await.unwrap();
        let body = r#"{"confirm":true}"#;
        let request = format!(
            "POST /api/v1/status/stop HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            self.address,
            body.len()
        );
        socket.write_all(request.as_bytes()).await.unwrap();
        let mut response = String::new();
        timeout(Duration::from_secs(8), socket.read_to_string(&mut response))
            .await
            .unwrap()
            .unwrap();
        assert!(response.starts_with("HTTP/1.1 202 "), "{response}");
        let result = timeout(Duration::from_secs(8), self.child.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(result.success(), "Core exit: {result}");
        self.stdout.await.unwrap();
    }
}

// Open the response eagerly, so tests can hold a live stream while issuing a second request.
struct UpdateClient(FetchClient);

type Rejection = (StatusCode, Value);

impl UpdateClient {
    fn options(address: SocketAddr) -> ClientOptions {
        let mut options = ClientOptions::new(format!("http://{address}"), "fixture", "fixture");
        options.auth_token = Some(TOKEN.to_owned());
        options.timeout = Some(Duration::from_secs(20));
        options
    }

    async fn connect(address: SocketAddr) -> Self {
        Self(
            v2::create_code_agent_client_fetch(Self::options(address))
                .await
                .unwrap(),
        )
    }

    async fn has_feature(&self, address: SocketAddr, expected: &str) -> bool {
        let v1 = v1::create_code_agent_client_fetch(Self::options(address))
            .await
            .unwrap();
        let response = Self::success(v1.get("/capabilities", None, None).await.unwrap())
            .await
            .unwrap();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let capabilities: Value = serde_json::from_slice(&body).unwrap();
        capabilities["features"]
            .as_array()
            .unwrap()
            .iter()
            .any(|feature| feature == expected)
    }

    async fn check_update(&self) -> Result<UpdateCheck, Rejection> {
        let response = self
            .0
            .get(CHECK_PATH.strip_prefix("/api/v2").unwrap(), None, None)
            .await
            .unwrap();
        Self::json(response).await
    }

    async fn apply_update(&self, request: &ApplyRequest) -> Result<UpdateStream, Rejection> {
        self.stream(PREPARE_PATH, Some(json!(request))).await
    }

    async fn prepare_update(&self) -> Result<UpdateStream, Rejection> {
        self.stream(PREPARE_PATH, None).await
    }

    async fn download_update(&self, request: &DownloadRequest) -> Result<UpdateStream, Rejection> {
        self.stream(DOWNLOAD_PATH, Some(json!(request))).await
    }

    async fn install_update(&self, request: &InstallRequest) -> Result<InstallResult, Rejection> {
        let path = INSTALL_PATH.strip_prefix("/api/v2").unwrap();
        let response = self
            .0
            .post(path, None, Some(&json!(request)))
            .await
            .unwrap();
        Self::json(response).await
    }

    async fn stream(&self, path: &str, body: Option<Value>) -> Result<UpdateStream, Rejection> {
        let path = path.strip_prefix("/api/v2").unwrap();
        let response = Self::success(self.0.post(path, None, body.as_ref()).await.unwrap()).await?;
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "text/event-stream"
        );
        Ok(UpdateStream {
            body: response.into_body(),
            pending: Vec::new(),
            complete: false,
        })
    }

    async fn json<T: serde::de::DeserializeOwned>(
        response: axum::http::Response<TransportBody>,
    ) -> Result<T, Rejection> {
        let response = Self::success(response).await?;
        let body = response.into_body().collect().await.unwrap().to_bytes();
        Ok(serde_json::from_slice(&body).unwrap())
    }

    async fn success(
        response: axum::http::Response<TransportBody>,
    ) -> Result<axum::http::Response<TransportBody>, Rejection> {
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let body = response.into_body().collect().await.unwrap().to_bytes();
        Err((status, serde_json::from_slice(&body).unwrap_or(Value::Null)))
    }
}

// Core emits one JSON data line per update frame. Frame boundaries can split an HTTP chunk.
struct UpdateStream {
    body: TransportBody,
    pending: Vec<u8>,
    complete: bool,
}

impl UpdateStream {
    async fn next_frame(&mut self) -> Option<UpdateFrame> {
        if self.complete {
            return None;
        }
        loop {
            if let Some(end) = self.pending.iter().position(|byte| *byte == b'\n') {
                let line = self.pending.drain(..=end).collect::<Vec<_>>();
                if let Some(data) = line.strip_prefix(b"data:") {
                    let frame = serde_json::from_slice(data).unwrap();
                    self.complete = matches!(frame, UpdateFrame::Complete { .. });
                    return Some(frame);
                }
            } else {
                let frame = self
                    .body
                    .frame()
                    .await
                    .expect("update stream closed before completion")
                    .unwrap();
                if let Ok(bytes) = frame.into_data() {
                    self.pending.extend_from_slice(&bytes);
                }
            }
        }
    }
}

async fn read_frames(mut stream: UpdateStream) -> Vec<UpdateFrame> {
    timeout(Duration::from_secs(10), async {
        let mut frames = Vec::new();
        while let Some(frame) = stream.next_frame().await {
            frames.push(frame);
        }
        assert!(
            frames
                .iter()
                .filter(|frame| matches!(frame, UpdateFrame::Complete { .. }))
                .count()
                == 1
        );
        frames
    })
    .await
    .unwrap()
}

fn assert_failure(frames: &[UpdateFrame], code: &str) {
    assert!(
        matches!(frames.last().unwrap(), UpdateFrame::Complete {
        success: false, error_code: Some(actual), ..
    } if actual == code),
        "{frames:?}"
    );
}

fn fixture_signing_key() -> SigningKey {
    SigningKey::from_bytes(&[0x28; 32])
}

fn signed_archive(version: &str) -> (Bytes, [u8; 64], [u8; 32]) {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    // The production packager sets create_system = 3 on every platform.
    let regular = SimpleFileOptions::default()
        .system(zip::System::Unix)
        .compression_method(CompressionMethod::Stored)
        .unix_permissions(0o644);
    let mut files = BTreeMap::new();
    for name in [
        "Cargo.lock",
        "config/default.yaml",
        "config/plugin-trust-roots.json",
        "docs/operations-and-delivery.md",
        "migrations/001_init.sql",
        "proto/codeagent/v1/descriptor.pb",
        "proto/codeagent/v1/descriptor.sha256",
        "proto/codeagent/v1/worker/worker.proto",
        "schemas/codeagent/v1/common/EventEnvelope.schema.json",
    ] {
        let content = b"test-only";
        zip.start_file(name, regular).unwrap();
        zip.write_all(content).unwrap();
        files.insert(name.to_owned(), hex::encode(Sha256::digest(content)));
    }
    let binary = format!("bin/codeagent{}", std::env::consts::EXE_SUFFIX);
    let content: &[u8] = if cfg!(unix) {
        b"#!/bin/sh\nexit 0\n"
    } else {
        &[1; 65_536]
    };
    zip.start_file(&binary, regular.unix_permissions(0o755))
        .unwrap();
    zip.write_all(content).unwrap();
    files.insert(binary, hex::encode(Sha256::digest(content)));
    zip.start_file("release.json", regular).unwrap();
    serde_json::to_writer(
        &mut zip,
        &json!({
            "format_version": 2, "target": native_target(), "version":version,"revision":REVISION,
            "source_dirty":false,"rustc":"rustc test","files":files
        }),
    )
    .unwrap();
    let archive = zip.finish().unwrap().into_inner();
    let key = fixture_signing_key();
    let message = [
        b"codeagent.release-zip.v1\0".as_ref(),
        Sha256::digest(&archive).as_ref(),
    ]
    .concat();
    let signature = key.sign(&message).to_bytes();
    (
        Bytes::from(archive),
        signature,
        key.verifying_key().to_bytes(),
    )
}
