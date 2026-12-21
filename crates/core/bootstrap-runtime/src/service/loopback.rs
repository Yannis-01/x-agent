//! 回环模型的工具网关与在线调度装配。

use super::{LocalService, ReasonCode, model_credentials::ModelCredentials};
use crate::mock_runtime::agent_loop::KernelTextGateway;
use codeagent_plugin_model_providers::{
    LoopbackModelPlugin, LoopbackModelProvider, LoopbackModelService,
};
use codeagent_plugin_tool_runtime::{
    TextToolCatalog, TextToolCatalogPlugin, ToolGatewayPlugin, ToolGatewayService,
};
use std::{future::Future, io, sync::Arc};

impl LocalService {
    pub(super) fn require_no_wasi_routes(&self) -> io::Result<()> {
        if self.wasi_online.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "configured WASI routes require a loopback model",
            ));
        }
        Ok(())
    }

    pub(super) async fn bind_tool_gateway<G: KernelTextGateway + 'static>(
        &mut self,
        gateway: G,
    ) -> io::Result<ToolGatewayService> {
        let service = self
            .runtime
            .mount_service::<_, ToolGatewayService>(ToolGatewayPlugin::new(), gateway)
            .await;
        match service {
            Ok(service) => Ok(service.as_ref().clone()),
            Err(error) => {
                self.abort_startup(ReasonCode::RuntimeUnavailable).await;
                Err(error)
            }
        }
    }

    /// 与工具路由指纹一起固定配置，供普通模型请求与审批恢复共用。
    pub async fn serve_with_loopback_model<G: KernelTextGateway + 'static>(
        mut self,
        mut provider: LoopbackModelProvider,
        gateway: G,
        tool_fingerprint: Option<[u8; 32]>,
        stop: impl Future<Output = ()> + Send + 'static,
    ) -> io::Result<()> {
        if self.maintenance {
            return self.serve(stop, None).await;
        }
        let credentials = self.state.model_credentials.take().unwrap_or_else(|| {
            let store = self
                .state
                .storage
                .clone()
                .expect("loopback service uses SQLite");
            Arc::new(ModelCredentials::new(
                store,
                provider.clone(),
                self.instance_lock.clone(),
            ))
        });
        if provider.has_static_bearer() {
            // 可信旧启动器仍可使用环境凭据，但不能覆盖已提交的版本化密钥。
            let check = credentials.clone();
            if !tokio::task::spawn_blocking(move || check.allows_static_bearer())
                .await
                .map_err(io::Error::other)?
                .map_err(io::Error::other)?
            {
                self.abort_startup(ReasonCode::InvalidConfiguration).await;
                return Err(io::Error::other(
                    "static bearer conflicts with versioned model credentials",
                ));
            }
        } else {
            provider = provider.with_credential_resolver(credentials.clone());
            self.state.model_credentials = Some(credentials);
        }
        let worker = self
            .plugin_admin
            .clone()
            .filter(|runtime| runtime.text_tool_operation().is_some());
        let online = worker.is_some() || self.wasi_online.is_some();
        let mut operations = self
            .wasi_online
            .as_ref()
            .map_or_else(Vec::new, |wasi| wasi.operations().to_vec());
        if let Some(operation) = worker
            .as_ref()
            .and_then(|runtime| runtime.text_tool_operation())
        {
            operations.push(operation);
        }
        for &operation in &operations {
            provider = provider.without_text_tool(operation);
        }
        if !online && let Some(fingerprint) = tool_fingerprint {
            provider = provider.with_tool_fingerprint(fingerprint);
        }
        let catalog = match self
            .runtime
            .mount_service::<_, TextToolCatalog>(TextToolCatalogPlugin, ())
            .await
        {
            Ok(catalog) => catalog,
            Err(error) => {
                self.abort_startup(ReasonCode::RuntimeUnavailable).await;
                return Err(error);
            }
        };
        provider = provider.with_tool_catalog(catalog);
        // 调度配置与探针分别保留发布代次，探针不会持有凭据解析器。
        let provider = match self
            .runtime
            .mount_service::<_, LoopbackModelService>(LoopbackModelPlugin, provider)
            .await
        {
            Ok(service) => service.as_ref().clone(),
            Err(error) => {
                self.abort_startup(ReasonCode::RuntimeUnavailable).await;
                return Err(error);
            }
        };
        let probe = provider.probe_handle();
        if let Some(credentials) = &self.state.model_credentials
            && let Err(error) = credentials.bind_probe(probe.clone())
        {
            self.abort_startup(ReasonCode::RuntimeUnavailable).await;
            return Err(error);
        }
        if online {
            let gateway = self.bind_tool_gateway(gateway).await?;
            let dispatch = Arc::new(crate::scheduler::OnlineDispatch {
                base_provider: provider,
                base_gateway: gateway,
                base_fingerprint: tool_fingerprint,
                worker,
                wasi: self.wasi_online.clone(),
                gated_operations: operations,
                checkpoint_key: self.checkpoint_key.take(),
                settings: crate::scheduler::SchedulerSettings::from(&self.runtime_profile),
            });
            let admission = dispatch.clone();
            self.state.admission_provider = Some(Arc::new(move || admission.admission_identity()));
            return self
                .serve(
                    stop,
                    Some(Box::new(move |input, signal| {
                        Box::pin(async move {
                            dispatch
                                .run(input.state, input.maintenance_dispatch, signal)
                                .await
                        })
                    })),
                )
                .await;
        }
        self.publish_fixed_model(codeagent_plugin_cac_llm::fixed_provider_catalog(
            provider.model_ref(),
            Arc::new(provider.clone()),
        )?)
        .await?;
        let model_route = crate::model_inference::bound_loopback_provider(&provider);
        self.serve_with_model_inner(
            provider,
            LoopbackModelService::is_active,
            Some(model_route),
            gateway,
            stop,
        )
        .await
    }
}
