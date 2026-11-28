use codeagent_plugin_sandbox_isolation::executor::{SAVE_NOTE_CAPABILITY, SaveNoteVerifier};
use codeagent_plugin_sandbox_isolation::worker_host::{
    ResourceLimits,
    remote::{ReadOnlyRemote, RemoteError},
    rpc::{LocalWorkerHost, LocalWorkerIo, ReadOnlyWorker, WorkerReadError, WorkerRpcConfig},
};
use external_wire::worker::InvokeRequest;
use std::{
    future::pending,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{task::JoinHandle, time::Instant};

struct Peer {
    received: Arc<Mutex<Vec<Vec<u8>>>>,
    mismatched: bool,
}

#[tonic::async_trait]
impl ReadOnlyWorker for Peer {
    async fn invoke(&self, capability: &str, input: Vec<u8>) -> Result<Vec<u8>, WorkerReadError> {
        assert_eq!(capability, SAVE_NOTE_CAPABILITY);
        self.received.lock().unwrap().push(input.clone());
        Ok(if self.mismatched {
            vec![b'f'; 64]
        } else {
            input
        })
    }
}

async fn connected(
    peer: Peer,
) -> (
    SaveNoteVerifier,
    JoinHandle<Result<(), tonic::transport::Error>>,
) {
    let config = WorkerRpcConfig {
        launch_nonce: vec![8; 32],
        plugin_id: "fixture.executor".into(),
        plugin_version: "1.0.0".into(),
        host_api_range: "^1".into(),
        protocol_version: "codeagent.v1.worker".into(),
        capability_digest: "ab".repeat(32),
        capabilities: vec![SAVE_NOTE_CAPABILITY.into()],
        limits: ResourceLimits {
            max_concurrency: 1,
            max_fuel: 1000,
            max_deadline_ms: 2000,
        },
    };
    let host = LocalWorkerHost::new(config.clone(), peer, |_| {}).unwrap();
    let (caller, callee) = tokio::io::duplex(32 * 1024);
    let task = tokio::spawn(host.serve(LocalWorkerIo::in_process(callee), pending()));
    let remote = ReadOnlyRemote::connect(
        LocalWorkerIo::in_process(caller),
        &config,
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    (SaveNoteVerifier::new(remote), task)
}

fn request() -> InvokeRequest {
    let deadline = SystemTime::now().duration_since(UNIX_EPOCH).unwrap() + Duration::from_secs(1);
    InvokeRequest {
        request_id: "approved-note".into(),
        trace_id: "trace".into(),
        session_id: "session".into(),
        turn_id: "turn".into(),
        capability: SAVE_NOTE_CAPABILITY.into(),
        deadline_unix_ms: deadline.as_millis() as i64,
        cancellation_token: "cancel-note".into(),
        idempotency_key: "idempotent-note".into(),
        subject_id: Some("local-user".into()),
        workspace_id: Some("workspace".into()),
        input: vec![],
    }
}

#[tokio::test]
async fn sends_only_the_fixed_digest_and_rejects_other_inputs_before_ipc() {
    let received = Arc::new(Mutex::new(Vec::new()));
    let (verifier, peer) = connected(Peer {
        received: received.clone(),
        mismatched: false,
    })
    .await;
    let deadline = || Instant::now() + Duration::from_secs(1);
    let digest = "ae".repeat(32);
    let other = InvokeRequest {
        capability: "unlisted".into(),
        ..request()
    };
    assert_eq!(
        verifier.verify(other, &digest, deadline(), pending()).await,
        Err(RemoteError::PermissionDenied)
    );
    let prefilled = InvokeRequest {
        input: b"extraneous caller input".to_vec(),
        ..request()
    };
    assert!(
        verifier
            .verify(prefilled, &digest, deadline(), pending())
            .await
            .is_err()
    );
    assert!(
        verifier
            .verify(request(), &digest.to_uppercase(), deadline(), pending())
            .await
            .is_err()
    );
    assert!(
        verifier
            .verify(request(), &digest[..62], deadline(), pending())
            .await
            .is_err()
    );
    let unscoped = InvokeRequest {
        subject_id: None,
        ..request()
    };
    assert_eq!(
        verifier
            .verify(unscoped, &digest, deadline(), pending())
            .await,
        Err(RemoteError::PermissionDenied)
    );
    assert!(received.lock().unwrap().is_empty());

    verifier
        .verify(request(), &digest, deadline(), pending())
        .await
        .unwrap();
    assert_eq!(*received.lock().unwrap(), [digest.into_bytes()]);
    drop(verifier);
    peer.await.unwrap().unwrap();
}

#[tokio::test]
async fn rejects_a_successful_response_with_a_different_digest() {
    let (verifier, peer) = connected(Peer {
        received: Arc::new(Mutex::new(Vec::new())),
        mismatched: true,
    })
    .await;
    assert_eq!(
        verifier
            .verify(
                request(),
                &"ae".repeat(32),
                Instant::now() + Duration::from_secs(1),
                pending()
            )
            .await,
        Err(RemoteError::InvalidReply)
    );
    drop(verifier);
    peer.await.unwrap().unwrap();
}
