//! 过期清理的配置与定期触发（AR-SA-05）。
//!
//! - 默认关闭：只有配置里显式给出 `cleanupPeriodDays`（正整数，单位为天）才启用清理，删除
//!   修改时间早于 N 天的会话。没有配置这一项、配置为 `0`、负数或非整数都按关闭处理，没有
//!   兜底的默认天数。
//! - 读取口径：这一项是全局配置，清理也面向全部会话，所以不绑定某个会话的工作区，按当前
//!   进程目录绑定（配置服务据此给出全局层）。配置服务缺席或读不出来时同样按关闭处理。
//! - 定期触发：[`run_periodic`] 启动时先清理一次，之后每隔一个周期重新读取配置并清理一次，
//!   所以修改配置（包括改回 `0`）最迟在下一个周期生效。触发任务属于归档插件的运行代次，
//!   代次结束时随之停止。
//!
//! 为了让测试不依赖真实的配置插件，读取入口是 [`CleanupPeriodSource`] 端口；生产实现
//! [`GlobalCleanupPeriod`] 只是 `SettingsProvider` 的一层薄包装。

use configuration_and_feature_flags_contracts::services::{ConfigSchemaRegistry, SettingsProvider};
use configuration_and_feature_flags_contracts::settings::{
    ConfigRead, FieldSpec, Registration, SettingsError, WorkspaceBinding,
};
use context_management_contracts::BoxFuture;
use context_management_contracts::session::session_archive::{CleanupResult, SessionArchiveApi};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::MissedTickBehavior;

use super::SessionArchive;

/// 本插件拥有的配置字段：会话保留天数。
pub const CLEANUP_PERIOD_KEY: &str = "cleanupPeriodDays";

/// 配置字段的拥有者标识：注册 `FieldSpec` 时使用（插件标识，不带 `codeagent.` 前缀）。
pub const SETTINGS_OWNER: &str = "session-archive";

/// 一天的秒数。
const SECONDS_PER_DAY: u64 = 24_u64 * 60_u64 * 60_u64;

/// 保留天数的上限（100 年）：配置服务据此拒绝明显写错的值。
const MAX_PERIOD_DAYS: f64 = 36_500.0_f64;

/// 定期清理的默认周期：启动时先清理一次，之后每天一次。
pub const CLEANUP_INTERVAL: Duration = Duration::from_secs(SECONDS_PER_DAY);

/// 让配置服务认识 `cleanupPeriodDays`：没有登记的配置项不会出现在读取结果里。
pub fn register_fields(registry: &ConfigSchemaRegistry) -> Result<(), SettingsError> {
    registry.register_fields(Registration::new(
        SETTINGS_OWNER,
        [FieldSpec::integer(CLEANUP_PERIOD_KEY).range(0.0_f64, MAX_PERIOD_DAYS)],
    ))
}

/// 从合并后的配置里取保留天数：只有正整数才算启用，其余都是关闭。
pub fn period_days_from_effective(effective: &Value) -> Option<u64> {
    effective
        .get(CLEANUP_PERIOD_KEY)
        .and_then(Value::as_i64)
        .filter(|days| *days > 0)
        .and_then(|days| u64::try_from(days).ok())
}

/// 读取保留天数的端口。
pub trait CleanupPeriodSource: Send + Sync {
    /// 当前配置的保留天数；`None` 表示清理关闭。
    fn cleanup_period_days<'a>(&'a self) -> BoxFuture<'a, Option<u64>>;
}

/// 生产实现：经配置服务的 `SettingsProvider` 读取全局配置。
pub struct GlobalCleanupPeriod {
    provider: SettingsProvider,
}

impl GlobalCleanupPeriod {
    /// 用配置服务提供者构造读取器。
    pub fn new(provider: SettingsProvider) -> Self {
        Self { provider }
    }
}

impl CleanupPeriodSource for GlobalCleanupPeriod {
    fn cleanup_period_days<'a>(&'a self) -> BoxFuture<'a, Option<u64>> {
        Box::pin(async move {
            // 清理面向全部会话，没有工作目录可绑定：用当前进程目录，相当于只读取全局配置。
            let directory = std::env::current_dir().unwrap_or_default();
            let workspace = self
                .provider
                .bind_workspace(WorkspaceBinding {
                    root: directory.clone(),
                    directory,
                    enabled_sources: None,
                    flag_document: None,
                })
                .await
                .ok()?;
            let read = self.provider.read_config(&workspace, None).await.ok()?;
            let ConfigRead::Workspace(view) = read else {
                return None;
            };
            let effective = serde_json::to_value(&view.effective).ok()?;
            period_days_from_effective(&effective)
        })
    }
}

/// 按配置执行一次过期清理；清理关闭时什么都不做，返回 `None`。
pub async fn cleanup_configured(
    archive: &SessionArchive,
    source: Option<&dyn CleanupPeriodSource>,
) -> Option<CleanupResult> {
    let days = source?.cleanup_period_days().await?;
    let older_than = Duration::from_secs(days.saturating_mul(SECONDS_PER_DAY));
    Some(archive.cleanup_expired_sessions(older_than).await)
}

/// 定期清理：启动时先清理一次，之后每个周期重新读取配置并清理一次。
///
/// `source` 为 `None`（配置服务缺席）时清理始终关闭，任务仍然按周期空转，开销可以忽略。
pub async fn run_periodic(
    archive: SessionArchive,
    source: Option<Arc<dyn CleanupPeriodSource>>,
    interval: Duration,
) {
    let mut ticks = tokio::time::interval(interval);
    // 系统休眠等原因错过的周期不补跑。
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        ticks.tick().await;
        cleanup_configured(&archive, source.as_deref()).await;
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session_archive/cleanup_tests.rs"]
mod cleanup_tests;
