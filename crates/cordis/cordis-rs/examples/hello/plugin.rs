use cordis_rs::PluginRunContext;
use std::{convert::Infallible, sync::Arc};

pub async fn apply(_ctx: PluginRunContext, _config: Arc<()>) -> Result<(), Infallible> {
    println!("hello from my first plugin");
    Ok(())
}
