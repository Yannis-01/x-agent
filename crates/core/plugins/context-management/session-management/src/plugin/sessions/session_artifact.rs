use context_management_contracts::{
    ArtifactReadError, SessionArtifactEvidence, SessionArtifactReader, SessionArtifactScope,
};

use context_management_contracts::services::SessionArtifactService;

use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};

use std::{convert::Infallible, sync::Arc};

struct ManagedSessionArtifact {
    reader: Arc<dyn SessionArtifactReader>,
    cancellation: GenerationCancellation,
}

impl ManagedSessionArtifact {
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

impl SessionArtifactReader for ManagedSessionArtifact {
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

impl context_management_contracts::services::SessionArtifactBackend for ManagedSessionArtifact {
    fn is_active(&self) -> bool {
        self.is_active()
    }
}

pub struct SessionArtifactPlugin;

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

    async fn apply(
        &self,
        ctx: PluginRunContext,
        reader: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::new(SessionArtifactService::new(Arc::new(
            ManagedSessionArtifact {
                reader: reader.clone(),
                cancellation: ctx.cancellation(),
            },
        ))))?;
        Ok(())
    }
}
