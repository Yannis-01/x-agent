//! `session-meta-title` 的 Cordis 装配测试：真实运行时挂载 `transcript` / `session-meta` /
//! `session-meta-title`，验证标题事实经 session-meta 提交、占位标题不落盘、用户命名优先，
//! 以及 `session.meta.change.pre` 上的 AI 覆盖门控真的接进了 waterfall。

use std::path::Path;
use std::sync::Arc;

use super::support::{InMemoryBackend, SessionId};
use codeagent_plugin_session_management::codeagent::session::codec::init_entry;
use codeagent_plugin_session_management::codeagent::session_meta::SessionMetaConfig;
use codeagent_plugin_session_management::codeagent::transcript::Transcript;
use codeagent_plugin_session_management::plugin::codeagent::session_meta::SessionMetaPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_meta_title::SessionMetaTitlePlugin;
use context_management_contracts::session_management::context::context_token_meter::PermissionMode;
use context_management_contracts::session_management::service::session::transcript::TranscriptService;
use context_management_contracts::session_management::service::session::{
    SessionMetaService, SessionMetaTitleService,
};
use context_management_contracts::session_management::session::session_meta::{
    MetaError, SetSessionMetaParams,
};
use context_management_contracts::session_management::session::session_meta_title::TitleSource;
use cordis_plugin_sdk::{Context, FiberHandle, PreparedPlugin, Runtime};
use serde_json::{Value, json};
use tokio::runtime::Handle;

/// 装配好的最小运行时：真实插件 + 内存转录 + 一个已登记转录的会话。
struct Mounted {
    runtime: Runtime,
    fibers: Vec<FiberHandle>,
    backend: InMemoryBackend,
    session: SessionId,
}

impl Mounted {
    async fn start(dir: &Path) -> Self {
        let (runtime, fibers, backend) = mount_runtime(dir).await;
        let session = seed_session(runtime.context(), dir).await;
        Self {
            runtime,
            fibers,
            backend,
            session,
        }
    }

    async fn dispose(self) {
        for fiber in self.fibers.into_iter().rev() {
            fiber.dispose().await.unwrap();
        }
    }

    fn title(&self) -> Arc<SessionMetaTitleService> {
        self.runtime
            .context()
            .reflect().get::<SessionMetaTitleService>(ServiceVisibility::Published).ok().flatten()
            .unwrap()
    }

    fn meta(&self) -> Arc<SessionMetaService> {
        self.runtime
            .context()
            .reflect().get::<SessionMetaService>(ServiceVisibility::Published).ok().flatten()
            .unwrap()
    }

    /// 以本插件身份直接写入一个字段（模拟另一条写入路径或 AI 生成路径）。
    async fn write_field(&self, name: &str, value: Value) {
        self.meta()
            .api
            .set_session_meta(SetSessionMetaParams {
                session_id: self.session.clone(),
                plugin_name: "session-meta-title".to_owned(),
                name: name.to_owned(),
                value,
                operation_id: None,
                expected_revision: None,
                expected_metadata_projection_revision: None,
            })
            .await
            .unwrap();
    }

    /// 本会话已提交的 `MetadataChanged` 事实。
    fn facts(&self) -> Vec<Value> {
        self.backend
            .entries(&self.session)
            .into_iter()
            .filter(|entry| entry["type"] == "system" && entry["subtype"] == "metadata_changed")
            .collect()
    }
}

/// 挂载 `transcript` / `session-meta` / `session-meta-title` 三个真实插件。
async fn mount_runtime(dir: &Path) -> (Runtime, Vec<FiberHandle>, InMemoryBackend) {
    let runtime = Runtime::new(Handle::current());
    let ctx = runtime.context();
    let backend = InMemoryBackend::new();
    let mut fibers = Vec::new();
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(Transcript::new(), ()).unwrap())
            .await
            .unwrap(),
    );
    ctx.reflect().get::<TranscriptService>(ServiceVisibility::Published).ok().flatten()
        .unwrap()
        .api
        .register_store(Box::new(backend.clone()))
        .unwrap();
    fibers.push(
        ctx.spawn(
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
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(SessionMetaTitlePlugin, ()).unwrap())
            .await
            .unwrap(),
    );
    (runtime, fibers, backend)
}

/// 为一个会话登记转录并写入 init 条目，使其元数据事实能按会话路由。
async fn seed_session(ctx: Context, dir: &Path) -> SessionId {
    let session = SessionId::from("title");
    let transcript = ctx.reflect().get::<TranscriptService>(ServiceVisibility::Published).ok().flatten().unwrap();
    transcript
        .api
        .create_transcripts(&session, dir)
        .await
        .unwrap();
    transcript
        .api
        .append_entry(
            &session,
            init_entry(
                &session,
                dir,
                PermissionMode::Default,
                None,
                None,
                "2026-12-01T00:00:00.000Z",
            ),
            None,
            None,
        )
        .await
        .unwrap();
    ctx.reflect().get::<SessionMetaService>(ServiceVisibility::Published).ok().flatten()
        .unwrap()
        .lifecycle
        .session_opened(&session);
    session
}

#[tokio::test]
async fn user_title_is_committed_as_metadata_fact() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path()).await;
    mounted
        .title()
        .api
        .save_custom_title(&mounted.session, "  Fix login  ", TitleSource::User, None)
        .await
        .unwrap();
    let facts = mounted.facts();
    assert_eq!(facts.len(), 1);
    assert_eq!(facts[0]["plugin_name"], json!("session-meta-title"));
    assert_eq!(facts[0]["name"], json!("custom_title"));
    assert_eq!(facts[0]["value"], json!("Fix login"));
    mounted.dispose().await;
}

#[tokio::test]
async fn placeholder_title_leaves_no_fact() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path()).await;
    mounted
        .title()
        .api
        .save_custom_title(&mounted.session, "New session", TitleSource::User, None)
        .await
        .unwrap();
    assert!(mounted.facts().is_empty(), "占位标题不得产生事实");
    mounted.dispose().await;
}

#[tokio::test]
async fn ai_title_is_rejected_after_user_naming() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path()).await;
    mounted
        .title()
        .api
        .save_custom_title(&mounted.session, "Fix login", TitleSource::User, None)
        .await
        .unwrap();
    let error = mounted
        .meta()
        .api
        .set_session_meta(SetSessionMetaParams {
            session_id: mounted.session.clone(),
            plugin_name: "session-meta-title".to_owned(),
            name: "ai_title".to_owned(),
            value: json!("generated"),
            operation_id: None,
            expected_revision: None,
            expected_metadata_projection_revision: None,
        })
        .await
        .unwrap_err();
    assert!(
        matches!(error, MetaError::Rejected { .. }),
        "用户命名后 AI 标题必须被拒绝，实际：{error:?}"
    );
    assert_eq!(mounted.facts().len(), 1, "被拦下的写入不得落盘");
    mounted.dispose().await;
}

#[tokio::test]
async fn first_prompt_is_the_display_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path()).await;
    mounted
        .write_field("first_prompt", json!("why does login fail"))
        .await;
    assert_eq!(
        mounted
            .title()
            .api
            .get_title(&mounted.session)
            .await
            .unwrap(),
        Some("why does login fail".to_owned())
    );
    mounted.dispose().await;
}

#[tokio::test]
async fn ai_title_precedes_first_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path()).await;
    mounted
        .write_field("first_prompt", json!("why does login fail"))
        .await;
    mounted
        .write_field("ai_title", json!("Login failure"))
        .await;
    assert_eq!(
        mounted
            .title()
            .api
            .get_title(&mounted.session)
            .await
            .unwrap(),
        Some("Login failure".to_owned()),
        "AI 标题优先于首条提示"
    );
    mounted.dispose().await;
}
