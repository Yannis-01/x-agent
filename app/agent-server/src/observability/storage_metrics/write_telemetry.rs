//! 可信应用出口只接收已完成写事务的耗时和固定结果类别。

use agent_storage_sqlite::{SqliteStore, WriteTransactionOutcome};
use cordis_kernel::{
    ApplyContext, GenerationCancellation, InjectSpec, Plugin, ResourceError, Service,
};
use std::{
    convert::Infallible,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::Arc,
    time::Duration,
};

pub(crate) type WriteTelemetrySink = Arc<dyn Fn(Duration, WriteTransactionOutcome) + Send + Sync>;

pub(crate) struct StorageTelemetryService {
    sink: Option<WriteTelemetrySink>,
    cancellation: GenerationCancellation,
}

impl Service for StorageTelemetryService {
    const NAME: &'static str = "codeagent.telemetry.storage";
}

impl StorageTelemetryService {
    pub(crate) fn attach(self: &Arc<Self>, store: SqliteStore) -> SqliteStore {
        if self.sink.is_none() {
            return store;
        }
        let telemetry = Arc::downgrade(self);
        store.with_write_transaction_observer(move |elapsed, outcome| {
            if let Some(telemetry) = telemetry.upgrade() {
                telemetry.record(elapsed, outcome);
            }
        })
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

pub(crate) struct StorageTelemetryPlugin;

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
        context: ApplyContext,
        sink: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(Arc::new(StorageTelemetryService {
            sink: sink.clone(),
            cancellation: context.cancellation(),
        }))?;
        Ok(())
    }
}
