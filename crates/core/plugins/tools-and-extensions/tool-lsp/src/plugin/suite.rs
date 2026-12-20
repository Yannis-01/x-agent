//! The LSP tool as one Cordis plugin. Registration is gated twice: the host
//! decides at assembly whether the tool is registered, and the language
//! service decides per turn whether it is connected.
use crate::lsp::{Gitignore, LspOptions, SharedGitignore};
use codeagent_plugin_tool_runtime::{
    ToolInputRewriterConfig, ToolInputRewriterPlugin, ToolPresentation, ToolSessionDiscoveryService,
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError};
use language_service_contracts::LanguageServiceHandle;
use std::sync::Arc;
use tool_execution_contracts::{
    ScopeKey, ToolCatalog, ToolRegistrationOptions, ToolRuntimeError, ToolRuntimeService,
};

/// Trusted assembly of the LSP tool.
#[derive(Clone)]
pub struct LspConfig {
    pub scope: ScopeKey,
    pub registration: ToolRegistrationOptions,
    pub options: LspOptions,
    /// 按调用解析当前的语言服务；宿主重新挂载后仍指向生效的那一版。
    pub language: LanguageServiceHandle,
    pub ignore: SharedGitignore,
    /// Registration gate, corresponding to `ENABLE_LSP_TOOL`. When false the
    /// plugin mounts but registers nothing, so the model never sees the tool.
    pub enabled: bool,
}

/// Registers LSP on the shared tool runtime and withdraws it on retire.
pub struct LspPlugin;

#[derive(Debug, thiserror::Error)]
pub enum LspPluginError {
    #[error(transparent)]
    Dependency(#[from] cordis_plugin_sdk::ServiceLookupError),
    #[error(transparent)]
    Runtime(#[from] ToolRuntimeError),
    #[error(transparent)]
    Installer(#[from] codeagent_plugin_tool_runtime::ToolRuntimeProviderError),
    #[error(transparent)]
    Resource(#[from] ResourceError),
}

impl Plugin for LspPlugin {
    type Config = LspConfig;
    type Input = Self::Config;
    type PrepareError = ToolRuntimeError;
    type ApplyError = LspPluginError;

    fn name(&self) -> &str {
        "codeagent.tool.lsp"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        config.options.validate()?;
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<ToolRuntimeService>()
            .require::<ToolSessionDiscoveryService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        if !config.enabled {
            return Ok(());
        }
        let runtime = context.service_snapshot::<ToolRuntimeService>()?;
        let discovery = context.service_snapshot::<ToolSessionDiscoveryService>()?;
        let rewrite = ToolInputRewriterPlugin::install_owned(
            context.clone(),
            &ToolInputRewriterConfig {
                scope: config.scope.clone(),
                priority: 0,
                rewriter: crate::plugin::lsp_rewriter(config.options.clone()),
            },
        )
        .await?;
        let definition = crate::lsp::definition(
            config.language.clone(),
            config.ignore.clone(),
            config.options.main_cwd.clone(),
            context.cancellation(),
            Vec::new(),
            rewrite,
        )?;
        // 声明为可延迟：开启延迟加载后，模型先经 `ToolSearch` 发现它再调用。
        let receipt = discovery.register(
            &config.scope,
            definition,
            config.registration.clone(),
            ToolPresentation {
                search_hint: Some(
                    "language server diagnostics hover definition and references".to_owned(),
                ),
                defer_loading: true,
            },
        )?;
        let owned = Registration {
            runtime,
            receipt: Some(receipt),
        };
        context
            .defer(
                "lsp-registration",
                move || async move { owned.unregister() },
            )
            .map_err(ResourceError::from)?;
        Ok(())
    }
}

/// Exact registration withdrawal for the LSP definition.
struct Registration {
    runtime: Arc<ToolRuntimeService>,
    receipt: Option<tool_execution_contracts::ToolRegistration>,
}
impl Registration {
    fn unregister(mut self) -> Result<(), ToolRuntimeError> {
        match self.receipt.take() {
            Some(receipt) => match self.runtime.unregister(&receipt) {
                Ok(_) | Err(ToolRuntimeError::Unavailable) => Ok(()),
                Err(error) => Err(error),
            },
            None => Ok(()),
        }
    }
}
impl Drop for Registration {
    fn drop(&mut self) {
        if let Some(receipt) = self.receipt.take() {
            let _ = self.runtime.unregister(&receipt);
        }
    }
}

/// A gitignore oracle that ignores nothing, for hosts that have no workspace
/// ignore rules to apply.
pub struct NoGitignore;
impl Gitignore for NoGitignore {
    fn is_ignored(&self, paths: &[std::path::PathBuf]) -> Vec<bool> {
        vec![false; paths.len()]
    }
}

/// Notify the language service that one document changed. The language service
/// host subscribes to tool results itself; this helper only exists for hosts
/// that forward file changes from their own event source.
pub async fn forward_file_edited(language: &LanguageServiceHandle, path: &std::path::Path) {
    // 宿主未发布时没有需要同步的服务。
    if let Some(language) = language.get() {
        language.did_change(path).await;
    }
}
