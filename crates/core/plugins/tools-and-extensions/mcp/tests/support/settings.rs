//! 让测试里的全局状态文件位于临时目录。
//!
//! MCP 的用户级和项目本地服务器由配置插件保存在主目录下的 `~/.cac.json` 里。
//! 测试挂载真实的配置插件，把它的主目录指向临时目录：既不读写真实的主目录，
//! 也覆盖了两个插件真实的配合方式。主目录是 `<临时目录>/user`，用户级设置在
//! `<主目录>/.cac/settings.json`，全局状态文件在 `<主目录>/.cac.json`。

// 每个测试程序只用到这个模块的一部分。
#![allow(dead_code)]

use codeagent_plugin_configuration_and_feature_flags::{SettingsPlugin, settings::SettingsPaths};
use configuration_and_feature_flags_contracts::services::SettingsWriter;
use configuration_and_feature_flags_contracts::settings::{
    SettingsEdit, SettingsMutation, SettingsValue,
};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{Context, PreparedPlugin, ServiceVisibility};
use serde_json::Value;

/// 测试用的主目录。
pub struct Home {
    /// 临时目录，丢弃时删除其中的全部内容。
    _directory: tempfile::TempDir,
    /// 用户级设置文件 `<主目录>/.cac/settings.json`。
    user_settings: std::path::PathBuf,
    /// 全局状态文件 `<主目录>/.cac.json`。
    pub global_store: std::path::PathBuf,
}

impl Home {
    /// 在新的临时目录里建立主目录。
    pub fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path().join("user");
        std::fs::create_dir_all(home.join(".cac")).unwrap();
        Self {
            _directory: directory,
            user_settings: home.join(".cac").join("settings.json"),
            global_store: home.join(".cac.json"),
        }
    }

    /// 全局状态文件的展示路径：分隔符统一成正斜杠，与接口报告的写法一致。
    pub fn shown(&self) -> String {
        self.global_store.to_string_lossy().replace('\\', "/")
    }

    /// Replace user settings so the next provider read observes the requested feature flags.
    pub fn write_user_settings(&self, text: &str) {
        std::fs::write(&self.user_settings, text).unwrap();
    }

    /// 挂载配置插件，它的用户目录和主目录都在临时目录里。要在挂载 MCP 插件之前调用。
    pub async fn mount(&self, context: &Context) {
        let paths = SettingsPaths {
            user_dir: self
                .user_settings
                .parent()
                .expect("the user settings file has a directory")
                .to_path_buf(),
            additional_dir: None,
            home_dir: self
                .global_store
                .parent()
                .expect("the global store has a directory")
                .to_path_buf(),
        };
        let settings = PreparedPlugin::prepare(SettingsPlugin, Some(paths))
            .expect("the settings plugin must prepare");
        context.spawn(settings).await.unwrap();
    }
}

/// 像运行中的其他写入方一样，经配置插件在全局状态文件里新增或覆盖用户级的服务器，
/// 不直接改写文件。
pub async fn set_user_servers(context: &Context, servers: Value) {
    let writer = context
        .reflect()
        .get::<SettingsWriter>(ServiceVisibility::Published)
        .unwrap()
        .expect("the settings writer is published");
    let edits = servers
        .as_object()
        .expect("servers are an object")
        .iter()
        .map(|(name, raw)| SettingsEdit::SetPath {
            segments: vec!["mcpServers".to_owned(), name.clone()],
            value: SettingsValue::from(raw.clone()),
        })
        .collect();
    writer
        .for_owner("mcp")
        .write_user(SettingsMutation::Edits(edits), None)
        .await
        .unwrap();
}
