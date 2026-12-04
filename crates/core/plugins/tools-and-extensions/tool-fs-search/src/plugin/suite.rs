//! The whole search tool suite as one Cordis plugin. Glob and Grep install
//! their own rewriters inside this generation, then require the exact
//! receipts they produced.
use super::SearchRegistration;
use crate::{GlobOptions, GrepEngine, GrepEngineOptions, glob, grep::tool};
use codeagent_plugin_tool_runtime::{ToolInputRewriterConfig, ToolInputRewriterPlugin};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError};
use fs_contracts::FileSystemService;
use std::sync::Arc;
use subprocess_contracts::SubprocessExecutorService;
use tool_execution_contracts::{
    ScopeKey, ToolCatalog, ToolGuard, ToolPolicyId, ToolRegistrationOptions, ToolRuntimeError,
    ToolRuntimeService,
};

/// Trusted assembly of the whole search tool suite.
#[derive(Clone)]
pub struct ToolFsSearchConfig {
    pub scope: ScopeKey,
    pub glob: ToolRegistrationOptions,
    pub grep: ToolRegistrationOptions,
    pub glob_options: GlobOptions,
    pub grep_options: GrepEngineOptions,
    /// Before policies and guards owned by the host for the Grep definition.
    pub grep_required_before: Vec<ToolPolicyId>,
    pub grep_guards: Vec<ToolGuard>,
    /// Crate-local interception port; the real provider is owned by the
    /// base-service side.
    pub kia: Arc<dyn crate::kia_files::KiaFileInterceptor>,
}

pub struct ToolFsSearchPlugin;

#[derive(Debug, thiserror::Error)]
pub enum ToolFsSearchPluginError {
    #[error(transparent)]
    Dependency(#[from] cordis_plugin_sdk::ServiceLookupError),
    #[error(transparent)]
    Runtime(#[from] ToolRuntimeError),
    #[error(transparent)]
    Installer(#[from] codeagent_plugin_tool_runtime::ToolRuntimeProviderError),
    #[error(transparent)]
    Resource(#[from] ResourceError),
}

impl Plugin for ToolFsSearchPlugin {
    type Config = ToolFsSearchConfig;
    type Input = Self::Config;
    type PrepareError = ToolRuntimeError;
    type ApplyError = ToolFsSearchPluginError;

    fn name(&self) -> &str {
        "codeagent.tool.fs-search.suite"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        config.glob_options.validate()?;
        config.grep_options.validate()?;
        if config.grep_options.main_cwd.to_str().is_none() {
            return Err(ToolRuntimeError::InvalidDefinition {
                detail: "Grep requires a trusted UTF-8 cwd".into(),
            });
        }
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<ToolRuntimeService>()
            .require::<SubprocessExecutorService>()
            .require::<FileSystemService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let runtime = context.service_snapshot::<ToolRuntimeService>()?;
        let subprocess = context.service_snapshot::<SubprocessExecutorService>()?;
        let fs = context.service_snapshot::<FileSystemService>()?;

        let glob_rewrite = install_rewriter(
            &context,
            &config.scope,
            crate::glob_rewriter(config.glob_options.clone()),
        )
        .await?;
        let definition = glob::definition(
            Arc::new(config.glob_options.clone()),
            subprocess.clone(),
            context.cancellation(),
            glob_rewrite,
        )?;
        let receipt = runtime.register(&config.scope, definition, config.glob.clone())?;
        let owned = SearchRegistration::new(runtime.clone(), receipt);
        context
            .defer(
                "glob-registration",
                move || async move { owned.unregister() },
            )
            .map_err(ResourceError::from)?;

        let grep_rewrite = install_rewriter(
            &context,
            &config.scope,
            crate::grep_rewriter(config.grep_options.clone()),
        )
        .await?;
        let engine = GrepEngine::new(
            config.grep_options.clone(),
            subprocess,
            config.kia.clone(),
            fs,
        )?;
        let definition = tool::definition(
            engine,
            context.cancellation(),
            grep_rewrite,
            config.grep_required_before.clone(),
            config.grep_guards.clone(),
        )?;
        let receipt = runtime.register(&config.scope, definition, config.grep.clone())?;
        let owned = SearchRegistration::new(runtime, receipt);
        context
            .defer(
                "grep-registration",
                move || async move { owned.unregister() },
            )
            .map_err(ResourceError::from)?;
        Ok(())
    }
}

async fn install_rewriter(
    context: &PluginRunContext,
    scope: &ScopeKey,
    rewriter: tool_execution_contracts::ToolInputRewriter,
) -> Result<tool_execution_contracts::ToolInputRewriteRegistration, ToolFsSearchPluginError> {
    Ok(ToolInputRewriterPlugin::install_owned(
        context.clone(),
        &ToolInputRewriterConfig {
            scope: scope.clone(),
            priority: 0,
            rewriter,
        },
    )
    .await?)
}
