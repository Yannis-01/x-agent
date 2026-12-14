//! 最小第二宿主示例：在默认装配之外追加产品插件，并编译为独立二进制。
//!
//! 运行：`cargo run -p core-bootstrap --example product_host --locked`
//! 无人值守验证可设置 `PRODUCT_HOST_EXIT_AFTER_SECS=2`，让示例在指定秒数后退出。

use codeagent_plugin_configuration_and_feature_flags::Profile;
use codeagent_plugin_session_controller::{PromptHistoryConfig, PromptHistoryPlugin};
use cordis_rs::{Plugin, PluginRunContext, Service};
use core_bootstrap::{AssemblyContext, HostAssembly, HostMount, LocalService};
use core_contracts::PluginId;
use std::{convert::Infallible, future::Future, io, pin::Pin, sync::Arc, time::Duration};

const MARKER_PLUGIN_ID: &str = "example.product-host.marker";
const MARKER_SERVICE_NAME: &str = "example.product-host.marker-service";
const PROMPT_HISTORY_PLUGIN_ID: &str = "session-prompt-history";

/// 产品插件发布的标记服务，用来证明追加的插件确实进入了运行中的 Core。
struct ProductMarker;

impl Service for ProductMarker {
    const NAME: &'static str = MARKER_SERVICE_NAME;
}

struct ProductMarkerPlugin;

impl Plugin for ProductMarkerPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        MARKER_PLUGIN_ID
    }

    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        Ok(())
    }

    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        ctx.provide(Arc::new(ProductMarker))
            .map_err(io::Error::other)?;
        println!("product marker service published: {MARKER_SERVICE_NAME}");
        Ok(())
    }
}

/// 装配钩子：在默认插件之后挂载产品插件，并等待它就绪。
struct MountProductMarker;

impl HostMount for MountProductMarker {
    fn mount<'a>(
        self: Box<Self>,
        context: &'a mut AssemblyContext<'_>,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            let handle = context
                .mount(PluginId::from(MARKER_PLUGIN_ID), ProductMarkerPlugin, ())
                .await?;
            handle.ready().await.map_err(io::Error::other)?;
            Ok(())
        })
    }
}

/// 演示按 ID 替换服务阶段才挂载的默认插件。
///
/// 这里由产品宿主重新挂载默认实现，保持输入历史端点可用；产品实现应发布原插件
/// 对外的服务与路由。`session-prompt-history` 在服务阶段才挂载，因此替换会保留到
/// 服务阶段全部默认插件挂载完成之后、开始接纳请求之前执行。
struct MountProductPromptHistory;

impl HostMount for MountProductPromptHistory {
    fn mount<'a>(
        self: Box<Self>,
        context: &'a mut AssemblyContext<'_>,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            let handle = context
                .mount(
                    PluginId::from(PROMPT_HISTORY_PLUGIN_ID),
                    PromptHistoryPlugin,
                    PromptHistoryConfig {
                        config_home: context.data_dir().join(".cac"),
                    },
                )
                .await?;
            handle.ready().await.map_err(io::Error::other)?;
            Ok(())
        })
    }
}

#[tokio::main]
async fn main() -> io::Result<()> {
    let data_dir = tempfile::tempdir()?;
    let assembly = HostAssembly::default()
        .with_post_assembly(MountProductMarker)
        .with_replacement(PROMPT_HISTORY_PLUGIN_ID, MountProductPromptHistory);

    let service = LocalService::open_with_assembly(
        &data_dir.path().canonicalize()?,
        "127.0.0.1:0".parse().unwrap(),
        "product-host-example-token",
        &Profile::default(),
        assembly,
    )
    .await?;

    println!("product host listening on http://{}", service.local_addr()?);

    service.serve_until(shutdown_signal()).await?;
    println!("product host stopped");
    Ok(())
}

async fn shutdown_signal() {
    if let Some(seconds) = std::env::var("PRODUCT_HOST_EXIT_AFTER_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
    {
        tokio::time::sleep(Duration::from_secs(seconds)).await;
        return;
    }

    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};

        let mut interrupt =
            signal(SignalKind::interrupt()).expect("failed to install SIGINT handler");
        let mut terminate =
            signal(SignalKind::terminate()).expect("failed to install SIGTERM handler");
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
    }

    #[cfg(windows)]
    {
        use tokio::signal::windows::{ctrl_break, ctrl_c};

        let mut interrupt = ctrl_c().expect("failed to install Ctrl+C handler");
        let mut process_group_break = ctrl_break().expect("failed to install Ctrl+Break handler");
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = process_group_break.recv() => {}
        }
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
