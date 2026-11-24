//! 应用选择的工具度量出口只接收固定类别和耗时。

use cordis_kernel::{
    ApplyContext, GenerationCancellation, InjectSpec, Plugin, ResourceError, Service,
};
use std::{
    convert::Infallible,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::Arc,
    time::Duration,
};

pub(crate) type ToolTelemetrySink = Arc<dyn Fn(Duration, &'static str) + Send + Sync>;

pub(crate) struct ToolTelemetryService {
    sink: Option<ToolTelemetrySink>,
    cancellation: GenerationCancellation,
}

impl Service for ToolTelemetryService {
    const NAME: &'static str = "codeagent.telemetry.tool";
}

impl ToolTelemetryService {
    pub(super) fn accepts_samples(&self) -> bool {
        self.sink.is_some() && !self.cancellation.is_cancelled()
    }

    pub(super) fn record(&self, elapsed: Duration, outcome: &'static str) {
        if let Some(sink) = &self.sink
            && !self.cancellation.is_cancelled()
        {
            // 旧代次和替代出口异常都不能改变已经得到的工具结果。
            let _ = catch_unwind(AssertUnwindSafe(|| sink(elapsed, outcome)));
        }
    }
}

pub(crate) struct ToolTelemetryPlugin;

impl Plugin for ToolTelemetryPlugin {
    type Config = Option<ToolTelemetrySink>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        ToolTelemetryService::NAME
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
        context.provide(Arc::new(ToolTelemetryService {
            sink: sink.clone(),
            cancellation: context.cancellation(),
        }))?;
        Ok(())
    }
}
