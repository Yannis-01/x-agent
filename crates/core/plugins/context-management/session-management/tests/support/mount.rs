//! 真实插件栈的挂载助手：可选的真实设置插件与 HTTP 记录器，转录固定使用真实 jsonl 后端。
//!
//! 与 `plugin/codeagent_session.rs` 的 harness 同一形态（`Runtime` + `PreparedPlugin::prepare` +
//! `context.spawn`），区别在于这里能挂载设置插件——`showPreCompactMessages` 之类的设置项要经
//! 真实配置模块登记与读取，用假设置无法验证默认值与分层合并。

use std::path::Path;
use std::sync::Arc;

use codeagent_plugin_configuration_and_feature_flags::SettingsPlugin;
use codeagent_plugin_configuration_and_feature_flags::settings::SettingsPaths;
use codeagent_plugin_session_management::codeagent::session_meta::SessionMetaConfig;
use codeagent_plugin_session_management::codeagent::transcript::Transcript;
use codeagent_plugin_session_management::codeagent::transcript_jsonl::JsonlStoreConfig;
use codeagent_plugin_session_management::plugin::codeagent::session::SessionPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_meta::SessionMetaPlugin;
use codeagent_plugin_session_management::plugin::codeagent::transcript_jsonl::TranscriptJsonl;
use cordis_plugin_sdk::{FiberHandle, PreparedPlugin, Runtime};
use tokio::runtime::Handle;

use super::http::{FakeHttpPlugin, RecordedRoutes};
use super::test_config;

/// 已挂载的真实插件栈；持有 `fibers` 即保持插件运行。
pub struct Stack {
    pub session_plugin: SessionPlugin,
    pub runtime: Runtime,
    pub fibers: Vec<FiberHandle>,
    pub http: Option<RecordedRoutes>,
}

impl Stack {
    /// 取发布的服务快照。
    pub fn service<S>(&self) -> Arc<S>
    where
        S: cordis_plugin_sdk::Service,
    {
        use codeagent_plugin_session_management::ContextServiceSnapshot;
        self.runtime
            .context()
            .service_snapshot::<S>()
            .unwrap_or_else(|error| panic!("service {} should be published: {error}", S::NAME))
    }
}

/// 挂载「设置（可选）+ 转录（真实 jsonl 后端）+ 会话元数据 + 会话」。
///
/// `settings` 是用户设置文件（`{config_home}/settings/user/settings.json`）的内容；`None` 表示
/// 不挂载设置插件，此时插件拿不到设置服务、按默认值工作。`http` 为 `Some` 时先挂载假 HTTP 服务。
pub async fn mount_stack(
    dir: &Path,
    settings: Option<&str>,
    http: Option<RecordedRoutes>,
) -> Stack {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let mut fibers = Vec::new();
    if let Some(routes) = http.clone() {
        fibers.push(
            context
                .spawn(PreparedPlugin::prepare(FakeHttpPlugin { routes }, ()).unwrap())
                .await
                .unwrap(),
        );
    }
    if let Some(body) = settings {
        let user_dir = dir.join("settings").join("user");
        std::fs::create_dir_all(&user_dir).unwrap();
        std::fs::write(user_dir.join("settings.json"), body).unwrap();
        let paths = SettingsPaths {
            home_dir: dir.join("settings"),
            user_dir,
            additional_dir: None,
        };
        fibers.push(
            context
                .spawn(PreparedPlugin::prepare(SettingsPlugin, Some(paths)).unwrap())
                .await
                .unwrap(),
        );
    }
    fibers.push(
        context
            .spawn(PreparedPlugin::prepare(Transcript::new(), ()).unwrap())
            .await
            .unwrap(),
    );
    fibers.push(
        context
            .spawn(PreparedPlugin::prepare(TranscriptJsonl, JsonlStoreConfig::new(dir)).unwrap())
            .await
            .unwrap(),
    );
    fibers.push(
        context
            .spawn(
                PreparedPlugin::prepare(
                    SessionMetaPlugin,
                    SessionMetaConfig {
                        db_path: Some(dir.join("session_meta.db")),
                        ..Default::default()
                    },
                )
                .unwrap(),
            )
            .await
            .unwrap(),
    );
    let session_plugin = SessionPlugin::default();
    fibers.push(
        context
            .spawn(PreparedPlugin::prepare(session_plugin.clone(), test_config(dir)).unwrap())
            .await
            .unwrap(),
    );
    Stack {
        session_plugin,
        runtime,
        fibers,
        http,
    }
}

/// 挂载栈并等待会话端点注册完成（HTTP 场景）。
pub async fn mount_stack_with_http(dir: &Path, settings: Option<&str>) -> Stack {
    let routes = RecordedRoutes::default();
    let stack = mount_stack(dir, settings, Some(routes.clone())).await;
    assert!(
        super::http::wait_for_routes(&routes, 8_usize).await,
        "session plugin did not register its endpoints"
    );
    stack
}
