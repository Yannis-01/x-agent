//! 磁盘空间策略的校验与后台触发。

use std::time::Duration;

use context_management_contracts::session::session_media::{MediaError, MediaSpaceControl};
use tokio::time::MissedTickBehavior;

use super::path::normalize_media_subtype;
use super::session_media::SessionMedia;

/// 后台策略执行的默认周期：10 分钟。
pub const DEFAULT_ENFORCE_INTERVAL: Duration = Duration::from_secs(10_u64 * 60_u64);

/// 规范化并校验空间策略：子类型去空白，三个上限至少给出一个。
pub fn normalize_space_control(
    control: MediaSpaceControl,
) -> Result<MediaSpaceControl, MediaError> {
    let subtype = normalize_media_subtype(control.subtype.as_deref())?;
    if control.max_entries.is_none() && control.max_bytes.is_none() && control.max_age.is_none() {
        return Err(MediaError::Rejected(
            "media space control must set max_entries, max_bytes or max_age".to_owned(),
        ));
    }
    Ok(MediaSpaceControl { subtype, ..control })
}

/// 按周期执行空间策略；没有注册策略时每次触发都直接返回。
///
/// 任务属于插件的运行代次，插件停止时随代次取消；系统休眠错过的周期不补跑。
pub async fn run_periodic(media: SessionMedia, interval: Duration) {
    let interval = if interval.is_zero() {
        DEFAULT_ENFORCE_INTERVAL
    } else {
        interval
    };
    let mut ticks = tokio::time::interval(interval);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    // 注册策略时已经执行过一次；后台任务先等一个周期。
    ticks.tick().await;
    loop {
        ticks.tick().await;
        if let Err(error) = media.enforce_space().await {
            agent_telemetry::event!(Warn, "session_media_space_enforcement_failed");
            tracing::warn!(
                target: "codeagent_session_media",
                { "error.type" = crate::diagnostics::media_error_type(&error) },
                "session_media_space_enforcement_failed"
            );
        }
    }
}
