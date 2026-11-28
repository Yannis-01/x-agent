use cordis_rs::{PluginRunContext, Service};
use std::sync::Arc;
struct Store;
impl Service for Store { const NAME: &'static str = "compile.store"; }
fn invalid(scope: PluginRunContext) { let _ = scope.set_service(Some(Arc::new(Store))); }
fn main() {}
