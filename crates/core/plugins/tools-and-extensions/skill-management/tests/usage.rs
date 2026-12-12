//! 技能管理插件挂载后，技能和命令的使用记录经配置插件保存在全局状态文件里。
//!
//! 记录使用的调用方（斜杠命令的展开、Skill 工具）只调用同步的
//! `usage::record_usage`，由插件装入的存储在后台完成保存。

use codeagent_plugin_configuration_and_feature_flags::{SettingsPlugin, settings::SettingsPaths};
use codeagent_plugin_skill_management::{SkillConfig, SkillPlugin};
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use serde_json::Value;
use std::time::{Duration, Instant};
use tokio::runtime::Handle;

fn read(path: &std::path::Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap())
        .unwrap_or_else(|error| panic!("{} must be valid JSON: {error}", path.display()))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uses_are_recorded_in_the_global_store_through_the_settings_plugin() {
    let directory = tempfile::tempdir().unwrap();
    let home = directory.path().join("user");
    std::fs::create_dir_all(home.join(".cac")).unwrap();
    let global_store = home.join(".cac.json");
    let runtime = Runtime::new(Handle::current());
    let paths = SettingsPaths {
        user_dir: home.join(".cac"),
        additional_dir: None,
        home_dir: home,
    };
    runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(SettingsPlugin, Some(paths))
                .expect("the settings plugin must prepare"),
        )
        .await
        .unwrap();
    let config = SkillConfig::new(
        directory.path().join("skills"),
        directory.path().join("project-skills"),
    );
    let fiber = runtime
        .context()
        .spawn(PreparedPlugin::prepare(SkillPlugin, config).unwrap())
        .await
        .unwrap();

    // 像斜杠命令和 Skill 工具那样记录一次使用。
    codeagent_extension_assets::usage::record_usage("deploy");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if codeagent_extension_assets::usage::usage_stats()
            .get("deploy")
            .is_some_and(|stat| stat.usage_count == 1)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the use was not recorded: {:?}",
            codeagent_extension_assets::usage::usage_stats()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        read(&global_store)["skillUsage"]["deploy"]["usageCount"],
        1_i64
    );

    // 插件退役后撤下存储，之后的使用不再记录。
    fiber.dispose().await.unwrap();
    codeagent_extension_assets::usage::record_usage("review");
    assert!(codeagent_extension_assets::usage::usage_stats().is_empty());
}
