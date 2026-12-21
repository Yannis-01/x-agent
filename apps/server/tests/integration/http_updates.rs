#[path = "http_updates/online.rs"]
mod online;

use axum::{
    Json, Router,
    extract::Query,
    http::{HeaderMap, StatusCode},
    routing::get,
};
use codeagent_plugin_updates_and_operations::ReleaseQueryConfig;
use core_bootstrap::LocalService;
use identity_and_credentials_contracts::services::{
    AuthenticatedUserProfile, AuthenticatedUserProfilePublisher,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{Notify, oneshot},
    time::timeout,
};
use updates_and_operations_contracts::wire::{
    CHECK_PATH, CHECK_VERSION_ACCESS_PATH, UpdateCheck, UpdateKind, VersionAccessResponse,
};

const TOKEN: &str = "update-operator-fixture";

#[tokio::test]
async fn release_metadata_uses_only_the_current_complete_authenticated_profile() {
    use axum::extract::Path;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let catalog = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let first_force = Arc::new(Notify::new());
    let old_access_started = Arc::new(Notify::new());
    let old_access_release = Arc::new(Notify::new());
    let app = Router::new().route(
        "/{endpoint}",
        get({
            let requests = requests.clone();
            let first_force = first_force.clone();
            let old_access_started = old_access_started.clone();
            let old_access_release = old_access_release.clone();
            move |Path(endpoint): Path<String>, headers: HeaderMap| async move {
                let version = if headers
                    .get("x-agent-user-department")
                    .is_some_and(|value| value == "engineering")
                {
                    "3.3.0"
                } else {
                    "3.2.0"
                };
                let old_access = headers
                    .get("x-agent-user-account")
                    .is_some_and(|value| value == "sample-slow");
                requests.lock().unwrap().push((endpoint.clone(), headers));
                Json(match endpoint.as_str() {
                    "force" => {
                        first_force.notify_one();
                        json!({"code":200,"data":null})
                    }
                    "latest" => json!({"data":[package(
                        version, "Windows-corefull", "stable", "2026-11-25T00:00:00Z"
                    )]}),
                    "access" if old_access => {
                        old_access_started.notify_one();
                        old_access_release.notified().await;
                        json!({"code":200,"data":{"allowed":false}})
                    }
                    "access" => json!({"code":200,"data":{"allowed":true}}),
                    _ => unreachable!(),
                })
            }
        }),
    );
    let backend = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let profile = Arc::new(AuthenticatedUserProfilePublisher::default());
    let dir = tempfile::tempdir().unwrap();
    let service = LocalService::open(
        &dir.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        TOKEN,
    )
    .await
    .unwrap()
    .with_authenticated_user_profile(profile.clone())
    .with_release_query(ReleaseQueryConfig {
        force_endpoint: Some(format!("http://{catalog}/force").parse().unwrap()),
        access_endpoint: Some(format!("http://{catalog}/access").parse().unwrap()),
        ..settings(catalog)
    });
    let address = service.local_addr().unwrap();
    let (stop, signal) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = signal.await;
    }));

    timeout(Duration::from_secs(5), first_force.notified())
        .await
        .unwrap();
    {
        let mut seen = requests.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].0, "force");
        assert_release_query_headers(&seen.remove(0).1, "3.0.0");
    }

    profile.publish(Some(AuthenticatedUserProfile {
        account: "sample-slow".into(),
        department: "engineering".into(),
    }));
    let access = tokio::spawn(get_response(address, CHECK_VERSION_ACCESS_PATH, true));
    timeout(Duration::from_secs(5), old_access_started.notified())
        .await
        .unwrap();
    profile.publish(Some(AuthenticatedUserProfile {
        account: "sample-b".into(),
        department: "finance".into(),
    }));
    let (status, _, body) = timeout(Duration::from_secs(2), access)
        .await
        .unwrap()
        .unwrap();
    old_access_release.notify_one();
    assert_eq!(status, 200, "{body}");
    let response: VersionAccessResponse = serde_json::from_str(&body).unwrap();
    assert!(response.data.allowed);
    {
        let mut seen = requests.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].0, "access");
        assert_eq!(seen[0].1["x-agent-user-account"], "sample-slow");
        assert_eq!(seen[1].0, "access");
        assert_eq!(seen[1].1["x-agent-user-account"], "sample-b");
        seen.clear();
    }

    for (publication, expected, version) in [
        (
            Some(("sample-a", "engineering")),
            Some(("sample-a", "engineering")),
            "3.3.0",
        ),
        (
            Some(("sample-b", "finance")),
            Some(("sample-b", "finance")),
            "3.2.0",
        ),
        (Some(("sample-b", "")), None, "3.2.0"),
        (Some(("sample-b\r\ninvalid", "finance")), None, "3.2.0"),
        (None, None, "3.2.0"),
    ] {
        profile.publish(
            publication.map(|(account, department)| AuthenticatedUserProfile {
                account: account.into(),
                department: department.into(),
            }),
        );
        let (status, _, body) = get_response(address, CHECK_PATH, true).await;
        assert_eq!(status, 200, "{body}");
        let check: UpdateCheck = serde_json::from_str(&body).unwrap();
        assert_eq!(check.offer.unwrap().package.package_version, version);
        assert_eq!(
            get_response(address, CHECK_VERSION_ACCESS_PATH, true)
                .await
                .0,
            200
        );

        let mut seen = requests.lock().unwrap();
        assert_eq!(
            seen.iter()
                .map(|(route, _)| route.as_str())
                .collect::<Vec<_>>(),
            ["force", "latest", "access"]
        );
        for (_, headers) in seen.drain(..) {
            if let Some((account, department)) = expected {
                assert_eq!(headers["x-agent-client-version"], "3.0.0");
                assert_eq!(headers["x-agent-user-account"], account);
                assert_eq!(headers["x-agent-user-department"], department);
            } else {
                assert_release_query_headers(&headers, "3.0.0");
            }
        }
    }

    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), running)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    backend.abort();
}

#[tokio::test]
async fn update_routes_honor_forced_downgrade_and_require_authentication() {
    let (catalog, backend) = catalog().await;
    let config = ReleaseQueryConfig {
        disable_update: true,
        build_time: Some("2026-11-25T00:00:00Z".into()),
        force_endpoint: Some(format!("http://{catalog}/force").parse().unwrap()),
        latest_endpoint: Some(format!("http://{catalog}/never").parse().unwrap()),
        ..settings(catalog)
    };
    let dir = tempfile::tempdir().unwrap();
    let service = LocalService::open(
        &dir.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        TOKEN,
    )
    .await
    .unwrap()
    .with_release_query(config);
    let addr = service.local_addr().unwrap();
    let (stop, signal) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = signal.await;
    }));

    assert_eq!(get_response(addr, CHECK_PATH, false).await.0, 401);
    let (status, headers, data) = get_response(addr, CHECK_PATH, true).await;
    assert_eq!(status, 200);
    assert!(headers.contains("cache-control: no-store"));
    let body: Value = serde_json::from_str(&data).unwrap();
    assert_eq!(body["version"], "1.0.0");
    assert_eq!(body["download_url"], "https://releases.example/test.zip");
    assert_eq!(body["force"], true);
    assert_eq!(body["gray_group"], "enterprise-preview");
    assert_eq!(body["release_notes"], "Required rollout");
    let check = serde_json::from_value::<UpdateCheck>(body).unwrap();
    assert_eq!(check.update.unwrap().force, Some(true));
    let offer = check.offer.unwrap();
    assert_eq!(offer.kind, UpdateKind::Forced);
    assert_eq!(offer.package.package_version, "1.0.0");
    assert_eq!(offer.package.commit_id.as_deref(), Some("earlier"));

    let force_only = format!("{CHECK_PATH}?forceOnly=true");
    assert_eq!(get_response(addr, &force_only, false).await.0, 401);
    let (status, _, data) = get_response(addr, &force_only, true).await;
    assert_eq!(status, 200);
    let only: UpdateCheck = serde_json::from_str(&data).unwrap();
    assert_eq!(only.offer.as_ref(), Some(&offer));

    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), running)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    backend.abort();
}

#[tokio::test]
async fn force_only_check_never_consults_the_ordinary_catalog() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let catalog = listener.local_addr().unwrap();
    let ordinary_requests = Arc::new(AtomicUsize::new(0));
    let routes = Router::new()
        .route("/force", get(|| async { Json(json!({"data":null})) }))
        .route("/latest", get({
            let requests = Arc::clone(&ordinary_requests);
            move || async move {
                requests.fetch_add(1, Ordering::SeqCst);
                Json(json!({"data":[package("3.2.0", "Windows-corefull", "stable", "2026-11-25T00:00:00Z")]}))
            }
        }));
    let backend = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let service = LocalService::open(
        &dir.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        TOKEN,
    )
    .await
    .unwrap()
    .with_release_query(ReleaseQueryConfig {
        force_endpoint: Some(format!("http://{catalog}/force").parse().unwrap()),
        ..settings(catalog)
    });
    let addr = service.local_addr().unwrap();
    let (stop, signal) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = signal.await;
    }));

    let only = format!("{CHECK_PATH}?forceOnly=true");
    let (status, _, body) = get_response(addr, &only, true).await;
    assert_eq!(status, 200, "{body}");
    let checked: UpdateCheck = serde_json::from_str(&body).unwrap();
    assert!(checked.force_update_cleared);
    assert!(checked.offer.is_none() && checked.offer_id.is_none());
    assert_eq!(ordinary_requests.load(Ordering::SeqCst), 0);

    let (status, _, body) = get_response(addr, CHECK_PATH, true).await;
    assert_eq!(status, 200, "{body}");
    let checked: UpdateCheck = serde_json::from_str(&body).unwrap();
    assert_eq!(checked.offer.unwrap().kind, UpdateKind::Available);
    assert_eq!(ordinary_requests.load(Ordering::SeqCst), 1);

    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), running)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    backend.abort();
}

#[tokio::test]
async fn stale_forced_rebuild_falls_through_to_the_regular_catalog() {
    let (catalog, backend) = catalog().await;
    let config = ReleaseQueryConfig {
        build_time: Some("2026-11-25T00:00:00Z".into()),
        force_endpoint: Some(format!("http://{catalog}/stale-force").parse().unwrap()),
        ..settings(catalog)
    };
    let dir = tempfile::tempdir().unwrap();
    let service = LocalService::open(
        &dir.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        TOKEN,
    )
    .await
    .unwrap()
    .with_release_query(config);
    let addr = service.local_addr().unwrap();
    let (stop, signal) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = signal.await;
    }));

    let (status, _, data) = get_response(addr, CHECK_PATH, true).await;
    assert_eq!(status, 200);
    let check: UpdateCheck = serde_json::from_str(&data).unwrap();
    assert!(check.force_update_cleared);
    let offer = check.offer.unwrap();
    assert_eq!(offer.kind, UpdateKind::Available);
    assert_eq!(offer.package.package_version, "3.2.0");

    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), running)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    backend.abort();
}

#[tokio::test]
async fn startup_force_is_queried_without_online_installation_and_reused_for_the_first_check() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let catalog = listener.local_addr().unwrap();
    let requested = Arc::new(Notify::new());
    let respond = Arc::new(Notify::new());
    let count = Arc::new(AtomicUsize::new(0));
    let router = Router::new().route(
        "/force",
        get({
            let (requested, respond, count) = (requested.clone(), respond.clone(), count.clone());
            move || async move {
                let request = count.fetch_add(1, Ordering::SeqCst);
                let version = if request == 0 {
                    requested.notify_one();
                    respond.notified().await;
                    "1.0.0"
                } else {
                    "1.1.0"
                };
                Json(json!({
                    "data": "https://releases.example/test.zip",
                    "packageVersion": version,
                    "commitId": "bbbbbbb",
                }))
            }
        }),
    );
    let backend = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let service = LocalService::open(
        &dir.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        TOKEN,
    )
    .await
    .unwrap()
    .with_release_query(ReleaseQueryConfig {
        disable_update: true,
        force_endpoint: Some(format!("http://{catalog}/force").parse().unwrap()),
        ..settings(catalog)
    });
    let addr = service.local_addr().unwrap();
    let (stop, signal) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = signal.await;
    }));

    timeout(Duration::from_secs(3), requested.notified())
        .await
        .expect("Core must query the force rule without any client request");
    let (health, _, _) = timeout(Duration::from_secs(2), get_response(addr, "/health", false))
        .await
        .expect("The force query must not block the service from starting");
    assert_eq!(health, 200);
    respond.notify_one();
    for (expected_version, expected_queries) in [("1.0.0", 1), ("1.1.0", 2)] {
        let (status, _, data) = get_response(addr, CHECK_PATH, true).await;
        assert_eq!(status, 200, "{data}");
        let offer = serde_json::from_str::<UpdateCheck>(&data)
            .unwrap()
            .offer
            .unwrap();
        assert_eq!(offer.kind, UpdateKind::Forced);
        assert_eq!(offer.package.package_version, expected_version);
        assert_eq!(count.load(Ordering::SeqCst), expected_queries);
    }

    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), running)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    backend.abort();
}

#[tokio::test]
async fn update_routes_select_platform_offer_and_distinguish_access_denials_from_outages() {
    let (catalog, backend) = catalog().await;
    let dir = tempfile::tempdir().unwrap();
    for (version, access_path, allowed) in [
        ("3.0.0", "/access", true),
        ("3.1.0", "/access", false),
        ("unparseable", "/access", false),
        ("3.1.0", "/unavailable", true),
    ] {
        let config = ReleaseQueryConfig {
            version: version.into(),
            access_endpoint: Some(format!("http://{catalog}{access_path}").parse().unwrap()),
            ..settings(catalog)
        };
        let startup = config.check_startup_access().await;
        assert_eq!(startup.accessible, allowed);
        if allowed {
            assert!(startup.denied_reason.is_none());
            assert!(startup.required_upgrade_version.is_none());
            assert!(startup.rollback_package.is_none());
        } else {
            assert_eq!(startup.denied_reason.as_deref(), Some("outside rollout"));
            assert_eq!(startup.required_upgrade_version.as_deref(), Some("3.0.0"));
            let rollback = startup.rollback_package.unwrap();
            assert_eq!(rollback.version, "3.0.0");
            assert_eq!(rollback.package_type, "Windows-corefull");
            assert_eq!(rollback.download_url, "https://releases.example/test.zip");
        }
        let data_dir = tempfile::tempdir_in(dir.path()).unwrap();
        let service = LocalService::open(
            &data_dir.path().canonicalize().unwrap(),
            "127.0.0.1:0".parse().unwrap(),
            TOKEN,
        )
        .await
        .unwrap()
        .with_release_query(config);
        let addr = service.local_addr().unwrap();
        let (stop, signal) = oneshot::channel();
        let running = tokio::spawn(service.serve_until(async {
            let _ = signal.await;
        }));

        let (status, _, data) = get_response(addr, CHECK_VERSION_ACCESS_PATH, true).await;
        assert_eq!(status, 200);
        let result = serde_json::from_str::<VersionAccessResponse>(&data).unwrap();
        assert_eq!(result.code, 200);
        assert_eq!(
            result.data.current_version.as_deref(),
            (access_path != "/unavailable").then_some(version)
        );
        assert_eq!(
            result.data.allowed, allowed,
            "version {version} via {access_path}"
        );
        if access_path == "/unavailable" {
            assert!(result.data.latest_packages.is_none());
        }
        if allowed {
            assert!(result.data.rollback_package.is_none());
        } else {
            let rollback = result.data.rollback_package.unwrap();
            assert_eq!(rollback.package_version, "3.0.0");
            assert_eq!(rollback.package_type, "Windows-corefull");
            assert_eq!(rollback.download_url, "https://releases.example/test.zip");
        }
        if version == "3.0.0" {
            let (status, _, data) = get_response(addr, CHECK_PATH, true).await;
            assert_eq!(status, 200);
            let check = serde_json::from_str::<UpdateCheck>(&data).unwrap();
            let update = check.update.unwrap();
            assert_eq!(update.version, "3.2.0");
            assert_eq!(update.force, Some(false));
            let offer = check.offer.unwrap();
            assert_eq!(offer.kind, UpdateKind::Available);
            assert_eq!(offer.package.package_version, "3.2.0");
            assert_eq!(offer.package.tag.as_deref(), Some("stable"));
            assert_eq!(offer.package.package_type, "Windows-corefull");
        }

        stop.send(()).unwrap();
        timeout(Duration::from_secs(5), running)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
    backend.abort();
}

#[tokio::test]
async fn catalog_outage_is_no_update_and_query_timeout_is_reported() {
    let (catalog, backend) = catalog().await;
    for (path, expected_status) in [("/unavailable", 200), ("/timeout", 504)] {
        let dir = tempfile::tempdir().unwrap();
        let service = LocalService::open(
            &dir.path().canonicalize().unwrap(),
            "127.0.0.1:0".parse().unwrap(),
            TOKEN,
        )
        .await
        .unwrap()
        .with_release_query(ReleaseQueryConfig {
            latest_endpoint: Some(format!("http://{catalog}{path}").parse().unwrap()),
            ..settings(catalog)
        });
        let addr = service.local_addr().unwrap();
        let (stop, signal) = oneshot::channel();
        let running = tokio::spawn(service.serve_until(async {
            let _ = signal.await;
        }));
        let (status, _, body) = get_response(addr, CHECK_PATH, true).await;
        assert_eq!(status, expected_status, "{body}");
        if status == 200 {
            let check: UpdateCheck = serde_json::from_str(&body).unwrap();
            assert!(check.update.is_none());
            assert!(check.offer.is_none());
            assert!(!check.force_update_cleared);
        } else {
            let body: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(body["error"]["error_code"], "update_timeout");
        }

        stop.send(()).unwrap();
        timeout(Duration::from_secs(5), running)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
    backend.abort();
}

#[tokio::test]
async fn forced_clearance_survives_ordinary_outage_but_ambiguous_force_does_not_clear() {
    let (catalog, backend) = catalog().await;
    for (force, latest, cleared) in [
        ("clear-force", "catalog-timeout", true),
        ("blank-force", "unavailable", true),
        ("disabled-force", "unavailable", true),
        ("incomplete-force", "unavailable", false),
        ("failed-force", "unavailable", false),
        ("unavailable", "unavailable", false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let service = LocalService::open(
            &dir.path().canonicalize().unwrap(),
            "127.0.0.1:0".parse().unwrap(),
            TOKEN,
        )
        .await
        .unwrap()
        .with_release_query(ReleaseQueryConfig {
            force_endpoint: Some(format!("http://{catalog}/{force}").parse().unwrap()),
            latest_endpoint: Some(format!("http://{catalog}/{latest}").parse().unwrap()),
            ..settings(catalog)
        });
        let addr = service.local_addr().unwrap();
        let (stop, signal) = oneshot::channel();
        let running = tokio::spawn(service.serve_until(async {
            let _ = signal.await;
        }));

        let (status, _, body) = get_response(addr, CHECK_PATH, true).await;
        assert_eq!(status, 200, "{force}: {body}");
        let response: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            response.get("forceUpdateCleared"),
            cleared.then_some(&Value::Bool(true)),
            "{force}"
        );
        let check: UpdateCheck = serde_json::from_value(response).unwrap();
        assert_eq!(check.force_update_cleared, cleared, "{force}");
        assert!(check.offer.is_none());

        stop.send(()).unwrap();
        timeout(Duration::from_secs(5), running)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
    backend.abort();
}

#[tokio::test]
async fn startup_denial_stops_foreground_only_and_managed_startup_checks_local_setup() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let catalog = listener.local_addr().unwrap();
    let access_requests = Arc::new(AtomicUsize::new(0));
    let app = Router::new().route(
        "/access",
        get({
            let requests = Arc::clone(&access_requests);
            move |headers: HeaderMap, Query(query): Query<HashMap<String, String>>| async move {
                requests.fetch_add(1, Ordering::SeqCst);
                assert_release_query_headers(&headers, &query["packageVersion"]);
                Json(json!({"code":200,"data":{"allowed":false,"latestPackages":[
                    package("0.0.1", "Windows-corefull", "stable", "2026-11-25T00:00:00Z")
                ]}}))
            }
        }),
    );
    let backend = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let temp = tempfile::tempdir().unwrap();

    for (name, managed) in [("foreground", false), ("managed", true)] {
        // A missing data directory lets the managed command reach local setup without a vault.
        let data_dir = temp.path().join(name);
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_codeagent"));
        command
            .args(["--data-dir"])
            .arg(&data_dir)
            .arg("--disable-update")
            .env("CODEAGENT3_ENTRYPOINT", "cli3.x")
            .env("CODEAGENT_UPDATE_PACKAGE_TYPE", "Windows-corefull")
            .env(
                "ENTERPRISE_ENDPOINT_PACKAGE_CHECK_VERSION_ACCESS",
                format!("http://{catalog}/access"),
            )
            .env_remove("CODEAGENT_BEARER_TOKEN")
            .env_remove("ENTERPRISE_ENDPOINT_PACKAGE_CHECK_UPDATE")
            .env_remove("ENTERPRISE_ENDPOINT_PACKAGE_QUERY_LATEST")
            .env_remove("CODEAGENT_RELEASE_ROOT")
            .env_remove("CLI_INSTALL_DIR")
            .kill_on_drop(true);
        if managed {
            command.arg("--managed-service");
        }
        let result = timeout(Duration::from_secs(8), command.output())
            .await
            .unwrap()
            .unwrap();
        let details = String::from_utf8_lossy(&result.stderr);
        assert_eq!(
            access_requests.load(Ordering::SeqCst),
            1,
            "{name}: {details}"
        );
        assert_eq!(result.status.success(), !managed, "{name}: {details}");
        if managed {
            assert!(!details.contains("灰度授权"), "{details}");
            let status: Value = serde_json::from_slice(
                &std::fs::read(data_dir.join("service-status.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(status["state"], "StartupFailed");
            assert_eq!(status["reason_code"], "invalid_credential");
        } else {
            assert!(details.contains("灰度授权"));
            assert!(details.contains("可回退到版本 0.0.1"));
            assert!(details.contains("下载地址 https://releases.example/test.zip"));
            assert!(!data_dir.exists());
        }
    }
    backend.abort();
}

fn settings(catalog: SocketAddr) -> ReleaseQueryConfig {
    ReleaseQueryConfig {
        version: "3.0.0".into(),
        commit_id: Some("current".into()),
        build_time: None,
        package_type: "Windows".into(),
        client_type: "cli3.x".into(),
        disable_update: false,
        force_endpoint: None,
        latest_endpoint: Some(format!("http://{catalog}/latest").parse().unwrap()),
        access_endpoint: None,
        online: None,
    }
}

async fn catalog() -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/force", get(|headers: HeaderMap, Query(query): Query<HashMap<String, String>>| async move {
            assert_eq!(query["packageVersion"], "3.0.0");
            assert_release_query_headers(&headers, "3.0.0");
            assert_eq!(query["commitId"], "current");
            assert_eq!(query["buildTime"], "2026-11-25T00:00:00Z");
            Json(json!({
                "data": "https://releases.example/test.zip", "packageVersion": "1.0.0",
                "commitId": "earlier", "buildTime": "2026-11-26T00:00:00Z",
                "grayGroup": "enterprise-preview", "releaseNotes": "Required rollout"
            }))
        }))
        .route("/stale-force", get(|| async {
            Json(json!({
                "data": "https://releases.example/stale.zip", "packageVersion": "3.0.0",
                "commitId": "bbbbbbb", "buildTime": "2026-11-25T08:00:00+08:00"
            }))
        }))
        .route("/latest", get(|headers: HeaderMap, Query(query): Query<HashMap<String, String>>| async move {
            assert_release_query_headers(&headers, &query["version"]);
            Json(json!({"data":[
                package("9.0.0", "Linux_x64", "stable", "2026-11-27T00:00:00Z"),
                package("8.0.0", "Windows", "stable", "2026-11-27T00:00:00Z"),
                package("3.3.0", "Windows-corefull", "gray", "2026-11-24T00:00:00Z"),
                package("3.2.0", "Windows-corefull", "stable", "2026-11-25T00:00:00Z")
            ]}))
        }))
        .route("/access", get(|headers: HeaderMap, Query(query): Query<HashMap<String, String>>| async move {
            assert_release_query_headers(&headers, &query["packageVersion"]);
            Json(json!({"code":200,"data":{"allowed":false,"deniedReason":"outside rollout","latestPackages":[
                package("9.0.0", "Linux_x64", "stable", "2026-11-27T00:00:00Z"),
                package("3.0.0", "Windows-corefull", "stable", "2026-11-25T00:00:00Z")
            ]}}))
        }))
        .route("/unavailable", get(|| async { StatusCode::SERVICE_UNAVAILABLE }))
        .route("/timeout", get(std::future::pending::<StatusCode>))
        .route("/catalog-timeout", get(|| async { StatusCode::GATEWAY_TIMEOUT }))
        .route("/clear-force", get(|| async { Json(json!({"code":200,"data":null})) }))
        .route("/blank-force", get(|| async { Json(json!({"data":""})) }))
        .route("/disabled-force", get(|| async { Json(json!({"data":"2030-01-01T00:00:00Z"})) }))
        .route("/incomplete-force", get(|| async { Json(json!({"code":200})) }))
        .route("/failed-force", get(|| async { Json(json!({"code":503,"data":null})) }))
        .route("/never", get(|| async { panic!("forced rule should bypass ordinary lookup"); }));
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (addr, task)
}

fn assert_release_query_headers(headers: &HeaderMap, version: &str) {
    assert_eq!(
        headers.get("x-agent-client-version"),
        Some(&version.parse().unwrap())
    );
    assert!(!headers.contains_key("x-agent-user-account"));
    assert!(!headers.contains_key("x-agent-user-department"));
}

fn package(version: &str, kind: &str, tag: &str, created: &str) -> Value {
    json!({
        "packageVersion": version,
        "packageType": kind,
        "tag": tag,
        "downloadUrl": "https://releases.example/test.zip",
        "createTime": created
    })
}

async fn get_response(addr: SocketAddr, path: &str, authenticated: bool) -> (u16, String, String) {
    let mut socket = TcpStream::connect(addr).await.unwrap();
    let authorization = if authenticated {
        format!("Authorization: Bearer {TOKEN}\r\n")
    } else {
        String::new()
    };
    socket
        .write_all(
            format!(
                "GET {path} HTTP/1.1\r\nHost: {addr}\r\n{authorization}Connection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut response = String::new();
    timeout(
        Duration::from_secs(10),
        socket.read_to_string(&mut response),
    )
    .await
    .unwrap()
    .unwrap();
    let (headers, data) = response.split_once("\r\n\r\n").unwrap();
    let status = headers
        .split_ascii_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    (status, headers.to_owned(), data.to_owned())
}
