use observability_service_contracts::services::{
    StorageTelemetryBackend, StorageTelemetryService, WriteTelemetrySink,
};
// 可信应用出口只接收已完成写事务的耗时和固定结果类别。

use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};
use core_contracts::WriteTransactionOutcome;
use std::{
    convert::Infallible,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::Arc,
    time::Duration,
};

struct ManagedStorageTelemetry {
    sink: Option<WriteTelemetrySink>,
    cancellation: GenerationCancellation,
}

impl StorageTelemetryBackend for ManagedStorageTelemetry {
    fn accepts_samples(&self) -> bool {
        self.sink.is_some() && !self.cancellation.is_cancelled()
    }
    fn record(&self, elapsed: Duration, outcome: WriteTransactionOutcome) {
        // 已发布的 SQLite 克隆仍可能持有旧代次。退役后丢弃样本，业务写继续返回原结果。
        if let Some(sink) = &self.sink
            && !self.cancellation.is_cancelled()
        {
            // 替代出口出错时，已经结束的 SQLite 事务仍须向调用者返回真实结果。
            let _ = catch_unwind(AssertUnwindSafe(|| sink(elapsed, outcome)));
        }
    }
}

pub struct StorageTelemetryPlugin;

impl Plugin for StorageTelemetryPlugin {
    type Config = Option<WriteTelemetrySink>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        StorageTelemetryService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        sink: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(Arc::new(StorageTelemetryService::new(
            ManagedStorageTelemetry {
                sink: sink.clone(),
                cancellation: context.cancellation(),
            },
        )))?;
        Ok(())
    }
}
