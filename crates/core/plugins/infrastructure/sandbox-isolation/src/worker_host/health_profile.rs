//! 跟随已经持久发布的健康策略；观察任务与 Worker 连接同生共退场。

use configuration_and_feature_flags_contracts::config::ConfigSnapshot;
use configuration_and_feature_flags_contracts::services::ProfileView;
use std::future::pending;

pub(crate) async fn follow(profile: Option<ProfileView>, mut apply: impl FnMut(&ConfigSnapshot)) {
    if let Some(profile) = profile {
        let mut updates = profile.subscribe();
        loop {
            let snapshot = updates.borrow_and_update().clone();
            apply(&snapshot);
            if updates.changed().await.is_err() {
                break;
            }
        }
    }
    // 配置观察结束不表示 Worker 连接失效，仍让传输和进程监督决定退场。
    pending::<()>().await;
}
