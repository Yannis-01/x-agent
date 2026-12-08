//! 审批风险解释组件：声明模型服务依赖并发布解释服务，不持有审批状态。
use crate::contracts::services::permission_approval::ExplainPermissionService;
use crate::permission_approval::explain_permission::ModelPermissionExplainer;
use codeagent_plugin_permission::permission_evaluate::complete_model_text::{
    CompleteModelText, ModelServiceTextCompletion, share,
};
use codeagent_plugin_permission::permission_evaluate::read_permission_settings::SettingsPermissionReader;
use configuration_and_feature_flags_contracts::services::SettingsProvider;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};
use model_access_contracts::{LlmRuntimeService, inference::CallPurpose};
use std::{convert::Infallible, io, sync::Arc, time::Duration};

/// 解释请求等待模型的最长时间。
pub const EXPLAIN_TIMEOUT: Duration = Duration::from_secs(480);

/// 审批风险解释组件。
///
/// 审批状态组件不声明模型依赖，避免模型变化时重建待审批请求；解释需要访问模型，
/// 因此由本组件单独声明依赖并发布解释服务，它的重建不影响审批请求。
/// 解释通过对话运行时服务调用配置里的默认模型。
pub struct PermissionExplanationPlugin;

impl Plugin for PermissionExplanationPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        ExplainPermissionService::NAME
    }

    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, (): &()) -> InjectSpec {
        InjectSpec::none()
            .require::<crate::contracts::services::permission_approval::PermissionApprovalService>()
            .require::<SettingsProvider>()
            .optional::<LlmRuntimeService>()
            .optional::<model_selection_contracts::services::ModelSelector>()
    }

    async fn apply(&self, ctx: PluginRunContext, (): &()) -> io::Result<()> {
        let context = ctx.context().clone();
        let provider = ctx
            .service_snapshot::<SettingsProvider>()
            .map_err(io::Error::other)?;
        let settings: Arc<
            dyn codeagent_plugin_permission::permission_evaluate::config::ReadPermissionSettings,
        > = Arc::new(SettingsPermissionReader::new((*provider).clone()));
        let completion: Arc<dyn CompleteModelText> = share(
            ModelServiceTextCompletion::new(context.clone())
                .with_role(core_contracts::ModelRole::Small)
                .with_purpose(CallPurpose::Auxiliary)
                .with_timeout(EXPLAIN_TIMEOUT),
        );
        ctx.provide(Arc::new(ExplainPermissionService::new(Arc::new(
            ModelPermissionExplainer::new(context, completion, settings),
        ))))
        .map_err(io::Error::other)?;
        Ok(())
    }
}
