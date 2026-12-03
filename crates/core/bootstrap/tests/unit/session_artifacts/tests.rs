//! 会话产物在文件读取前后都绑定同一主体、摘要和服务代次。

use super::*;
use cordis_rs::sdk::PropertyContextExt as _;
use cordis_rs::{PreparedPlugin, Runtime};
use std::sync::{Arc, Mutex};

const ID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const DIGEST: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const SCOPE: SessionArtifactScope<'static> = SessionArtifactScope {
    session_id: "session-1",
    owner_id: "owner-1",
};

struct FakeArtifacts(Mutex<Option<SessionArtifactEvidence>>);

impl FakeArtifacts {
    fn ready() -> Self {
        Self(Mutex::new(Some(SessionArtifactEvidence {
            artifact_id: ID.to_owned(),
            content_digest: DIGEST.to_owned(),
        })))
    }
}

impl SessionArtifactReader for FakeArtifacts {
    fn list_artifacts(
        &self,
        scope: SessionArtifactScope<'_>,
        _after: Option<&str>,
        _limit: u32,
    ) -> Result<Vec<SessionArtifactEvidence>, ArtifactReadError> {
        self.read_artifact(scope, ID).map(|artifact| vec![artifact])
    }

    fn read_artifact(
        &self,
        scope: SessionArtifactScope<'_>,
        artifact_id: &str,
    ) -> Result<SessionArtifactEvidence, ArtifactReadError> {
        if scope != SCOPE || artifact_id != ID {
            return Err(ArtifactReadError::NotFound);
        }
        self.0
            .lock()
            .unwrap()
            .clone()
            .ok_or(ArtifactReadError::NotFound)
    }
}

#[test]
fn evidence_is_rechecked_after_file_read() {
    let reader = FakeArtifacts::ready();
    assert_eq!(
        read_verified_text(
            &reader,
            SessionArtifactScope {
                owner_id: "other-owner",
                ..SCOPE
            },
            ID,
            |_| { panic!("unauthorized download must not open the file") }
        ),
        Err(ArtifactReadError::NotFound)
    );
    let normal = read_verified_text(&reader, SCOPE, ID, |artifact| {
        assert_eq!(artifact.content_digest, DIGEST);
        Ok(b"file body".to_vec())
    });
    assert_eq!(normal.as_deref(), Ok("file body"));
    let changed = read_verified_text(&reader, SCOPE, ID, |_| {
        reader.0.lock().unwrap().as_mut().unwrap().content_digest = "c".repeat(64);
        Ok(b"old file body".to_vec())
    });
    assert_eq!(changed, Err(ArtifactReadError::Conflict));
    let removed = read_verified_text(&reader, SCOPE, ID, |_| {
        *reader.0.lock().unwrap() = None;
        Ok(b"old file body".to_vec())
    });
    assert_eq!(removed, Err(ArtifactReadError::NotFound));
}

#[tokio::test]
async fn a_retired_reader_cannot_return_a_download_or_borrow_a_replacement() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let backend: Arc<dyn SessionArtifactReader> = Arc::new(FakeArtifacts::ready());
    let fiber = context
        .spawn(PreparedPlugin::prepare(SessionArtifactPlugin, backend.clone()).unwrap())
        .await
        .unwrap();
    let retired = context
        .reflect()
        .get::<SessionArtifactService>(cordis_rs::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let mut state = ServerState::with_auth_token("fixture-token");
    state.bind_session_artifacts(retired.clone());
    assert!(state.session_artifact_reader().is_some());
    let (reading, started) = tokio::sync::oneshot::channel();
    let (release, finish) = std::sync::mpsc::channel();
    let reader = retired.clone();
    let download = tokio::task::spawn_blocking(move || {
        read_verified_text(reader.as_ref(), SCOPE, ID, |_| {
            reading.send(()).unwrap();
            finish.recv().unwrap();
            Ok(b"old file body".to_vec())
        })
    });
    started.await.unwrap();
    fiber.dispose().await.unwrap();
    assert!(state.session_artifact_reader().is_none());
    let replacement = context
        .spawn(PreparedPlugin::prepare(SessionArtifactPlugin, backend).unwrap())
        .await
        .unwrap();
    assert!(state.session_artifact_reader().is_none());
    release.send(()).unwrap();
    assert_eq!(download.await.unwrap(), Err(ArtifactReadError::Unavailable));
    assert_eq!(
        retired.list_artifacts(SCOPE, None, 1),
        Err(ArtifactReadError::Unavailable)
    );
    assert_eq!(
        context
            .reflect()
            .get::<SessionArtifactService>(cordis_rs::ServiceVisibility::Published)
            .unwrap()
            .unwrap()
            .list_artifacts(SCOPE, None, 1)
            .unwrap()
            .len(),
        1
    );
    replacement.dispose().await.unwrap();
}
