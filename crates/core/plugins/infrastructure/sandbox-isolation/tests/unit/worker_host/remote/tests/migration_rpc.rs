//! 真实 gRPC 回归覆盖迁移绑定、旧回执、大小上限及撤回候选。

use super::*;
use sha2::{Digest, Sha256};

const PACKAGE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SCHEMA: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const PREVIOUS_PACKAGE: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const PREVIOUS_SCHEMA: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
const SOURCE: &[u8] = br#"{"label":"before"}"#;
const OUTPUT: &[u8] = br#"{"name":"after"}"#;

pub(super) fn stateful_text_reply(
    request: wire::StatefulTextRequest,
) -> wire::StatefulTextResponse {
    assert_eq!(request.package_digest, PACKAGE);
    assert_eq!(request.schema_digest, SCHEMA);
    assert_eq!(request.activation_revision, Some(0));
    assert_eq!(request.state_revision, Some(2));
    assert_eq!(request.state, SOURCE);
    let call = request.call.unwrap();
    let revision = if call.request_id == "stale" {
        Some(1)
    } else {
        request.state_revision
    };
    wire::StatefulTextResponse {
        result: Some(wire::InvokeResponse {
            request_id: call.request_id,
            status: "completed".into(),
            output: call.input.to_ascii_uppercase(),
            side_effect_state: "None".into(),
            ..Default::default()
        }),
        package_digest: request.package_digest,
        schema_digest: request.schema_digest,
        activation_revision: request.activation_revision,
        state_revision: revision,
        state_digest: request.state_digest,
        state_proposal: Some(OUTPUT.to_vec()),
        proposal_digest: Some(digest(OUTPUT)),
    }
}

#[tokio::test]
async fn stateful_text_requires_restore_and_fences_mismatched_state_revision() {
    let peer = MigrationPeer::connect_mode(true).await;
    let source_hash = digest(SOURCE);
    let snapshot = || StatefulTextSnapshot {
        activation_revision: 0,
        state_revision: 2,
        state_digest: &source_hash,
        json: SOURCE,
    };
    assert!(matches!(
        peer.remote
            .invoke_stateful_text(
                request("early", b"hello"),
                snapshot(),
                deadline(),
                pending()
            )
            .await,
        Err(RemoteError::PermissionDenied)
    ));
    assert!(matches!(
        peer.remote
            .invoke(request("legacy", b"hello"), deadline(), pending())
            .await,
        Err(RemoteError::PermissionDenied)
    ));
    peer.remote
        .restore_state(
            &WorkerStateSnapshot {
                revision: 0,
                state_digest: digest(SOURCE),
                state: SOURCE.to_vec(),
            },
            deadline(),
        )
        .await
        .unwrap();
    let newer = StatefulTextSnapshot {
        activation_revision: 1,
        ..snapshot()
    };
    assert!(matches!(
        peer.remote
            .invoke_stateful_text(
                request("new-generation", b"hello"),
                newer,
                deadline(),
                pending()
            )
            .await,
        Err(RemoteError::PermissionDenied)
    ));
    let reply = peer
        .remote
        .invoke_stateful_text(
            request("valid", b"hello"),
            snapshot(),
            deadline(),
            pending(),
        )
        .await
        .unwrap();
    assert_eq!(reply.text, "HELLO");
    assert_eq!(reply.proposal.as_deref(), Some(OUTPUT));
    assert!(matches!(
        peer.remote
            .invoke_stateful_text(
                request("stale", b"hello"),
                snapshot(),
                deadline(),
                pending()
            )
            .await,
        Err(RemoteError::InvalidReply)
    ));
    timeout(Duration::from_secs(1), peer.remote.wait_until_unavailable())
        .await
        .unwrap();
    peer.close().await;
}

pub(super) fn restore_reply(
    activity: &Activity,
    request: wire::StateRestoreRequest,
) -> wire::StateRestoreResponse {
    assert_eq!(request.plugin_id, "fixture.worker");
    assert_eq!(request.plugin_version, "1.0.0");
    assert_eq!(request.package_digest, PACKAGE);
    assert_eq!(request.schema_digest, SCHEMA);
    assert_eq!(request.state, SOURCE);
    assert_eq!(request.state_digest, digest(SOURCE));
    assert!(request.deadline_unix_ms > 0);
    activity.restores.fetch_add(1, Ordering::AcqRel);
    wire::StateRestoreResponse {
        restored: true,
        request_id: request.request_id,
        plugin_id: request.plugin_id,
        plugin_version: request.plugin_version,
        package_digest: request.package_digest,
        schema_digest: request.schema_digest,
        activation_revision: request
            .activation_revision
            .filter(|revision| *revision == 0),
        state_digest: request.state_digest,
    }
}

#[tokio::test]
async fn verified_state_restore_is_one_shot_and_rejects_a_missing_revision() {
    let peer = MigrationPeer::connect().await;
    let mut snapshot = WorkerStateSnapshot {
        revision: 0,
        state_digest: digest(SOURCE),
        state: SOURCE.to_vec(),
    };
    peer.remote
        .restore_state(&snapshot, deadline())
        .await
        .unwrap();
    assert_eq!(
        peer.remote.restore_state(&snapshot, deadline()).await,
        Err(RemoteError::PermissionDenied)
    );
    assert_eq!(peer.activity.restores.load(Ordering::Acquire), 1);
    peer.close().await;

    let peer = MigrationPeer::connect().await;
    snapshot.revision = 1;
    assert_eq!(
        peer.remote.restore_state(&snapshot, deadline()).await,
        Err(RemoteError::InvalidReply)
    );
    timeout(Duration::from_secs(1), peer.remote.wait_until_unavailable())
        .await
        .unwrap();
    assert_eq!(peer.activity.restores.load(Ordering::Acquire), 1);
    peer.close().await;
}

pub(super) async fn reply(
    activity: &Activity,
    request: wire::StateMigrationRequest,
) -> Result<wire::StateMigrationResponse, Status> {
    assert_eq!(request.plugin_id, "fixture.worker");
    assert_eq!(request.from_version, "0.9.0");
    assert_eq!(request.to_version, "1.0.0");
    assert_eq!(request.input_state.as_deref(), Some(SOURCE));
    assert_eq!(request.state_digest, digest(SOURCE));
    assert_eq!(request.candidate_package_digest.as_deref(), Some(PACKAGE));
    assert_eq!(request.candidate_schema_digest.as_deref(), Some(SCHEMA));
    assert_eq!(
        request.source_package_digest.as_deref(),
        Some(PREVIOUS_PACKAGE)
    );
    assert_eq!(
        request.source_schema_digest.as_deref(),
        Some(PREVIOUS_SCHEMA)
    );
    assert!(request.deadline_unix_ms > 0);
    activity.migrations.fetch_add(1, Ordering::AcqRel);
    let mut response = wire::StateMigrationResponse {
        migrated: true,
        state_digest: digest(OUTPUT),
        error: None,
        request_id: request.request_id.clone(),
        output_state: Some(OUTPUT.to_vec()),
        candidate_package_digest: request.candidate_package_digest,
        candidate_schema_digest: request.candidate_schema_digest,
    };
    match request.request_id.as_deref() {
        Some("legacy") => response.output_state = None,
        Some("bad-id") => response.request_id = Some("wrong".into()),
        Some("bad-package") => response.candidate_package_digest = Some(PREVIOUS_PACKAGE.into()),
        Some("bad-schema") => response.candidate_schema_digest = Some(PREVIOUS_SCHEMA.into()),
        Some("bad-digest") => response.state_digest = digest(SOURCE),
        Some("failed") => response.migrated = false,
        Some("bad-json") => {
            let body = b"unstructured";
            response.state_digest = digest(body);
            response.output_state = Some(body.to_vec());
        }
        Some("large") => {
            let body = vec![b' '; 64 * 1024 + 1];
            response.state_digest = digest(&body);
            response.output_state = Some(body);
        }
        Some("hold") => {
            activity.migration_started.notify_one();
            return pending().await;
        }
        _ => {}
    }
    Ok(response)
}

struct MigrationPeer {
    remote: ReadOnlyRemote,
    activity: Arc<Activity>,
    stop: tokio::sync::oneshot::Sender<()>,
    server: JoinHandle<Result<(), tonic::transport::Error>>,
}

impl MigrationPeer {
    async fn connect() -> Self {
        Self::connect_mode(false).await
    }

    async fn connect_mode(stateful: bool) -> Self {
        let activity = Arc::new(Activity::default());
        let (client, server) = tokio::io::duplex(32 * 1024);
        let peer = WorkerServer::new(Peer(activity.clone()));
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            Server::builder()
                .add_service(peer)
                .serve_with_incoming_shutdown(
                    stream::iter([Ok::<_, io::Error>(server)]).chain(stream::pending()),
                    async {
                        let _ = stopped.await;
                    },
                )
                .await
        });
        let client = LocalWorkerIo::in_process(client);
        let remote = if stateful {
            let published = codeagent_plugin_configuration_and_feature_flags::ConfigSnapshot {
                revision: 1,
                schema_version: codeagent_plugin_configuration_and_feature_flags::SCHEMA_VERSION,
                created_at: SystemTime::now(),
                profile: codeagent_plugin_configuration_and_feature_flags::Profile::default(),
                sources: Vec::new(),
            };
            ReadOnlyRemote::connect_stateful_text(
                client,
                &config(),
                Duration::from_secs(1),
                RemoteHealthConfig::from_published_profile(&published, None),
            )
            .await
        } else {
            ReadOnlyRemote::connect_for_migration(client, &config(), Duration::from_secs(1)).await
        }
        .unwrap()
        .with_state_migration(PACKAGE.into(), SCHEMA.into())
        .unwrap();
        Self {
            remote,
            activity,
            stop,
            server,
        }
    }

    async fn close(self) {
        drop(self.remote);
        self.stop.send(()).unwrap();
        timeout(Duration::from_secs(1), self.server)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
}

#[tokio::test]
async fn migration_proves_bound_bytes_and_cannot_invoke_or_repeat() {
    let peer = MigrationPeer::connect().await;
    let request = |body| peer.remote.invoke(body, deadline(), pending());
    assert_eq!(
        request(super::super::request("not-routed", b"safe")).await,
        Err(RemoteError::PermissionDenied)
    );

    let source_digest = digest(SOURCE);
    let source = migration("good", &source_digest);
    assert_eq!(
        peer.remote
            .migrate_state(
                WorkerStateMigration {
                    state_digest: SCHEMA,
                    ..source
                },
                deadline()
            )
            .await,
        Err(RemoteError::InvalidReply)
    );
    let over_limit = vec![b' '; 64 * 1024 + 1];
    assert_eq!(
        peer.remote
            .migrate_state(
                WorkerStateMigration {
                    state: &over_limit,
                    ..source
                },
                deadline()
            )
            .await,
        Err(RemoteError::ResourceExhausted),
    );
    assert_eq!(peer.activity.migrations.load(Ordering::Acquire), 0);
    let reply = peer.remote.migrate_state(source, deadline()).await.unwrap();
    assert_eq!(reply.state, OUTPUT);
    assert_eq!(reply.state_digest, digest(OUTPUT));
    assert_eq!(
        peer.remote.migrate_state(source, deadline()).await,
        Err(RemoteError::PermissionDenied)
    );
    assert_eq!(peer.activity.migrations.load(Ordering::Acquire), 1);
    assert_eq!(peer.activity.unary_calls.load(Ordering::Acquire), 0);
    peer.close().await;
}

#[tokio::test]
async fn malformed_legacy_or_oversize_reply_fences_the_exact_candidate() {
    let source_digest = digest(SOURCE);
    for mode in [
        "legacy",
        "bad-id",
        "bad-package",
        "bad-schema",
        "bad-digest",
        "failed",
        "bad-json",
        "large",
    ] {
        let peer = MigrationPeer::connect().await;
        let expected = if mode == "large" {
            RemoteError::ResourceExhausted
        } else {
            RemoteError::InvalidReply
        };
        assert_eq!(
            peer.remote
                .migrate_state(migration(mode, &source_digest), deadline())
                .await,
            Err(expected),
            "{mode}"
        );
        timeout(Duration::from_secs(1), peer.remote.wait_until_unavailable())
            .await
            .unwrap();
        assert_eq!(peer.activity.migrations.load(Ordering::Acquire), 1);
        peer.close().await;
    }
}

#[tokio::test]
async fn dropped_migration_future_withdraws_the_candidate() {
    let peer = MigrationPeer::connect().await;
    let remote = peer.remote.clone();
    let work = tokio::spawn(async move {
        let digest = digest(SOURCE);
        remote
            .migrate_state(migration("hold", &digest), deadline())
            .await
    });
    timeout(
        Duration::from_secs(1),
        peer.activity.migration_started.notified(),
    )
    .await
    .unwrap();
    work.abort();
    assert!(work.await.unwrap_err().is_cancelled());
    timeout(Duration::from_secs(1), peer.remote.wait_until_unavailable())
        .await
        .unwrap();
    peer.close().await;
}

#[tokio::test]
async fn timed_out_rpc_fences_the_candidate_without_a_cancel_or_retry() {
    let peer = MigrationPeer::connect().await;
    let digest = digest(SOURCE);
    let result = peer
        .remote
        .migrate_state(
            migration("hold", &digest),
            Instant::now() + Duration::from_millis(100),
        )
        .await;
    assert!(matches!(
        result,
        Err(RemoteError::Timeout | RemoteError::Cancelled)
    ));
    timeout(Duration::from_secs(1), peer.remote.wait_until_unavailable())
        .await
        .unwrap();
    assert_eq!(peer.activity.migrations.load(Ordering::Acquire), 1);
    assert!(peer.activity.cancellations.lock().unwrap().is_empty());
    peer.close().await;
}

fn migration<'a>(request_id: &'a str, state_digest: &'a str) -> WorkerStateMigration<'a> {
    WorkerStateMigration {
        request_id,
        from_version: "0.9.0",
        source_package_digest: PREVIOUS_PACKAGE,
        source_schema_digest: PREVIOUS_SCHEMA,
        state_digest,
        state: SOURCE,
    }
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(2)
}

#[tokio::test]
async fn migration_authority_can_only_be_issued_once_per_connection() {
    let activity = Arc::new(Activity::default());
    let (client, server) = tokio::io::duplex(32 * 1024);
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let serving = tokio::spawn(async move {
        Server::builder()
            .add_service(WorkerServer::new(Peer(activity)))
            .serve_with_incoming_shutdown(
                stream::iter([Ok::<_, io::Error>(server)]).chain(stream::pending()),
                async {
                    let _ = stopped.await;
                },
            )
            .await
    });
    let remote = ReadOnlyRemote::connect_for_migration(
        LocalWorkerIo::in_process(client),
        &config(),
        Duration::from_secs(1),
    )
    .await
    .unwrap();
    let original = remote.clone();
    let bound = remote
        .with_state_migration(PACKAGE.into(), SCHEMA.into())
        .unwrap();
    assert!(matches!(
        original.with_state_migration(PACKAGE.into(), SCHEMA.into()),
        Err(RemoteError::PermissionDenied)
    ));
    assert!(matches!(
        bound
            .clone()
            .with_state_migration(PACKAGE.into(), SCHEMA.into()),
        Err(RemoteError::InvalidReply)
    ));
    drop(bound);
    stop.send(()).unwrap();
    timeout(Duration::from_secs(1), serving)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
