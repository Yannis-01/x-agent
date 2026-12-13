//! 验证环境服务关闭时的权限判断。子进程只改变自己的启动参数和环境。
pub mod support;

use codeagent_plugin_permission::contracts::permission::{ModeSelection, PermissionError};
use std::{env, process::Command};
use support::permission_evaluate::{mount_environment, mount_permission, runtime, session_modes};

#[tokio::test]
async fn bypass_requires_a_live_environment_without_the_disable_flag() {
    const CHILD: &str = "CODEAGENT_TEST_BYPASS_ENVIRONMENT";
    const DISABLE: &str = "CODEAGENT_DISABLE_BYPASS_PERMISSIONS_MODE";
    let Ok(scenario) = env::var(CHILD) else {
        for flag in [None, Some(""), Some("1")] {
            let mut child = Command::new(env::current_exe().unwrap());
            child.args([
                "--exact",
                "bypass_requires_a_live_environment_without_the_disable_flag",
            ]);
            if let Some(value) = flag {
                child.env(CHILD, "disabled").env(DISABLE, value);
            } else {
                child.env(CHILD, "enabled").env_remove(DISABLE);
            }
            assert!(child.status().unwrap().success());
        }
        return;
    };

    let runtime = runtime();
    let root = runtime.context();
    let permission = mount_permission(&root, vec![]).await;
    let modes = session_modes(&root);
    let select = |session: &str| {
        modes.set_session_permission_mode(ModeSelection::new(session, "bypassPermissions"))
    };
    assert!(matches!(
        select("before").await,
        Err(PermissionError::ModeUnavailable(_))
    ));

    let environment = mount_environment(&root).await;
    let active = select("active").await;
    if scenario == "enabled" {
        assert_eq!(active.unwrap().binding.mode_id, "bypassPermissions");
    } else {
        assert!(matches!(active, Err(PermissionError::ModeUnavailable(_))));
    }
    environment.dispose().await.unwrap();
    assert!(matches!(
        select("after").await,
        Err(PermissionError::ModeUnavailable(_))
    ));
    permission.dispose().await.unwrap();
}
