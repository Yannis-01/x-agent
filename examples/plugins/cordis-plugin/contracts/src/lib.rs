//! Typed example contracts; callers and hot implementations share these types.
use std::sync::Arc;
pub type GreetingFn = dyn Fn(&str) -> Result<String, String> + Send + Sync;
pub struct GreetingService(pub Arc<GreetingFn>);
impl cordis_rs::Service for GreetingService {
    const NAME: &'static str = "example.greeting";
}
pub struct GreetingRequested;
impl cordis_rs::Event for GreetingRequested {
    const NAME: &'static str = "example.greeting-requested";
    type Args = String;
    type Output = String;
}
