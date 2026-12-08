//! 可在线切换的已签名原生 Provider 和服务调度器共用实例生命周期。

use super::LocalService;
use crate::scheduler::{NativeDispatch, SchedulerSettings};
use codeagent_plugin_agent_runtime::v1::agent_loop::KernelTextGateway;
use std::{future::Future, io, sync::Arc};

impl LocalService {
    /// 以 Worker 路由装配服务。显式停用模型时仍提供 Session 和运维接口。
    pub async fn serve_with_online_worker_provider<G: KernelTextGateway + 'static>(
        mut self,
        gateway: G,
        stop: impl Future<Output = ()> + Send + 'static,
    ) -> io::Result<()> {
        if self.maintenance {
            return self.serve(stop, None).await;
        }
        self.require_no_wasi_routes()?;
        let runtime = self
            .plugin_admin
            .clone()
            .filter(|runtime| runtime.is_provider())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "online Worker Provider must be configured",
                )
            })?;
        let gateway = self.bind_tool_gateway(gateway).await?;
        let dispatch = Arc::new(NativeDispatch {
            runtime,
            gateway,
            checkpoint_key: self.checkpoint_key.take(),
            settings: SchedulerSettings::from(&self.runtime_profile),
        });
        let admission = dispatch.clone();
        self.state.admission_provider =
            Some(Arc::new(move || Some(admission.admission_identity())));
        let tool_runtime = self.tool_runtime();
        super::runtime_plugins::mount_agent_runtime(
            &mut self.runtime,
            tool_runtime.as_deref(),
            &mut self.state,
            &self.data_dir,
        )
        .await?;
        self.serve(
            stop,
            Some(Box::new(move |state, signal| {
                Box::pin(async move { dispatch.run(state, signal).await })
            })),
        )
        .await
    }
}
