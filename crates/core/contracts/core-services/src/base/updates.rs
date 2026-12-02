use cordis_rs::Service;
use core_contracts::updates::{
    AccessResult, ApplyInput, DownloadFrame, DownloadInput, InstallInput, InstallResult,
    PrepareFrame, TransferEvent, UpdateError, UpdateInfo,
};
use futures_util::{StreamExt, future::BoxFuture, stream::BoxStream};
use std::{future::ready, sync::Arc};

pub trait UpdateFacade: Send + Sync + 'static {
    fn check_update(&self) -> BoxFuture<'_, Result<UpdateInfo, UpdateError>>;
    /// Evaluate only forced rules and existing staging state.
    fn check_forced_update(&self) -> BoxFuture<'_, Result<UpdateInfo, UpdateError>> {
        Box::pin(ready(Err(UpdateError::Unconfigured)))
    }
    fn check_version_access(&self) -> BoxFuture<'_, Result<AccessResult, UpdateError>>;
    fn download_update(&self, input: DownloadInput) -> BoxStream<'static, DownloadFrame>;
    fn prepare_update(&self) -> BoxStream<'static, PrepareFrame>;
    fn apply_update(&self, _input: ApplyInput) -> BoxStream<'static, PrepareFrame> {
        futures_util::stream::once(ready(TransferEvent::Complete(Err(
            UpdateError::Unconfigured,
        ))))
        .boxed()
    }
    fn install_update(
        &self,
        input: InstallInput,
    ) -> BoxFuture<'_, Result<InstallResult, UpdateError>>;
}

pub struct UpdateFacadeService(Arc<dyn UpdateFacade>);

impl UpdateFacadeService {
    pub fn new(facade: Arc<dyn UpdateFacade>) -> Self {
        Self(facade)
    }
}

impl Service for UpdateFacadeService {
    const NAME: &'static str = "codeagent.updates.query.v1";
}

impl UpdateFacade for UpdateFacadeService {
    fn check_update(&self) -> BoxFuture<'_, Result<UpdateInfo, UpdateError>> {
        self.0.check_update()
    }

    fn check_forced_update(&self) -> BoxFuture<'_, Result<UpdateInfo, UpdateError>> {
        self.0.check_forced_update()
    }

    fn check_version_access(&self) -> BoxFuture<'_, Result<AccessResult, UpdateError>> {
        self.0.check_version_access()
    }

    fn download_update(&self, input: DownloadInput) -> BoxStream<'static, DownloadFrame> {
        self.0.download_update(input)
    }

    fn prepare_update(&self) -> BoxStream<'static, PrepareFrame> {
        self.0.prepare_update()
    }

    fn apply_update(&self, input: ApplyInput) -> BoxStream<'static, PrepareFrame> {
        self.0.apply_update(input)
    }

    fn install_update(
        &self,
        input: InstallInput,
    ) -> BoxFuture<'_, Result<InstallResult, UpdateError>> {
        self.0.install_update(input)
    }
}
