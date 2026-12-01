use cordis_rs::{Plugin, PluginRunContext, InjectSpec, Context, FiberHandle};
use std::{convert::Infallible, rc::Rc};
struct LocalConfig;
impl Plugin for LocalConfig {
    type Config = Rc<String>;
    type Input = String;
    type PrepareError = Infallible;
    type ApplyError = Infallible;
    fn name(&self) -> &str { "local-config" }
    fn prepare(&self, value: Rc<String>) -> Result<String, Infallible> { Ok((*value).clone()) }
    fn inject(&self, _: &String) -> InjectSpec { InjectSpec::none() }
    async fn apply(&self, _: PluginRunContext, _: &String) -> Result<(), Infallible> { Ok(()) }
}
fn owns_send_future(_: impl std::future::Future + Send + 'static) {}
fn ordinary_apis(context: &Context, fiber: &FiberHandle) {
    owns_send_future(context.plugin(LocalConfig, Rc::new("caller-local config".into())));
    owns_send_future(fiber.update::<LocalConfig>(Rc::new("caller-local update".into())));
}
fn main() { let _ = ordinary_apis as fn(&Context, &FiberHandle); }
