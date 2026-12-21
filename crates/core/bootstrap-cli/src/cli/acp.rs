//! `--acp`：把装配好的 Core 经 ACP 插件接到 IDE 的 stdio NDJSON 会话。
//!
//! 进程形态对齐旧版 `codeagentcli --acp`：本进程既是 IDE 的子进程（stdio 协议端），
//! 又是内核服务的宿主。ACP 堆栈只依赖宿主注入的 `AcpKernel` 契约；内核调用经
//! 我们自己的 SDK 回环（HTTP + SSE /global/event），与外部客户端共用同一接口面。
//! stdout 只承载协议帧；stdio 会话结束（IDE 关闭或崩溃）即触发停机。

#[path = "acp/instance.rs"]
pub(super) mod instance;

#[path = "acp/commands.rs"]
mod commands;

#[path = "acp/startup.rs"]
mod startup;
pub use startup::AcpStartup;

use cordis_rs::{InjectSpec, PluginRunContext};
use core_runtime_services::acp::{
    AcpEventStream, AcpIntegrationService, AcpKernel, AcpKernelService, AcpTransport,
};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::{io, net::SocketAddr, sync::Arc, time::Duration};
use tokio::net::TcpStream;

/// Connect the product's SDK to the local authenticated listener.
pub type AcpConnect = fn(
    SocketAddr,
    String,
    Option<String>,
    Option<String>,
) -> BoxFuture<'static, io::Result<Arc<dyn AcpKernel>>>;

struct HostKernel {
    host: cordis_rs::Context,
    session_root: Option<std::path::PathBuf>,
    transport: Arc<dyn AcpKernel>,
}

/// Add local command dispatch to an SDK-backed ACP kernel.
pub fn local_acp_kernel(
    transport: Arc<dyn AcpKernel>,
    host: cordis_rs::Context,
) -> Arc<dyn AcpKernel> {
    Arc::new(HostKernel {
        transport,
        host,
        session_root: None,
    })
}

impl AcpKernel for HostKernel {
    fn supports_image_prompts(&self) -> bool {
        self.transport.supports_image_prompts()
    }
    fn supports_mcp_sse(&self) -> bool {
        self.transport.supports_mcp_sse()
    }
    fn command<'a>(
        &'a self,
        request: core_runtime_services::acp::AcpCommand<'a>,
    ) -> BoxFuture<'a, io::Result<core_runtime_services::acp::AcpCommandOutcome>> {
        Box::pin(commands::dispatch(&self.host, request))
    }
    fn claim_session(&self, id: &str) -> io::Result<Option<Box<dyn Send + Sync>>> {
        self.session_root
            .as_ref()
            .map(|root| {
                instance::claim_session(root, id).map(|file| Box::new(file) as Box<dyn Send + Sync>)
            })
            .transpose()
    }

    fn call(
        &self,
        op: core_runtime_services::acp::AcpOperation,
        params: Value,
    ) -> BoxFuture<'_, io::Result<Value>> {
        self.transport.call(op, params)
    }
    fn events(&self) -> AcpEventStream<'_> {
        self.transport.events()
    }
    fn subscribe_events(&self) -> BoxFuture<'_, io::Result<AcpEventStream<'_>>> {
        self.transport.subscribe_events()
    }
    fn subagents(&self) -> Option<AcpEventStream<'_>> {
        self.transport.subagents()
    }
}

/// 驱动一条 ACP stdio 会话：等 HTTP 监听就绪后装配内核绑定与 ACP 插件，把
/// stdin/stdout 交给协议端。会话无论以何种方式结束（IDE 关闭、管道破裂或装配
/// 失败），都触发停机信号——stdout 已无法回传更多内容，进程应随之退出。
pub(super) async fn serve(
    context: cordis_rs::Context,
    address: SocketAddr,
    token: String,
    version: &str,
    session_root: std::path::PathBuf,
    credentials: (Option<String>, Option<String>),
    connect: AcpConnect,
) -> io::Result<()> {
    wait_for_listener(address).await?;
    let transport = connect(address, token, credentials.0, credentials.1).await?;
    let kernel: Arc<dyn AcpKernel> = Arc::new(HostKernel {
        transport,
        host: context.clone(),
        session_root: Some(session_root),
    });
    // 宿主经 Cordis 的回调注入发布内核绑定；ACP 插件激活时按 `AcpKernelService`
    // 槽位取用，不依赖宿主实现插件生命周期。
    context
        .inject(
            "codeagent.acp.kernel",
            InjectSpec::none(),
            move |ctx: PluginRunContext| {
                let kernel = kernel.clone();
                async move {
                    ctx.provide(Arc::new(AcpKernelService(kernel)))
                        .map_err(|error| {
                            io::Error::other(format!("publishing the ACP kernel failed: {error}"))
                        })?;
                    Ok::<_, io::Error>(())
                }
            },
        )
        .await
        .map_err(io::Error::other)?;
    let fiber = codeagent_plugin_acp_integration::Factory
        .activate(&context, version.to_owned())
        .await?;
    fiber.ready().await.map_err(io::Error::other)?;
    let endpoint = context
        .get::<AcpIntegrationService>()
        .map_err(io::Error::other)?
        .call(|service, _| service.0.clone())
        .map_err(io::Error::other)?;
    endpoint
        .serve(AcpTransport::new(tokio::io::stdin(), tokio::io::stdout()))
        .await
}

async fn wait_for_listener(address: SocketAddr) -> io::Result<()> {
    let deadline = Duration::from_secs(60);
    let started = std::time::Instant::now();
    while started.elapsed() < deadline {
        if TcpStream::connect(address).await.is_ok() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err(io::Error::other(
        "the Core listener did not become ready in time",
    ))
}

pub(super) async fn finish_shutdown(
    service: impl Future<Output = io::Result<()>>,
) -> io::Result<()> {
    tokio::time::timeout(Duration::from_secs(5), service)
        .await
        .unwrap_or(Ok(()))
}

#[cfg(test)]
#[path = "../../tests/unit/cli/acp/shutdown.rs"]
mod shutdown_tests;
