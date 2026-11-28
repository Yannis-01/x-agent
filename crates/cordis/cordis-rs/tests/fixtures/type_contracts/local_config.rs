use cordis_rs::{Plugin, PluginRunContext, InjectSpec, PreparedPlugin};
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
fn main() { let _ = PreparedPlugin::prepare(LocalConfig, Rc::new("caller-local config".into())).unwrap(); }
