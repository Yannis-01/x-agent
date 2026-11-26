//! 插件管理能力公开的数据、版本约束和只读包视图。
mod compatibility;
mod dependencies;
mod manifest;
mod routing;
mod state_schema;
pub use state_schema::{StateSchemaError, VerifiedStateSchema};
pub mod version_range;
pub use compatibility::*;
pub use dependencies::*;
pub use manifest::*;
pub use routing::*;

/// 只读工件视图不授予执行权限。安装、签名信任及路由准入由管理插件核验。
pub trait PackageView: std::any::Any + Send + Sync {
    fn plugin(&self) -> &VerifiedPlugin;
    fn artifact(&self) -> (&str, &[u8]);
    fn files(&self) -> Box<dyn Iterator<Item = (&str, &[u8])> + '_>;
    fn manifest_sha256(&self) -> &str;
    fn package_sha256(&self) -> &str;
    fn signature_sha256(&self) -> &str;
}

pub trait PluginRouting {
    fn preflight_candidate_start(&self, plugin_id: &str, version: &str) -> Result<(), RouteError>;
    fn bind_verified_package(&mut self, package: &dyn PackageView) -> Result<(), RouteError>;
    fn manifest(&self, plugin_id: &str, version: &str) -> Result<&PluginManifest, RouteError>;
    fn start_candidate(
        &mut self,
        plugin_id: &str,
        version: &str,
    ) -> Result<CandidateAttempt, RouteError>;
    fn start_candidate_from_plan(
        &mut self,
        plan: &LoadPlan,
        plugin: &PluginIdentity,
    ) -> Result<CandidateAttempt, RouteError>;
    fn confirm_candidate_ready(&mut self, attempt: &CandidateAttempt) -> Result<(), RouteError>;
    fn fail_candidate(&mut self, attempt: &CandidateAttempt) -> Result<(), RouteError>;
    fn promote(&mut self, plugin_id: &str, version: &str) -> Result<(), RouteError>;
    fn promote_plan(&mut self, plan: &LoadPlan) -> Result<(), RouteError>;
    fn withdraw_running_attempt(&mut self, attempt: &CandidateAttempt) -> Result<(), RouteError>;
    fn rollback_running_attempts(
        &mut self,
        attempts: &[(&CandidateAttempt, &CandidateAttempt)],
    ) -> Result<Vec<PluginIdentity>, RouteError>;
}
