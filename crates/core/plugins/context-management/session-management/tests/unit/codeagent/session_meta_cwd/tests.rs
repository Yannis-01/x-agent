//! `session-meta-cwd` 业务实现的单元测试：`cd` 的串行、目录校验、迁移失败语义，只在存储里的
//! 会话先恢复再切换，以及工作目录写入 session-meta 的时机与失败语义。
//!
//! 会话与转录都是可注入替身（`tests/support/session_meta_cwd.rs`），目录用真实临时目录：目录校验
//! 本身要打盘，替身替不掉。

#[path = "../../../support/session_meta_cwd.rs"]
mod doubles;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use context_management_contracts::session::SessionApi;
use context_management_contracts::session::session_meta::MetaValue;
use context_management_contracts::session::session_meta_cwd::CwdError;
use context_management_contracts::session::session_meta_cwd::SessionMetaCwdApi;
use context_management_contracts::transcript::transcript::TranscriptError;
use core_contracts::SessionId;
use tokio::sync::Notify;
use tokio::time::{sleep, timeout};

use super::SessionMetaCwd;
use crate::support::trust::FakeDirectoryTrust;
use doubles::{CwdFakeMeta, CwdFakeSession, CwdFakeTranscript, RecordingEvents, RecordingScope};

/// 写入方插件名与字段名：工作目录记在 `session-meta-cwd` 的 `cwd` 字段。
const META_PLUGIN: &str = "session-meta-cwd";
const META_CWD: &str = "cwd";

/// 工作目录在 session-meta 里的值：路径的字符串形式。
fn meta_path(directory: &std::path::Path) -> MetaValue {
    MetaValue::String(directory.to_string_lossy().into_owned())
}

/// 一条工作目录记录。
fn cwd_write(directory: &std::path::Path) -> doubles::CwdMetaWrite {
    (
        META_PLUGIN.to_owned(),
        META_CWD.to_owned(),
        meta_path(directory),
    )
}

/// 一个测试用目录：真实存在，用来当 `cd` 的起点或目标。
fn directory(root: &std::path::Path, name: &str) -> PathBuf {
    let path = root.join(name);
    std::fs::create_dir_all(&path).unwrap();
    path
}

/// 迁移失败时统一用 io 错误：代表"磁盘搬运出错"。
fn relocation_io_error() -> TranscriptError {
    TranscriptError::IoError {
        session_id: "session-cd".to_string(),
        reason: "disk full".to_string(),
    }
}

/// 装配一套替身与业务实例。
struct Fixture {
    business: Arc<SessionMetaCwd>,
    session: Arc<CwdFakeSession>,
    transcript: CwdFakeTranscript,
    meta: CwdFakeMeta,
    events: RecordingEvents,
    scope: RecordingScope,
    /// 信任替身：临时根默认受信任，其下子目录继承。
    trust: FakeDirectoryTrust,
    session_id: SessionId,
    root: tempfile::TempDir,
}

impl Fixture {
    fn start() -> Self {
        Self::start_with_trusted_root(true)
    }

    /// 装配一套替身；`trusted_root` 为真时把临时根标记为受信任（`cd` 的目标目录都在它下面）。
    fn start_with_trusted_root(trusted_root: bool) -> Self {
        let session = Arc::new(CwdFakeSession::new());
        let transcript = CwdFakeTranscript::new();
        let meta = CwdFakeMeta::new();
        let events = RecordingEvents::new();
        let scope = RecordingScope::new();
        let root = tempfile::tempdir().unwrap();
        let trust = FakeDirectoryTrust::new();
        if trusted_root {
            trust.trust(root.path());
        }
        let business = doubles::business_with_scope(
            &session,
            &transcript,
            &meta,
            &events,
            Some(Arc::new(trust.clone())),
            Some(Arc::new(scope.clone())),
        );
        Self {
            business,
            session,
            transcript,
            meta,
            events,
            scope,
            trust,
            session_id: SessionId::from("session-cd-fixture"),
            root,
        }
    }

    /// 在临时根下建一个目录。
    fn directory(&self, name: &str) -> PathBuf {
        directory(self.root.path(), name)
    }

    /// 登记会话并把工作目录指向 `directory`。
    fn register_at(&self, directory: &std::path::Path) {
        self.session
            .register(&self.session_id, directory.to_path_buf());
    }

    fn cwd(&self) -> PathBuf {
        self.session.cwd_of(&self.session_id).unwrap()
    }
}

/// 一次成功的 `cd`：返回新旧目录、更新后的会话对象与迁移/事件顺序。
#[tokio::test]
async fn cd_switches_the_working_directory_and_announces_the_directory_change() {
    let fixture = Fixture::start();
    let from = fixture.directory("from");
    let to = fixture.directory("to");
    fixture.register_at(&from);

    let change = fixture
        .business
        .set_cwd(&fixture.session_id, to.clone(), Some(false))
        .await
        .unwrap();

    assert_eq!(change.previous_directory, from);
    assert_eq!(change.directory, to);
    assert!(
        change.trusted,
        "目标目录受信任时结果里的 trusted 为真，实得 {}",
        change.trusted
    );
    assert_eq!(change.session.info.id, fixture.session_id);
    assert_eq!(change.session.info.directory, to, "会话对象应回填新目录");
    assert_eq!(fixture.cwd(), to, "会话的当前工作目录应更新");
    assert_eq!(
        fixture.transcript.flushed(),
        vec![fixture.session_id.clone()],
        "迁移前必须先 flush 落盘"
    );
    assert_eq!(
        fixture.transcript.relocations(),
        vec![(fixture.session_id.clone(), to.clone())],
        "迁移目标应是新目录"
    );
    assert_eq!(
        fixture.meta.writes(),
        vec![cwd_write(&to)],
        "cd 成功后应把新目录写入 session-meta"
    );
    let events = fixture.events.payloads();
    assert_eq!(events.len(), 1, "cd 完成后应发布一次目录变更事件");
    assert_eq!(fixture.events.sessions()[0], fixture.session_id);
    assert_eq!(events[0].directory, to);
    assert_eq!(
        events[0].previous_directory, change.previous_directory,
        "事件应带上变更前的工作目录"
    );
    assert!(
        events[0].trusted,
        "目标目录受信任时事件里的 trusted 为真，实得 {}",
        events[0].trusted
    );
}

/// `cd` 只改当前工作目录：创建会话时的工作目录保持不变。
#[tokio::test]
async fn cd_leaves_the_directory_the_session_was_created_in_untouched() {
    let fixture = Fixture::start();
    let created = fixture.directory("created");
    let to = fixture.directory("to");
    fixture.register_at(&created);
    let session = context_management_contracts::session::service::SessionService {
        api: Box::new((*fixture.session).clone()),
    };

    fixture
        .business
        .set_cwd(&fixture.session_id, to.clone(), Some(false))
        .await
        .unwrap();

    assert_eq!(
        session.api.get_create_cwd(&fixture.session_id).unwrap(),
        created
    );
    assert_eq!(session.api.get_cwd(&fixture.session_id).unwrap(), to);
}

/// 目标目录的 `..` 在写入前被消解：会话状态、session-meta、迁移目标与事件里都是解析后的写法。
#[tokio::test]
async fn cd_resolves_the_target_directory() {
    let fixture = Fixture::start();
    let from = fixture.directory("from");
    let parent = fixture.directory("parent");
    let child = directory(&parent, "child");
    fixture.register_at(&from);

    let change = fixture
        .business
        .set_cwd(&fixture.session_id, child.join(".."), Some(false))
        .await
        .unwrap();

    assert_eq!(change.directory, parent, "`..` 应消解成父目录");
    assert_eq!(change.session.info.directory, parent);
    assert_eq!(fixture.cwd(), parent, "会话工作目录应是解析后的目录");
    assert_eq!(
        fixture.transcript.relocations(),
        vec![(fixture.session_id.clone(), parent.clone())],
        "迁移目标应是解析后的目录"
    );
    assert_eq!(fixture.meta.writes(), vec![cwd_write(&parent)]);
    assert_eq!(
        fixture.events.payloads()[0].directory,
        parent,
        "事件目录应是解析后的目录"
    );
}

/// 目标即当前目录：幂等成功，不迁移、不更新、不发目录变更事件。
#[tokio::test]
async fn cd_to_the_current_directory_is_idempotent() {
    let fixture = Fixture::start();
    let current = fixture.directory("current");
    fixture.register_at(&current);

    let change = fixture
        .business
        .set_cwd(&fixture.session_id, current.clone(), Some(false))
        .await
        .unwrap();

    assert_eq!(change.previous_directory, current);
    assert_eq!(change.directory, current);
    assert!(
        fixture.transcript.flush_calls().is_empty(),
        "幂等时不得 flush"
    );
    assert!(
        fixture.transcript.relocations().is_empty(),
        "幂等时不得迁移转录"
    );
    assert!(
        fixture.meta.writes().is_empty(),
        "目录没有变化时不重复写入 session-meta"
    );
    assert!(
        fixture.events.payloads().is_empty(),
        "幂等时不得发目录变更事件"
    );
    assert_eq!(fixture.cwd(), current);
}

/// `cd` 成功后把会话的事件作用域改绑到新目录。
#[tokio::test]
async fn cd_rebinds_the_session_scope_to_the_new_directory() {
    let fixture = Fixture::start();
    let from = fixture.directory("from");
    let to = fixture.directory("to");
    fixture.register_at(&from);

    fixture
        .business
        .set_cwd(&fixture.session_id, to.clone(), Some(false))
        .await
        .unwrap();

    assert_eq!(
        fixture.scope.switches(),
        vec![(fixture.session_id.clone(), to)],
        "目录切换后作用域绑到新目录，每个会话只改绑一次"
    );
}

/// 作用域改绑失败：cd 返回错误，目录、转录与元数据回滚，不发布事件；撤掉失败后可重试。
#[tokio::test]
async fn a_scope_rebind_failure_rolls_back_and_allows_retry() {
    let fixture = Fixture::start();
    let from = fixture.directory("from");
    let to = fixture.directory("to");
    fixture.register_at(&from);
    fixture.scope.fail_switch("workspace observer rejected");

    let error = fixture
        .business
        .set_cwd(&fixture.session_id, to.clone(), Some(false))
        .await
        .unwrap_err();

    assert!(matches!(error, CwdError::Migration(_)), "实得 {error:?}");
    assert_eq!(fixture.cwd(), from);
    assert_eq!(
        fixture.transcript.relocations(),
        vec![
            (fixture.session_id.clone(), to.clone()),
            (fixture.session_id.clone(), from.clone())
        ],
        "改绑失败后转录应迁回原目录"
    );
    assert_eq!(
        fixture.meta.value(META_PLUGIN, META_CWD),
        Some(meta_path(&from)),
        "改绑失败后 cwd 元数据应回滚到原目录"
    );
    assert!(
        fixture.events.payloads().is_empty(),
        "改绑失败不得发布目录变更事件"
    );
    assert_eq!(
        fixture.scope.switches(),
        vec![(fixture.session_id.clone(), to.clone())],
        "改绑失败路径只向端口发起一次目标目录改绑"
    );

    fixture.scope.clear_failure();
    let change = fixture
        .business
        .set_cwd(&fixture.session_id, to.clone(), Some(false))
        .await
        .unwrap();

    assert_eq!(change.directory, to);
    assert_eq!(fixture.cwd(), to);
    assert_eq!(
        fixture.meta.value(META_PLUGIN, META_CWD),
        Some(meta_path(&to))
    );
    let events = fixture.events.payloads();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].directory, to);
    assert_eq!(
        fixture.scope.switches().last(),
        Some(&(fixture.session_id.clone(), to)),
        "重试成功应改绑到目标目录"
    );
}

/// 幂等成功（目标即当前目录）不改绑：作用域已经在当前目录上。
#[tokio::test]
async fn cd_to_the_current_directory_keeps_the_session_scope() {
    let fixture = Fixture::start();
    let current = fixture.directory("current");
    fixture.register_at(&current);

    fixture
        .business
        .set_cwd(&fixture.session_id, current, Some(false))
        .await
        .unwrap();

    assert!(fixture.scope.switches().is_empty(), "幂等时不得改绑作用域");
}

/// 失败路径不改绑：未受信任被拒绝、迁移失败、session-meta 写入失败回滚都不动作用域。
#[tokio::test]
async fn a_failed_cd_keeps_the_session_scope() {
    // 迁移失败：目录没有切换，作用域保持在原工作区。
    let fixture = Fixture::start();
    let from = fixture.directory("from");
    let to = fixture.directory("to");
    fixture.register_at(&from);
    fixture.transcript.fail_relocate(relocation_io_error());
    let error = fixture
        .business
        .set_cwd(&fixture.session_id, to, Some(false))
        .await
        .unwrap_err();
    assert!(matches!(error, CwdError::Migration(_)), "实得 {error:?}");
    assert!(
        fixture.scope.switches().is_empty(),
        "迁移失败时不得改绑作用域"
    );

    // session-meta 写入失败：目录与转录都回滚，作用域同样不动。
    let rollback = Fixture::start();
    let from = rollback.directory("from");
    let to = rollback.directory("to");
    rollback.register_at(&from);
    rollback.meta.fail_writes();
    rollback
        .business
        .set_cwd(&rollback.session_id, to, Some(false))
        .await
        .unwrap_err();
    assert!(
        rollback.scope.switches().is_empty(),
        "写入失败回滚后不得改绑作用域"
    );
}

/// 未受信任且没有声明时拒绝切换：目录没动，作用域也不动。
#[tokio::test]
async fn a_rejected_cd_keeps_the_session_scope() {
    let fixture = Fixture::start_with_trusted_root(false);
    let from = fixture.directory("from");
    let to = fixture.directory("to");
    fixture.register_at(&from);
    // 起点目录本身也按未受信任处理，但幂等判定之前的信任判定先否决目标目录。
    fixture.trust.trust(&from);

    let error = fixture
        .business
        .set_cwd(&fixture.session_id, to, Some(false))
        .await
        .unwrap_err();

    assert!(matches!(error, CwdError::NotTrusted(_)), "实得 {error:?}");
    assert!(
        fixture.scope.switches().is_empty(),
        "拒绝切换时不得改绑作用域"
    );
}

/// 目标与当前目录相同、但写法里带 `..`：幂等成功，响应给解析后的目录。
#[tokio::test]
async fn cd_idempotent_target_reports_the_resolved_directory() {
    let fixture = Fixture::start();
    let current = fixture.directory("current");
    fixture.register_at(&current);

    let change = fixture
        .business
        .set_cwd(
            &fixture.session_id,
            current.join("..").join("current"),
            Some(false),
        )
        .await
        .unwrap();

    assert_eq!(change.previous_directory, current);
    assert_eq!(change.directory, current, "幂等结果应是解析后的目录");
    assert!(
        fixture.transcript.flush_calls().is_empty(),
        "幂等时不得 flush"
    );
    assert!(
        fixture.meta.writes().is_empty(),
        "幂等时不重复写入 session-meta"
    );
    assert!(
        fixture.events.payloads().is_empty(),
        "幂等时不得发目录变更事件"
    );
}

/// 未受信任且调用方显式声明 `trust=false`：返回 `NotTrusted`，且不产生任何副作用。
#[tokio::test]
async fn cd_rejects_an_untrusted_directory_with_an_explicit_false_trust() {
    let fixture = Fixture::start_with_trusted_root(false);
    let from = fixture.directory("from");
    let to = fixture.directory("to");
    fixture.register_at(&from);

    let error = fixture
        .business
        .set_cwd(&fixture.session_id, to.clone(), Some(false))
        .await
        .unwrap_err();

    assert_eq!(error, CwdError::NotTrusted(to.clone()));
    assert_eq!(fixture.cwd(), from, "未受信任时不得切换目录");
    assert!(
        fixture.transcript.flush_calls().is_empty(),
        "被拦下时不得 flush 转录"
    );
    assert!(
        fixture.transcript.relocations().is_empty(),
        "被拦下时不得迁移转录"
    );
    assert!(
        fixture.meta.writes().is_empty(),
        "被拦下时不得写 session-meta"
    );
    assert!(
        fixture.events.payloads().is_empty(),
        "被拦下时不得发布目录变更事件"
    );
    assert_eq!(fixture.trust.queries(), vec![to], "信任判定只看目标目录");
    assert!(fixture.trust.writes().is_empty(), "被拦下时不得登记信任");
}

/// 未受信任且未声明 `trust`：不拦截，`trusted` 如实为 `false`，不写信任。
#[tokio::test]
async fn cd_switches_into_an_untrusted_directory_without_a_declaration() {
    let fixture = Fixture::start_with_trusted_root(false);
    let from = fixture.directory("from");
    let to = fixture.directory("to");
    fixture.register_at(&from);

    let change = fixture
        .business
        .set_cwd(&fixture.session_id, to.clone(), None)
        .await
        .unwrap();

    assert_eq!(change.directory, to);
    assert!(!change.trusted, "未受信任目录的 trusted 应为 false");
    assert_eq!(fixture.cwd(), to);
    assert!(
        fixture.trust.writes().is_empty(),
        "未声明信任时不得写信任状态"
    );
    let events = fixture.events.payloads();
    assert_eq!(events.len(), 1, "切换成功应发布一次事件");
    assert!(!events[0].trusted, "事件里的 trusted 同为 false");
}

/// 未受信任但调用方声明 `trust=true`：登记信任，响应与事件里的 `trusted` 为 `true`。
#[tokio::test]
async fn cd_switches_when_the_caller_declares_trust_for_an_untrusted_directory() {
    let fixture = Fixture::start_with_trusted_root(false);
    let from = fixture.directory("from");
    let to = fixture.directory("to");
    fixture.register_at(&from);

    let change = fixture
        .business
        .set_cwd(&fixture.session_id, to.clone(), Some(true))
        .await
        .unwrap();

    assert_eq!(change.directory, to);
    assert!(change.trusted, "声明信任并保存成功后 trusted 为 true");
    assert_eq!(fixture.cwd(), to, "声明信任后切换目录");
    assert_eq!(
        fixture.trust.writes(),
        vec![to.clone()],
        "应登记目标目录的信任"
    );
    let events = fixture.events.payloads();
    assert_eq!(events.len(), 1, "切换成功应发布一次事件");
    assert!(events[0].trusted, "事件里的 trusted 改为 true");
}

/// 已受信任的目录不需要声明：直接切换，`trusted` 为 `true`。
#[tokio::test]
async fn cd_switches_into_a_trusted_directory_without_a_declaration() {
    let fixture = Fixture::start();
    let from = fixture.directory("from");
    let to = fixture.directory("to");
    fixture.register_at(&from);

    let change = fixture
        .business
        .set_cwd(&fixture.session_id, to.clone(), None)
        .await
        .unwrap();

    assert_eq!(change.directory, to);
    assert!(change.trusted, "已受信任的目录应回填 trusted=true");
    let events = fixture.events.payloads();
    assert_eq!(events.len(), 1);
    assert!(events[0].trusted);
    assert!(
        fixture.trust.writes().is_empty(),
        "已受信任的目录不需要写信任状态"
    );
}

/// 信任查询失败按未受信任处理：不带声明时拒绝，带声明时放行。
#[tokio::test]
async fn cd_treats_a_failed_trust_query_as_untrusted() {
    let fixture = Fixture::start();
    let from = fixture.directory("from");
    let to = fixture.directory("to");
    fixture.register_at(&from);
    fixture.trust.fail();

    let error = fixture
        .business
        .set_cwd(&fixture.session_id, to.clone(), Some(false))
        .await
        .unwrap_err();
    assert_eq!(error, CwdError::NotTrusted(to.clone()));
    assert_eq!(fixture.cwd(), from);

    let change = fixture
        .business
        .set_cwd(&fixture.session_id, to.clone(), Some(true))
        .await
        .unwrap();
    assert_eq!(change.directory, to);
    assert!(!change.trusted, "查询失败时的 trusted 为 false");
}

/// 宿主没有注入信任端口时按未受信任处理：显式 `trust=false` 拒绝，`trust=true` 放行但无法登记。
#[tokio::test]
async fn cd_without_a_trust_source_handles_explicit_and_omitted_trust() {
    let session = Arc::new(CwdFakeSession::new());
    let transcript = CwdFakeTranscript::new();
    let meta = CwdFakeMeta::new();
    let events = RecordingEvents::new();
    let business = doubles::business(&session, &transcript, &meta, &events);
    let root = tempfile::tempdir().unwrap();
    let from = directory(root.path(), "from");
    let to = directory(root.path(), "to");
    let session_id = SessionId::from("session-cd-no-trust");
    session.register(&session_id, from.clone());

    let error = business
        .set_cwd(&session_id, to.clone(), Some(false))
        .await
        .unwrap_err();

    assert_eq!(error, CwdError::NotTrusted(to.clone()));
    assert_eq!(session.cwd_of(&session_id), Some(from));
    assert!(transcript.flush_calls().is_empty());
    assert!(events.payloads().is_empty());
    let change = business
        .set_cwd(&session_id, to.clone(), Some(true))
        .await
        .unwrap();
    assert_eq!(change.directory, to);
    assert!(!change.trusted, "缺少信任来源时无法登记，trusted 为 false");
}

/// 迁移失败：返回 Migration，会话保持原目录，且不更新 cwd、不发目录变更事件。
#[tokio::test]
async fn a_failed_relocation_keeps_the_original_directory() {
    let fixture = Fixture::start();
    let from = fixture.directory("from");
    let to = fixture.directory("to");
    fixture.register_at(&from);
    fixture.transcript.fail_relocate(relocation_io_error());

    let error = fixture
        .business
        .set_cwd(&fixture.session_id, to.clone(), Some(false))
        .await
        .unwrap_err();

    assert!(
        matches!(error, CwdError::Migration(ref reason) if reason.contains("relocation")),
        "迁移失败应映射为 Migration，实得 {error:?}"
    );
    assert_eq!(fixture.cwd(), from, "迁移失败必须保持原目录");
    assert_eq!(
        fixture.transcript.flushed(),
        vec![fixture.session_id.clone()],
        "迁移前已 flush"
    );
    assert!(
        fixture.events.payloads().is_empty(),
        "迁移失败不得发目录变更事件"
    );
}

/// 同一会话的两次并发 cd 串行执行：迁移的最大并行度是 1，第二项的 previous 是第一项的结果。
#[tokio::test]
async fn concurrent_cd_requests_for_one_session_run_serially() {
    let fixture = Fixture::start();
    let from = fixture.directory("from");
    let second = fixture.directory("second");
    let third = fixture.directory("third");
    fixture.register_at(&from);
    let gate = Arc::new(Notify::new());
    fixture.transcript.hold_relocate(Arc::clone(&gate));

    let first = {
        let business = Arc::clone(&fixture.business);
        let session_id = fixture.session_id.clone();
        let target = second.clone();
        tokio::spawn(async move { business.set_cwd(&session_id, target, Some(false)).await })
    };
    // 等第一项进入迁移（此时它还握着串行锁）。
    wait_for_relocations(&fixture.transcript, 1).await;

    let pending = {
        let business = Arc::clone(&fixture.business);
        let session_id = fixture.session_id.clone();
        let target = third.clone();
        tokio::spawn(async move { business.set_cwd(&session_id, target, Some(false)).await })
    };
    // 给第二项足够时间跑到锁前：它必须还在排队。
    sleep(Duration::from_millis(50)).await;
    assert_eq!(
        fixture.transcript.relocations().len(),
        1,
        "第一项迁移未完成时第二项不得开始迁移"
    );

    gate.notify_one();
    let first = first.await.unwrap().unwrap();
    let second_change = pending.await.unwrap().unwrap();

    assert_eq!(first.previous_directory, from);
    assert_eq!(first.directory, second);
    assert_eq!(
        second_change.previous_directory, second,
        "第二项看到的是第一项完成后的目录"
    );
    assert_eq!(second_change.directory, third);
    assert_eq!(
        fixture.transcript.max_in_flight(),
        1,
        "同一会话的迁移不得并发"
    );
    assert_eq!(fixture.events.payloads().len(), 2);
}

/// 队内失败不阻塞后续请求：第一项迁移失败后，第二项照常执行。
#[tokio::test]
async fn a_failed_cd_does_not_block_the_next_request() {
    let fixture = Fixture::start();
    let from = fixture.directory("from");
    let to = fixture.directory("to");
    fixture.register_at(&from);
    fixture.transcript.fail_relocate(relocation_io_error());

    let first = fixture
        .business
        .set_cwd(&fixture.session_id, to.clone(), Some(false))
        .await;
    assert!(first.is_err(), "第一项应因迁移失败而报错");
    fixture.transcript.clear_failures();

    let second = timeout(
        Duration::from_secs(5),
        fixture
            .business
            .set_cwd(&fixture.session_id, to, Some(false)),
    )
    .await
    .expect("失败项不得占用下一项的串行锁")
    .unwrap();
    assert_eq!(second.previous_directory, from);
}

/// 目录校验：相对路径、不存在的路径、以及指向普通文件的路径都按 InvalidDirectory 拒掉。
#[tokio::test]
async fn cd_validates_the_target_directory() {
    let fixture = Fixture::start();
    let from = fixture.directory("from");
    fixture.register_at(&from);
    let file = fixture.root.path().join("note.txt");
    std::fs::write(&file, "x").unwrap();

    for target in [
        PathBuf::from("relative-dir"),
        fixture.root.path().join("missing"),
        file,
    ] {
        let error = fixture
            .business
            .set_cwd(&fixture.session_id, target.clone(), Some(false))
            .await
            .unwrap_err();
        assert_eq!(
            error,
            CwdError::InvalidDirectory(target),
            "非法目标应按 InvalidDirectory 拒绝"
        );
    }
    assert_eq!(fixture.cwd(), from);
    assert!(
        fixture.transcript.flush_calls().is_empty(),
        "校验失败不触碰转录"
    );
}

/// 会话不存在：`cd` 返回 NotFound。
#[tokio::test]
async fn unknown_session_is_not_found() {
    let fixture = Fixture::start();
    let directory = fixture.directory("target");
    let missing = SessionId::from("session-cd-missing");

    assert_eq!(
        fixture
            .business
            .set_cwd(&missing, directory, Some(false))
            .await
            .unwrap_err(),
        CwdError::NotFound
    );
}

/// `get_session` 富化失败时降级为最小会话对象，`cd` 本身照常成功。
#[tokio::test]
async fn cd_survives_a_session_lookup_failure() {
    let fixture = Fixture::start();
    let from = fixture.directory("from");
    let to = fixture.directory("to");
    fixture.register_at(&from);
    fixture.session.fail_get_session(true);

    let change = fixture
        .business
        .set_cwd(&fixture.session_id, to.clone(), Some(false))
        .await
        .unwrap();

    assert_eq!(change.session.info.id, fixture.session_id);
    assert_eq!(change.session.info.directory, to);
    assert!(change.session.title.is_none(), "降级对象没有标题");
    assert_eq!(fixture.cwd(), to);
}

/// 会话只在存储里、尚未登记（服务重启后还没被客户端恢复）：`cd` 先恢复会话再执行；
/// 存储里也没有的会话才报 `NotFound`。
#[tokio::test]
async fn cd_restores_a_session_that_is_only_in_storage() {
    let fixture = Fixture::start();
    let recorded = fixture.directory("recorded");
    let to = fixture.directory("to");
    fixture
        .session
        .store_dormant(&fixture.session_id, recorded.clone());
    assert_eq!(
        fixture.session.cwd_of(&fixture.session_id),
        None,
        "前提：会话尚未登记"
    );

    let change = fixture
        .business
        .set_cwd(&fixture.session_id, to.clone(), Some(false))
        .await
        .unwrap();
    assert_eq!(
        change.previous_directory, recorded,
        "恢复后以存储里记录的目录作为原目录"
    );
    assert_eq!(fixture.cwd(), to);
    assert_eq!(
        fixture.session.opened(),
        vec![fixture.session_id.clone()],
        "只恢复一次"
    );

    let unknown = SessionId::from("never-stored");
    let error = fixture
        .business
        .set_cwd(&unknown, to, Some(false))
        .await
        .unwrap_err();
    assert_eq!(error, CwdError::NotFound, "存储里也没有才是会话不存在");
}

/// 禁用持久化的会话没有转录：`cd` 不 flush、不迁移，直接改工作目录并发目录变更事件。
#[tokio::test]
async fn cd_skips_transcript_work_for_a_session_without_persistence() {
    let fixture = Fixture::start();
    let from = fixture.directory("from");
    let to = fixture.directory("to");
    fixture.register_at(&from);
    fixture.session.disable_persistence(&fixture.session_id);

    fixture
        .business
        .set_cwd(&fixture.session_id, to.clone(), Some(false))
        .await
        .unwrap();

    assert_eq!(fixture.cwd(), to);
    assert!(
        fixture.transcript.flush_calls().is_empty(),
        "没有转录就不该 flush"
    );
    assert!(
        fixture.transcript.relocations().is_empty(),
        "没有转录就不该迁移"
    );
    assert!(
        fixture.meta.writes().is_empty(),
        "关闭持久化的会话没有可落盘的元数据事实，不写入 session-meta"
    );
    assert_eq!(fixture.events.payloads().len(), 1, "仍然要发目录变更事件");
}

/// 工作目录写入 session-meta 失败：`cd` 整体失败并回滚——会话回到原目录、转录搬回原处、
/// 不发目录变更事件，调用方可以重试。
#[tokio::test]
async fn a_failed_session_meta_write_rolls_the_directory_and_transcript_back() {
    let fixture = Fixture::start();
    let from = fixture.directory("from");
    let to = fixture.directory("to");
    fixture.register_at(&from);
    fixture.meta.fail_writes();

    let error = fixture
        .business
        .set_cwd(&fixture.session_id, to.clone(), Some(false))
        .await
        .unwrap_err();

    assert!(
        matches!(error, CwdError::Migration(ref reason) if reason.contains("session meta")),
        "写入失败应映射为 Migration，实得 {error:?}"
    );
    assert_eq!(fixture.cwd(), from, "写入失败后会话必须回到原目录");
    assert_eq!(
        fixture.transcript.relocations(),
        vec![
            (fixture.session_id.clone(), to),
            (fixture.session_id.clone(), from)
        ],
        "转录应先迁到新目录，回滚时再搬回原目录"
    );
    assert!(
        fixture.events.payloads().is_empty(),
        "回滚后不得发目录变更事件"
    );
}

/// 会话创建钩子：把会话当前的工作目录写入 session-meta。
#[tokio::test]
async fn session_created_records_the_current_directory_in_session_meta() {
    let fixture = Fixture::start();
    let created = fixture.directory("created");
    fixture.register_at(&created);

    fixture
        .business
        .on_session_created(&fixture.session_id)
        .await;

    assert_eq!(
        fixture.meta.writes(),
        vec![cwd_write(&created)],
        "创建会话时应写入创建时的工作目录"
    );
}

/// 创建钩子读不到工作目录（会话只有工作区标识，或尚未登记）时不写入，也不把失败交给发布方。
#[tokio::test]
async fn session_created_writes_nothing_for_a_session_without_a_directory() {
    let fixture = Fixture::start();

    fixture
        .business
        .on_session_created(&SessionId::from("session-without-cwd"))
        .await;

    assert!(fixture.meta.writes().is_empty(), "读不到工作目录时不应写入");
}

/// 创建钩子写入失败只记日志：会话创建不受影响，发布 `session-management/session/created` 的一方不会看到错误。
#[tokio::test]
async fn a_failed_session_meta_write_on_create_is_not_propagated() {
    let fixture = Fixture::start();
    let created = fixture.directory("created");
    fixture.register_at(&created);
    fixture.meta.fail_writes();

    fixture
        .business
        .on_session_created(&fixture.session_id)
        .await;

    assert!(
        fixture.meta.value(META_PLUGIN, META_CWD).is_none(),
        "写入失败时 session-meta 里没有工作目录记录"
    );
}

/// 关闭持久化的会话没有可落盘的元数据事实：创建钩子不写入 session-meta。
#[tokio::test]
async fn session_created_skips_session_meta_for_a_session_without_persistence() {
    let fixture = Fixture::start();
    let created = fixture.directory("created");
    fixture.register_at(&created);
    fixture.session.disable_persistence(&fixture.session_id);

    fixture
        .business
        .on_session_created(&fixture.session_id)
        .await;

    assert!(
        fixture.meta.writes().is_empty(),
        "关闭持久化的会话不应写入 session-meta"
    );
}

/// 待落盘会话：本插件照常写 cwd 记录，由 session-meta 在内存缓存并在物化后落盘。
#[tokio::test]
async fn a_pending_session_writes_cwd_through_session_meta() {
    let root = tempfile::tempdir().unwrap();
    let from = directory(root.path(), "from");
    let to = directory(root.path(), "to");
    let session = Arc::new(CwdFakeSession::new());
    let session_id = SessionId::from("pending-cwd");
    session.register(&session_id, from.clone());
    let transcript = CwdFakeTranscript::new();
    let meta = CwdFakeMeta::new();
    let events = RecordingEvents::new();
    let business = doubles::business(&session, &transcript, &meta, &events);

    business.on_session_created(&session_id).await;
    business
        .set_cwd(&session_id, to.clone(), Some(true))
        .await
        .unwrap();
    assert_eq!(meta.writes(), vec![cwd_write(&from), cwd_write(&to)]);

    // 消息补写按值比对：已有相同记录时不再重复写。
    business.on_session_message(&session_id).await;
    assert_eq!(meta.writes(), vec![cwd_write(&from), cwd_write(&to)]);
    business.on_session_message(&session_id).await;
    assert_eq!(meta.writes().len(), 2);
}

/// 已有 cwd 记录时消息补写不覆盖：worktree 的临时运行时目录切换（不动真实工作目录）后，
/// 消息事件触发的 record_current_cwd 不把 cwd 元数据改成临时目录。
#[tokio::test]
async fn a_message_does_not_overwrite_an_existing_cwd_record() {
    let fixture = Fixture::start();
    let from = fixture.directory("from");
    let temporary = fixture.directory("temporary");
    fixture.register_at(&from);
    fixture
        .business
        .on_session_created(&fixture.session_id)
        .await;
    assert_eq!(fixture.meta.writes(), vec![cwd_write(&from)]);

    fixture
        .session
        .change_current_cwd(&fixture.session_id, temporary)
        .unwrap();
    fixture
        .business
        .on_session_message(&fixture.session_id)
        .await;
    assert_eq!(
        fixture.meta.writes(),
        vec![cwd_write(&from)],
        "消息补写只补缺失记录，不覆盖已有 cwd 记录"
    );
}

/// 会话删除后回收锁槽位：回收后再发 `cd` 照常串行执行。
#[tokio::test]
async fn forget_session_reclaims_the_lock_slot() {
    let fixture = Fixture::start();
    let from = fixture.directory("from");
    let to = fixture.directory("to");
    fixture.register_at(&from);

    fixture.business.forget_session(&fixture.session_id);
    fixture
        .business
        .set_cwd(&fixture.session_id, to.clone(), Some(false))
        .await
        .unwrap();
    assert_eq!(fixture.cwd(), to);
}

/// 等到替身记录的迁移次数达到 `expected`；超时即失败。
async fn wait_for_relocations(transcript: &CwdFakeTranscript, expected: usize) {
    timeout(Duration::from_secs(5), async {
        while transcript.relocations().len() < expected {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("relocation starts before timeout");
}
