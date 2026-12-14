//! Resolves a published service from a Cordis context.

use cordis_plugin_sdk::{Context, Service, ServiceLookupError};
use std::sync::Arc;

pub fn lookup_service<S: Service>(context: &Context) -> Result<Arc<S>, ServiceLookupError> {
    let service = context.get::<S>()?;
    Ok(Arc::clone(service.trace(context.clone()).original()))
}
