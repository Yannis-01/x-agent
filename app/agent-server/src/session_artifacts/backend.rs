//! Cordis 产物读端口绑定装配选定的可信后端和确切代次。

use agent_contracts::{
    ArtifactReadError, SessionArtifactEvidence, SessionArtifactReader, SessionArtifactScope,
};
use cordis_kernel::{
    ApplyContext, GenerationCancellation, InjectSpec, Plugin, ResourceError, Service,
};
use std::{convert::Infallible, sync::Arc};

pub(crate) struct SessionArtifactService {
    reader: Arc<dyn SessionArtifactReader>,
    cancellation: GenerationCancellation,
}

impl Service for SessionArtifactService {
    const NAME: &'static str = "codeagent.sessions.artifacts";
}

impl SessionArtifactService {
    pub(crate) fn is_active(&self) -> bool {
        !self.cancellation.is_cancelled()
    }

    fn with_active_reader<T>(
        &self,
        read: impl FnOnce(&dyn SessionArtifactReader) -> Result<T, ArtifactReadError>,
    ) -> Result<T, ArtifactReadError> {
        if !self.is_active() {
            return Err(ArtifactReadError::Unavailable);
        }
        let result = read(self.reader.as_ref());
        // 读取可能等待后端锁。代次在返回前关闭时，不再交付旧结果。
        if !self.is_active() {
            return Err(ArtifactReadError::Unavailable);
        }
        result
    }
}

impl SessionArtifactReader for SessionArtifactService {
    fn list_artifacts(
        &self,
        scope: SessionArtifactScope<'_>,
        after: Option<&str>,
        limit: u32,
    ) -> Result<Vec<SessionArtifactEvidence>, ArtifactReadError> {
        self.with_active_reader(|reader| reader.list_artifacts(scope, after, limit))
    }

    fn read_artifact(
        &self,
        scope: SessionArtifactScope<'_>,
        artifact_id: &str,
    ) -> Result<SessionArtifactEvidence, ArtifactReadError> {
        self.with_active_reader(|reader| reader.read_artifact(scope, artifact_id))
    }
}

pub(crate) struct SessionArtifactPlugin;

impl Plugin for SessionArtifactPlugin {
    type Config = Arc<dyn SessionArtifactReader>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        SessionArtifactService::NAME
    }

    fn prepare(&self, reader: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(reader)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: ApplyContext, reader: &Self::Input) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::new(SessionArtifactService {
            reader: reader.clone(),
            cancellation: ctx.cancellation(),
        }))?;
        Ok(())
    }
}
