use agent_contracts::{
    ArtifactReadError, SessionArtifactEvidence, SessionArtifactReader, SessionArtifactScope,
};

use std::sync::Arc;

use cordis_kernel::Service;

pub trait SessionArtifactBackend: SessionArtifactReader {
    fn is_active(&self) -> bool;
}

pub struct SessionArtifactService(Arc<dyn SessionArtifactBackend>);

impl SessionArtifactService {
    pub fn new(backend: Arc<dyn SessionArtifactBackend>) -> Self {
        Self(backend)
    }
}

impl Service for SessionArtifactService {
    const NAME: &'static str = "codeagent.sessions.artifacts";
}

impl SessionArtifactReader for SessionArtifactService {
    fn list_artifacts(
        &self,
        scope: SessionArtifactScope<'_>,
        after: Option<&str>,
        limit: u32,
    ) -> Result<Vec<SessionArtifactEvidence>, ArtifactReadError> {
        self.0.list_artifacts(scope, after, limit)
    }
    fn read_artifact(
        &self,
        scope: SessionArtifactScope<'_>,
        artifact_id: &str,
    ) -> Result<SessionArtifactEvidence, ArtifactReadError> {
        self.0.read_artifact(scope, artifact_id)
    }
}

impl SessionArtifactService {
    pub fn is_active(&self) -> bool {
        self.0.is_active()
    }
}
