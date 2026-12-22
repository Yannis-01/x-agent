//! 工作目录信任读写的业务端口与实现。
//!
//! 信任状态由 `workspace_management` 插件的 `WorkspaceService` 维护（`~/.cac.json` 的
//! `projects[<规范化目录键>].hasTrustDialogAccepted`，父目录受信任时子目录继承）。插件边界允许其他
//! 插件直接依赖该插件 crate 调用 Workspace 服务，所以这里**不另造查询逻辑**：本模块只是把
//! `WorkspaceService::is_trusted` 适配成业务层使用的端口，业务组件（`cd`、状态栏命令）因此可以在
//! 单元测试里替换成替身，生产装配则由插件适配层注入真实服务。
//!
//! 判定遵循失败关闭：端口缺席（宿主没有挂载 `workspace_management`）或查询失败一律按「未受信任」
//! 处理，不推断目录受信任。`cd` 与状态栏命令都会把用户配置的目录或命令变成实际动作，缺少信任来源
//! 时放行等于把安全性建立在一次装配失败上。`cd` 带 `trust=true` 时经同一端口把目标目录登记为
//! 受信任（委托 `WorkspaceService::set_trust`，不另造写入逻辑）。
//!
//! [`CwdEventSink`]: crate::codeagent::session_meta_cwd::CwdEventSink
//! [`StatuslineRunner`]: crate::codeagent::session_statusline::StatuslineRunner

use codeagent_plugin_workspace_management::WorkspaceService;
use context_management_contracts::BoxFuture;
use std::fmt;
use std::path::Path;

/// 信任判定的日志 target。
const LOG_TARGET: &str = "codeagent_session_trust";

/// 查询一个目录是否已被用户信任的端口。
pub trait DirectoryTrust: Send + Sync {
    /// 目录是否受信任。
    ///
    /// 查询不可用时返回 [`TrustUnavailable`]（服务缺席、已退役或读不出信任状态），调用方按
    /// 未受信任处理，而不是把错误外溢成 `cd` 或状态栏的失败。
    fn is_trusted<'a>(
        &'a self,
        directory: &'a Path,
    ) -> BoxFuture<'a, Result<bool, TrustUnavailable>>;

    /// 把目录登记为受信任（写入全局信任配置）。
    ///
    /// 写入不可用（服务缺席、已退役或存储拒绝）时返回 [`TrustUnavailable`]。
    fn trust_directory<'a>(
        &'a self,
        directory: &'a Path,
    ) -> BoxFuture<'a, Result<(), TrustUnavailable>>;
}

/// 生产实现：把 `WorkspaceService::is_trusted` 的结论交给业务层。
impl DirectoryTrust for WorkspaceService {
    fn is_trusted<'a>(
        &'a self,
        directory: &'a Path,
    ) -> BoxFuture<'a, Result<bool, TrustUnavailable>> {
        Box::pin(async move {
            WorkspaceService::is_trusted(self, directory)
                .await
                .map_err(|error| TrustUnavailable::new(error.to_string()))
        })
    }

    fn trust_directory<'a>(
        &'a self,
        directory: &'a Path,
    ) -> BoxFuture<'a, Result<(), TrustUnavailable>> {
        Box::pin(async move {
            WorkspaceService::set_trust(self, directory, true)
                .await
                .map(|_| ())
                .map_err(|error| TrustUnavailable::new(error.to_string()))
        })
    }
}

/// 信任查询不可用的原因。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrustUnavailable(String);

impl TrustUnavailable {
    /// 用原因构造。原因会进入日志，调用方不要放本机绝对路径。
    pub fn new(reason: impl Into<String>) -> Self {
        Self(reason.into())
    }

    /// 原因文本。
    pub fn reason(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TrustUnavailable {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for TrustUnavailable {}

/// 判定目录是否受信任：端口缺席或查询失败按未受信任处理（失败关闭）。
///
/// 缺席记 debug（宿主没有挂载 `workspace_management`，例如精简装配与测试），查询失败记 warn（宿主
/// 提供了端口但当前解析不到信任服务，属于需要留痕的降级）。
pub async fn directory_trusted(trust: Option<&dyn DirectoryTrust>, directory: &Path) -> bool {
    let Some(trust) = trust else {
        agent_telemetry::event!(Debug, "workspace_trust_source_absent");
        tracing::debug!(
            target: LOG_TARGET,
            "workspace_trust_source_absent"
        );
        return false;
    };
    match trust.is_trusted(directory).await {
        Ok(trusted) => trusted,
        Err(error) => {
            agent_telemetry::event!(Warn, "workspace_trust_query_failed");
            tracing::warn!(
                target: LOG_TARGET,
                reason = error.reason(),
                "workspace_trust_query_failed"
            );
            false
        }
    }
}

/// 把目录登记为受信任：端口缺席或写入失败都返回原因，调用方决定是否继续。
pub async fn trust_directory(
    trust: Option<&dyn DirectoryTrust>,
    directory: &Path,
) -> Result<(), TrustUnavailable> {
    let Some(trust) = trust else {
        agent_telemetry::event!(Debug, "workspace_trust_source_absent");
        tracing::debug!(
            target: LOG_TARGET,
            "workspace_trust_source_absent"
        );
        return Err(TrustUnavailable::new("workspace trust source is absent"));
    };
    trust.trust_directory(directory).await
}
