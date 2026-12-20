//! 额外工作目录提示词段：模型看到的目录必须与权限判断放行的目录一致。
//!
//! 修复前这段只渲染会话级目录；`session.addWorkingDirectory` 选择持久化时目录只进用户级配置，
//! 模型看不到它，就会只在主工作目录下用相对路径找文件。

mod support;

use codeagent_plugin_permission::contracts::permission::AdditionalDirectorySource;
use codeagent_plugin_permission::contracts::permission::{
    AddAdditionalDirectory, ManageAdditionalDirectories, PermissionFuture,
};
use codeagent_plugin_permission::contracts::services::permission::AdditionalDirectoriesService;
use codeagent_plugin_permission::permission_evaluate::config::{
    AdditionalDirectoryLayer, PermissionSettings, ReadPermissionSettings,
};
use codeagent_plugin_permission::{PermissionConfig, PermissionEvaluatePlugin};
use context_management_contracts::context::context_prompt::{ContextPromptApi, PromptOpts};
use context_management_contracts::context::service::ContextPromptService;
use cordis_plugin_sdk::{Context, Runtime};
use core_contracts::SessionId;
use std::path::PathBuf;
use std::sync::Arc;

/// 测试会话；提示词按它读取目录。
const SESSION: &str = "s";

/// 位于系统临时目录下的绝对路径。
fn absolute(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("codex-prompt-working-directories-{name}"))
}

/// 固定返回一份配置的读取入口。
struct FixedSettings(PermissionSettings);
impl ReadPermissionSettings for FixedSettings {
    fn read_permission_settings<'a>(
        &'a self,
        _: Option<&'a std::path::Path>,
    ) -> PermissionFuture<'a, PermissionSettings> {
        Box::pin(async move { Ok(self.0.clone()) })
    }
}

/// 挂载权限插件和真实的提示词组装服务；`configured` 是用户级配置里的额外目录。
/// 提示词服务先于权限插件挂载，与生产装配顺序一致：权限插件把它声明为可选依赖，
/// 后挂会触发权限插件重新装配，装配期间它的服务不可用。
async fn mounted(configured: Vec<PathBuf>) -> (Runtime, Context) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    root.spawn(
        cordis_plugin_sdk::PreparedPlugin::prepare(
            codeagent_plugin_session_management::plugin::codeagent::context_prompt::ContextPromptPlugin,
            (),
        )
        .unwrap(),
    )
    .await
    .unwrap();
    root.spawn(
        cordis_plugin_sdk::PreparedPlugin::prepare(
            PermissionEvaluatePlugin,
            PermissionConfig {
                settings_reader: Some(Arc::new(FixedSettings(PermissionSettings {
                    additional_directories: configured.clone(),
                    additional_directory_layers: vec![AdditionalDirectoryLayer {
                        source: AdditionalDirectorySource::UserSettings,
                        directories: configured,
                    }],
                    ..PermissionSettings::default()
                }))),
                ..PermissionConfig::default()
            },
        )
        .unwrap(),
    )
    .await
    .unwrap();
    (runtime, root)
}

/// 按测试会话组装系统提示词。
async fn prompt(root: &Context) -> String {
    let session = SessionId::from(SESSION);
    let opts = PromptOpts {
        session_id: session.clone(),
        model: core_contracts::ModelRef {
            provider_id: None,
            model_id: "test".into(),
        },
    };
    root.get::<ContextPromptService>()
        .unwrap()
        .call_async(|service, _| async move {
            service
                .api
                .get_system_prompt(&session, opts)
                .await
                .expect("the prompt assembles")
        })
        .await
        .unwrap()
        .join("\n")
}

/// 丢弃该会话的易失段缓存，相当于两轮之间的 `TurnStart`。
async fn next_turn(root: &Context) {
    let session = SessionId::from(SESSION);
    root.get::<ContextPromptService>()
        .unwrap()
        .call(|service, _| service.api.invalidate_sections(&session))
        .expect("prompt service is published")
        .expect("the prompt cache is invalidated");
}

/// 通过对外服务添加一个会话级目录。
async fn add_session_directory(root: &Context, path: PathBuf) {
    root.get::<AdditionalDirectoriesService>()
        .unwrap()
        .call_async(move |manager, _| async move {
            manager
                .add_additional_directory(AddAdditionalDirectory {
                    session_id: SESSION.into(),
                    path,
                    persist: false,
                    directory: None,
                })
                .await
        })
        .await
        .unwrap()
        .unwrap();
}

/// SDV for the working directories prompt section.
/// # Brief
/// The section lists both session directories and directories from settings; the session working
/// directory itself is not repeated, and a session without any extra directory renders no section.
#[tokio::test]
async fn sdv_prompt_section_lists_session_and_configured_directories() {
    let (_runtime, root) = mounted(vec![absolute("configured")]).await;
    add_session_directory(&root, absolute("session")).await;
    let text = prompt(&root).await;
    assert!(lists(&text, "session"));
    assert!(lists(&text, "configured"));
    assert!(text.contains("# Additional working directories"));
}

/// 目录在提示词里按规范化形式渲染：Windows 下不区分大小写。
fn lists(text: &str, name: &str) -> bool {
    let path = absolute(name).display().to_string();
    text.to_lowercase().contains(&path.to_lowercase())
}

#[tokio::test]
async fn sdv_prompt_section_is_empty_without_extra_directories() {
    let (_runtime, root) = mounted(vec![]).await;
    let text = prompt(&root).await;
    assert!(!text.contains("# Additional working directories"));
}

#[tokio::test]
async fn sdv_prompt_section_tracks_session_directory_changes() {
    let (_runtime, root) = mounted(vec![]).await;
    let before = prompt(&root).await;
    assert!(!before.contains("# Additional working directories"));

    add_session_directory(&root, absolute("later")).await;
    next_turn(&root).await;
    let after = prompt(&root).await;
    assert!(lists(&after, "later"));
}
