//! Developer inspector host and the built-in network page.
//!
//! The host is inert unless the process was launched with `--inspector <port>`.
//! When enabled it owns a loopback-only HTTP server; page plugins register an
//! HTML document plus one API handler on top of it. The network page observes
//! Agent Runtime model events and the model service's own request events, so
//! no model transport or provider plugin is modified.

mod assets;
mod capture;
mod pretty;
mod server;

use crate::inspector::capture::{NetworkPage, NetworkStore};
use crate::inspector::server::{InspectorHost, Page};
use cordis_plugin_sdk::PluginRunContext;
use core_runtime_services::inspector::InspectorConfigService;
use std::{
    io,
    sync::{Arc, OnceLock},
};

/// Start the inspector described by [`InspectorConfigService`], if any.
pub(crate) async fn mount(ctx: &PluginRunContext) -> io::Result<()> {
    let Some(config) = ctx.service_snapshot::<InspectorConfigService>().ok() else {
        return Ok(());
    };
    let Some(port) = config.port() else {
        return Ok(());
    };

    let store = Arc::new(NetworkStore::with_capacity(100));
    capture::mount(ctx, Arc::clone(&store))?;
    let page = Page::new(
        "network",
        "网络",
        "模型请求投影、流式回复与出站请求尝试（Agent 与模型服务事件采集）",
        assets::NETWORK,
        Arc::new(NetworkPage::new(store)),
    );
    let host = InspectorHost::start(port, vec![page]).await?;
    let cleanup = Arc::clone(&host);
    ctx.defer("inspector-server", move || async move {
        cleanup.stop().await;
        Ok::<(), io::Error>(())
    })
    .map_err(io::Error::other)?;
    static ANNOUNCED: OnceLock<()> = OnceLock::new();
    if ANNOUNCED.set(()).is_ok() {
        eprintln!("CodeAgent inspector listening on {}", host.base_url());
    }
    Ok(())
}
