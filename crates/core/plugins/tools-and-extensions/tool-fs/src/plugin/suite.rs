//! The whole file tool suite as one Cordis plugin. Each tool installs its own
//! rewriter and before policy inside this generation through the owned
//! installer, then requires the exact receipts it produced.
use super::file_registration::FileRegistration;
use crate::{ReadUtf8Options, WriteOptions, edit, kia_files::KiaFileInterceptor, read_utf8, write};
use codeagent_plugin_tool_runtime::{
    ToolBeforePolicyConfig, ToolBeforePolicyPlugin, ToolInputRewriterConfig,
    ToolInputRewriterPlugin,
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError};
use fs_contracts::FileSystemService;
use std::sync::{Arc, OnceLock};
use tool_execution_contracts::{
    ScopeKey, ToolBeforeEvaluator, ToolCatalog, ToolPolicyId, ToolRegistrationOptions,
    ToolRuntimeError, ToolRuntimeService,
};

/// Trusted assembly of the whole file tool suite.
#[derive(Clone)]
pub struct ToolFsConfig {
    pub scope: ScopeKey,
    pub read: ToolRegistrationOptions,
    pub write: ToolRegistrationOptions,
    pub edit: ToolRegistrationOptions,
    pub read_options: ReadUtf8Options,
    pub write_options: WriteOptions,
    pub edit_options: WriteOptions,
    /// Crate-local interception port; the real provider is owned by the
    /// base-service side.
    pub kia: Arc<dyn KiaFileInterceptor>,
}

pub struct ToolFsPlugin;

#[derive(Debug, thiserror::Error)]
pub enum ToolFsPluginError {
    #[error(transparent)]
    Dependency(#[from] cordis_plugin_sdk::ServiceLookupError),
    #[error(transparent)]
    Runtime(#[from] ToolRuntimeError),
    #[error(transparent)]
    Installer(#[from] codeagent_plugin_tool_runtime::ToolRuntimeProviderError),
    #[error(transparent)]
    Resource(#[from] ResourceError),
}

impl Plugin for ToolFsPlugin {
    type Config = ToolFsConfig;
    type Input = Self::Config;
    type PrepareError = ToolRuntimeError;
    type ApplyError = ToolFsPluginError;

    fn name(&self) -> &str {
        "codeagent.tool.fs.suite"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        config.read_options.validate()?;
        config.write_options.validate()?;
        config.edit_options.validate()?;
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<ToolRuntimeService>()
            .require::<FileSystemService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let runtime = context.service_snapshot::<ToolRuntimeService>()?;
        let fs = context.service_snapshot::<FileSystemService>()?;
        let owner = context.cancellation();
        // Read、Write、Edit 共用一份登记表，先读后写在套件内生效。
        let reads = Arc::new(super::read_registry::ReadRegistry::default());

        let read_rewrite = install_rewriter(
            &context,
            &config.scope,
            crate::read_utf8_rewriter(config.read_options.clone()),
        )
        .await?;
        let read_registration = Arc::new(OnceLock::new());
        let read_before = ToolPolicyId::new();
        install_before(
            &context,
            &config.scope,
            read_before.clone(),
            crate::read_utf8_before(
                config.read_options.clone(),
                config.kia.clone(),
                owner.clone(),
                read_registration.clone(),
            ),
        )
        .await?;
        let definition = read_utf8::definition(
            Arc::new(config.read_options.clone()),
            fs.clone(),
            config.kia.clone(),
            owner.clone(),
            Some(reads.clone()),
            Vec::new(),
            read_rewrite,
            read_before,
        )?;
        let receipt = runtime.register(&config.scope, definition, config.read.clone())?;
        let _ = read_registration.set(receipt.reference());
        defer_registration(&context, "read-utf8-registration", runtime.clone(), receipt)?;

        let write_rewrite = install_rewriter(
            &context,
            &config.scope,
            crate::write_rewriter(config.write_options.clone()),
        )
        .await?;
        let write_registration = Arc::new(OnceLock::new());
        let write_before = ToolPolicyId::new();
        install_before(
            &context,
            &config.scope,
            write_before.clone(),
            crate::write_before(
                config.write_options.clone(),
                config.kia.clone(),
                owner.clone(),
                write_registration.clone(),
            ),
        )
        .await?;
        let definition = write::definition(
            Arc::new(config.write_options.clone()),
            fs.clone(),
            config.kia.clone(),
            owner.clone(),
            Some(reads.clone()),
            Vec::new(),
            write_rewrite,
            write_before,
        )?;
        let receipt = runtime.register(&config.scope, definition, config.write.clone())?;
        let _ = write_registration.set(receipt.reference());
        defer_registration(&context, "write-registration", runtime.clone(), receipt)?;

        let edit_rewrite = install_rewriter(
            &context,
            &config.scope,
            crate::edit_rewriter(config.edit_options.clone()),
        )
        .await?;
        let edit_registration = Arc::new(OnceLock::new());
        let edit_before = ToolPolicyId::new();
        install_before(
            &context,
            &config.scope,
            edit_before.clone(),
            crate::edit_before(
                config.edit_options.clone(),
                config.kia.clone(),
                owner.clone(),
                edit_registration.clone(),
            ),
        )
        .await?;
        let definition = edit::definition(
            Arc::new(config.edit_options.clone()),
            fs,
            config.kia.clone(),
            owner,
            Some(reads),
            Vec::new(),
            edit_rewrite,
            edit_before,
        )?;
        let receipt = runtime.register(&config.scope, definition, config.edit.clone())?;
        let _ = edit_registration.set(receipt.reference());
        defer_registration(&context, "edit-registration", runtime, receipt)?;
        Ok(())
    }
}

async fn install_rewriter(
    context: &PluginRunContext,
    scope: &ScopeKey,
    rewriter: tool_execution_contracts::ToolInputRewriter,
) -> Result<tool_execution_contracts::ToolInputRewriteRegistration, ToolFsPluginError> {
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

async fn install_before(
    context: &PluginRunContext,
    scope: &ScopeKey,
    id: ToolPolicyId,
    evaluator: ToolBeforeEvaluator,
) -> Result<(), ToolFsPluginError> {
    ToolBeforePolicyPlugin::install_owned(
        context.clone(),
        &ToolBeforePolicyConfig {
            id,
            scope: scope.clone(),
            priority: 0,
            middleware: Vec::new(),
            evaluator,
        },
    )
    .await?;
    Ok(())
}

fn defer_registration(
    context: &PluginRunContext,
    label: &str,
    runtime: Arc<ToolRuntimeService>,
    receipt: tool_execution_contracts::ToolRegistration,
) -> Result<(), ToolFsPluginError> {
    let owned = FileRegistration::new(runtime, receipt);
    context
        .defer(label.to_owned(), move || async move { owned.unregister() })
        .map_err(ResourceError::from)?;
    Ok(())
}
