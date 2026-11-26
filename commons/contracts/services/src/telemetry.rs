//! 度量出口契约。样本接纳、代次关闭和出口异常隔离由插件实现。
use agent_contracts::WriteTransactionOutcome;
use cordis_kernel::Service;
use std::{sync::Arc, time::Duration};
pub type ToolTelemetrySink = Arc<dyn Fn(Duration, &'static str) + Send + Sync>;
pub type WriteTelemetrySink = Arc<dyn Fn(Duration, WriteTransactionOutcome) + Send + Sync>;
pub trait ToolTelemetryBackend: Send + Sync + 'static {
    fn accepts_samples(&self) -> bool;
    fn record(&self, elapsed: Duration, outcome: &'static str);
}
pub struct ToolTelemetryService(Arc<dyn ToolTelemetryBackend>);
impl ToolTelemetryService {
    pub fn new(backend: impl ToolTelemetryBackend) -> Self {
        Self(Arc::new(backend))
    }
    pub fn accepts_samples(&self) -> bool {
        self.0.accepts_samples()
    }
    pub fn record(&self, elapsed: Duration, outcome: &'static str) {
        self.0.record(elapsed, outcome)
    }
}
impl Service for ToolTelemetryService {
    const NAME: &'static str = "codeagent.telemetry.tool";
}
pub trait StorageTelemetryBackend: Send + Sync + 'static {
    fn accepts_samples(&self) -> bool;
    fn record(&self, elapsed: Duration, outcome: WriteTransactionOutcome);
}
pub struct StorageTelemetryService(Arc<dyn StorageTelemetryBackend>);
impl StorageTelemetryService {
    pub fn new(backend: impl StorageTelemetryBackend) -> Self {
        Self(Arc::new(backend))
    }
    pub fn accepts_samples(&self) -> bool {
        self.0.accepts_samples()
    }
    pub fn record(&self, elapsed: Duration, outcome: WriteTransactionOutcome) {
        self.0.record(elapsed, outcome)
    }
}
impl Service for StorageTelemetryService {
    const NAME: &'static str = "codeagent.telemetry.storage";
}
