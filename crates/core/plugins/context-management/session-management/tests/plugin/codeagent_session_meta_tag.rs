//! `session-meta-tag` 的 Cordis 装配测试：真实运行时挂载 `transcript` / `session-meta` /
//! `session-meta-tag`，验证标签事实经 session-meta 提交、非法值在写入前被拒绝、
//! `pre/session-meta-change` 上的保留字门控真的接进了 waterfall，以及归档通道与旧槽位墓碑。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use super::support::{InMemoryBackend, SessionId};
use codeagent_plugin_session_management::ContextServiceSnapshot;
use codeagent_plugin_session_management::codeagent::session::codec::init_entry;
use codeagent_plugin_session_management::codeagent::session_meta::SessionMetaConfig;
use codeagent_plugin_session_management::codeagent::session_meta::projection::ARCHIVE_PLUGIN;
use codeagent_plugin_session_management::codeagent::transcript::Transcript;
use codeagent_plugin_session_management::plugin::codeagent::session_meta::SessionMetaPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_meta_tag::SessionMetaTagPlugin;
use context_management_contracts::context::context_token_meter::PermissionMode;
use context_management_contracts::session::service::{SessionMetaService, SessionMetaTagService};
use context_management_contracts::session::session_meta::{
    MetaError, MetaValue, SetSessionMetaParams,
};
use context_management_contracts::session::session_meta_tag::{
    ARCHIVED_TAG, TAG_NAME, TAG_PLUGIN_NAME,
};
use context_management_contracts::transcript::service::TranscriptService;
use cordis_plugin_sdk::{Context, FiberHandle, FiberState, Runtime};
use tokio::runtime::Handle;

/// 另一个写入方的插件名：模拟绕过标签组件、直接经 session-meta 写 `tag` 的路径。
const OTHER_WRITER: &str = "other";

/// 装配好的最小运行时：transcript + session-meta + session-meta-tag，以及一个已登记的会话。
struct Mounted {
    runtime: Runtime,
    _fibers: Vec<FiberHandle>,
    session: SessionId,
}

impl Mounted {
    async fn start(dir: &Path) -> Self {
        let runtime = Runtime::new(Handle::current());
        let ctx = runtime.context();
        let mut fibers = Vec::new();
        fibers.push(ctx.plugin(Transcript::new(), ()).await.unwrap());
        ctx.service_snapshot::<TranscriptService>()
            .unwrap()
            .api
            .register_store(Box::new(InMemoryBackend::new()))
            .unwrap();
        fibers.push(
            ctx.plugin(
                SessionMetaPlugin,
                SessionMetaConfig {
                    db_path: Some(dir.join("session_meta.db")),
                    ..Default::default()
                },
            )
            .await
            .unwrap(),
        );
        fibers.push(ctx.plugin(SessionMetaTagPlugin, ()).await.unwrap());
        let session = seed_session(&ctx, dir, "tagged", true).await;
        Self {
            runtime,
            _fibers: fibers,
            session,
        }
    }

    fn tags(&self) -> Arc<SessionMetaTagService> {
        self.runtime
            .context()
            .service_snapshot::<SessionMetaTagService>()
            .unwrap()
    }

    fn meta(&self) -> Arc<SessionMetaService> {
        self.runtime
            .context()
            .service_snapshot::<SessionMetaService>()
            .unwrap()
    }

    async fn tag(&self) -> Option<String> {
        self.tags().api.get_tag(&self.session).await.unwrap()
    }

    async fn set_tag(&self, tag: &str) -> Result<(), MetaError> {
        self.tags().api.set_tag(&self.session, Some(tag)).await
    }

    /// 以另一个写入方的身份直接经 session-meta 写入 `tag`。
    async fn write_tag_as_other(&self, value: &str) -> Result<(), MetaError> {
        self.meta()
            .api
            .set_session_meta(SetSessionMetaParams {
                session_id: self.session.clone(),
                plugin_name: OTHER_WRITER.to_owned(),
                name: TAG_NAME.to_owned(),
                value: MetaValue::String(value.to_owned()),
                operation_id: None,
                expected_revision: None,
                expected_metadata_projection_revision: None,
            })
            .await
            .map(|_| ())
    }

    /// 直接在旧转录的投影槽位 `("session-archive", "tag")` 上写入一个值。
    async fn write_legacy_tag(&self, value: &str) {
        self.meta()
            .api
            .set_session_meta(SetSessionMetaParams {
                session_id: self.session.clone(),
                plugin_name: ARCHIVE_PLUGIN.to_owned(),
                name: TAG_NAME.to_owned(),
                value: MetaValue::String(value.to_owned()),
                operation_id: None,
                expected_revision: None,
                expected_metadata_projection_revision: None,
            })
            .await
            .unwrap();
    }

    /// 旧槽位当前的值。
    async fn legacy_tag(&self) -> Option<MetaValue> {
        self.meta()
            .api
            .get_session_meta(&self.session, ARCHIVE_PLUGIN, TAG_NAME)
            .await
            .unwrap()
    }
}

/// 为一个会话登记转录并写入 init 条目；`registered` 为真时再把它登记为活跃会话，否则它像
/// 服务重启后尚未加载的会话一样，在本进程没有活跃登记。
async fn seed_session(ctx: &Context, dir: &Path, id: &str, registered: bool) -> SessionId {
    let session = SessionId::from(id);
    let transcript = ctx.service_snapshot::<TranscriptService>().unwrap();
    transcript
        .api
        .create_transcripts(&session, dir, None)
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
                None,
                "2026-12-01T00:00:00.000Z",
            ),
            None,
            None,
        )
        .await
        .unwrap();
    if registered {
        ctx.service_snapshot::<SessionMetaService>()
            .unwrap()
            .lifecycle
            .session_opened(&session);
    }
    session
}

/// 取出拒绝原因；不是拒绝时返回错误本身的调试文本。
fn reason(error: MetaError) -> String {
    match error {
        MetaError::Rejected { reason, .. } => reason,
        other => format!("{other:?}"),
    }
}

#[tokio::test]
async fn a_tag_is_written_read_and_cleared_through_session_meta() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path()).await;

    mounted.set_tag("  ##feat  ").await.unwrap();
    assert_eq!(mounted.tag().await.as_deref(), Some("feat"));
    assert_eq!(
        mounted
            .meta()
            .api
            .get_session_meta(&mounted.session, TAG_PLUGIN_NAME, TAG_NAME)
            .await
            .unwrap(),
        Some(MetaValue::String("feat".to_owned())),
        "标签事实写在标签组件自己的键上"
    );

    mounted
        .tags()
        .api
        .set_tag(&mounted.session, None)
        .await
        .unwrap();
    assert_eq!(mounted.tag().await, None);
}

#[tokio::test]
async fn an_empty_value_removes_the_tag() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path()).await;

    mounted.set_tag("feat").await.unwrap();
    mounted.set_tag("   ").await.unwrap();
    assert_eq!(mounted.tag().await, None, "空串与 null 一样表示移除");
}

#[tokio::test]
async fn invalid_tags_are_rejected_with_a_fixed_reason() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path()).await;

    assert_eq!(
        reason(mounted.set_tag("a\u{0007}b").await.unwrap_err()),
        "tag must not contain control characters"
    );
    assert_eq!(
        reason(mounted.set_tag(&"a".repeat(65_usize)).await.unwrap_err()),
        "tag must not exceed 64 characters"
    );
    assert_eq!(
        reason(mounted.set_tag("archived").await.unwrap_err()),
        "tag is reserved: archived"
    );
    assert_eq!(mounted.tag().await, None, "被拒绝的写入不留下任何事实");
}

#[tokio::test]
async fn the_gate_blocks_reserved_values_from_other_writers() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path()).await;

    let error = mounted.write_tag_as_other("archived").await.unwrap_err();
    assert!(
        matches!(error, MetaError::Rejected { .. }),
        "保留字只能在归档通道写入: {error:?}"
    );
    assert_eq!(reason(error), "tag is reserved: archived");
    assert_eq!(mounted.tag().await, None);
}

#[tokio::test]
async fn the_gate_passes_valid_values_and_blocks_empty_ones_from_other_writers() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path()).await;

    mounted.write_tag_as_other("foo").await.unwrap();
    assert_eq!(mounted.tag().await.as_deref(), Some("foo"));

    assert_eq!(
        reason(mounted.write_tag_as_other("").await.unwrap_err()),
        "tag must not be empty"
    );
    assert_eq!(
        mounted.tag().await.as_deref(),
        Some("foo"),
        "被拒绝的空值写入不改变现有标签"
    );
}

#[tokio::test]
async fn the_archive_channel_writes_and_clears_the_reserved_tag() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path()).await;

    mounted.set_tag("feat").await.unwrap();
    mounted
        .tags()
        .api
        .set_archived(&mounted.session, true)
        .await
        .unwrap();
    assert_eq!(mounted.tag().await.as_deref(), Some(ARCHIVED_TAG));

    mounted
        .tags()
        .api
        .set_archived(&mounted.session, false)
        .await
        .unwrap();
    assert_eq!(mounted.tag().await, None, "取消归档后标签不回到归档前的值");
}

#[tokio::test]
async fn unarchiving_a_session_without_the_archive_tag_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path()).await;

    mounted.set_tag("feat").await.unwrap();
    mounted
        .tags()
        .api
        .set_archived(&mounted.session, false)
        .await
        .unwrap();
    assert_eq!(mounted.tag().await.as_deref(), Some("feat"));
}

#[tokio::test]
async fn an_archived_session_cannot_be_tagged() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path()).await;
    mounted
        .tags()
        .api
        .set_archived(&mounted.session, true)
        .await
        .unwrap();

    assert_eq!(
        reason(mounted.set_tag("bar").await.unwrap_err()),
        "archived sessions cannot be tagged"
    );
    assert_eq!(mounted.tag().await.as_deref(), Some(ARCHIVED_TAG));
}

#[tokio::test]
async fn writing_or_clearing_a_tag_tombstones_the_legacy_slot() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path()).await;

    mounted.write_legacy_tag("old").await;
    assert_eq!(mounted.tag().await.as_deref(), Some("old"));

    mounted.set_tag("feat").await.unwrap();
    assert_eq!(mounted.tag().await.as_deref(), Some("feat"));
    assert_eq!(mounted.legacy_tag().await, None, "写入新标签时清掉旧槽位");

    mounted.write_legacy_tag("older").await;
    mounted
        .tags()
        .api
        .set_tag(&mounted.session, None)
        .await
        .unwrap();
    assert_eq!(mounted.legacy_tag().await, None);
    assert_eq!(mounted.tag().await, None, "清除后旧值不会重新出现");
}

/// 未在本进程打开的会话（服务重启后尚未加载，或已经关闭）同样可以改标签：标签是转录里的
/// 事实，不依赖会话的内存状态。
#[tokio::test]
async fn tags_reach_a_session_that_is_not_open_in_this_process() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path()).await;
    let unopened = seed_session(&mounted.runtime.context(), dir.path(), "unopened", false).await;

    mounted
        .tags()
        .api
        .set_tag(&unopened, Some("feat"))
        .await
        .unwrap();
    assert_eq!(
        mounted
            .tags()
            .api
            .get_tag(&unopened)
            .await
            .unwrap()
            .as_deref(),
        Some("feat")
    );

    mounted.tags().api.set_tag(&unopened, None).await.unwrap();
    assert_eq!(
        mounted.tags().api.get_tag(&unopened).await.unwrap(),
        None,
        "未打开的会话同样可以清除标签"
    );
}

#[tokio::test]
async fn the_plugin_waits_for_session_meta() {
    let runtime = Runtime::new(Handle::current());
    let fiber = runtime
        .context()
        .plugin(SessionMetaTagPlugin, ())
        .await
        .unwrap();

    // session-meta 是必需依赖：缺席时插件不启动，保持等待。
    let state = tokio::time::timeout(Duration::from_secs(5_u64), fiber.ready())
        .await
        .unwrap()
        .unwrap()
        .state;
    assert_eq!(state, FiberState::Pending);
    fiber.dispose().await.unwrap();
}
