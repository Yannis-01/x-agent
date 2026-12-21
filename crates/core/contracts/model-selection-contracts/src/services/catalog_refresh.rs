use cordis_rs::Service;
use std::sync::Arc;

/// Returns true while the refresh coordinator owns the deployment catalog's
/// completion notification. Registry changes still reach internal listeners.
pub struct CatalogRefreshActivity(pub Arc<dyn Fn() -> bool + Send + Sync>);

impl Service for CatalogRefreshActivity {
    const NAME: &'static str = "codeagent.model.catalog-refresh-activity";
}
