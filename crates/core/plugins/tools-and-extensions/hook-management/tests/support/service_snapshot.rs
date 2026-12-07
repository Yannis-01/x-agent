//! Root-context access for tests; production dependencies use generation-bound injection.
use cordis_plugin_sdk::{Context, Service, ServiceLookupError};
use std::sync::Arc;
pub trait TestServiceSnapshot {
    fn service_snapshot<S: Service>(&self) -> Result<Arc<S>, ServiceLookupError>;
}
impl TestServiceSnapshot for Context {
    fn service_snapshot<S: Service>(&self) -> Result<Arc<S>, ServiceLookupError> {
        let reference = self.get::<S>()?;
        Ok(Arc::clone(reference.trace(self.clone()).original()))
    }
}
