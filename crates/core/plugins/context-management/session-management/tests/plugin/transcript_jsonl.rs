//! `transcript-jsonl` 后端经过真实运行时挂载后注册进 `TranscriptService`，并由该服务路由读写。
//!
//! 与 `plugin/storage.rs` 同一套 harness：`Runtime` + `PreparedPlugin::prepare` + `context.spawn`。
//! 先挂载提供 `TranscriptService` 的 `transcript` 契约插件，再挂载依赖它的 `transcript-jsonl`。
//! 后端配置用 `tempfile::tempdir()` 作 `config_home`；生产写队列参数固定。

use codeagent_plugin_session_management::ContextServiceSnapshot;
use context_management_contracts::transcript::transcript::{UserEntryInput, UserMessage};
use context_management_contracts::transcript::{UserEntryInputExt, UserMessageExt};
use std::convert::Infallible;
use std::future::ready;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use codeagent_plugin_session_management::codeagent::transcript::Transcript;
use codeagent_plugin_session_management::codeagent::transcript_jsonl::{
    JsonlStore, JsonlStoreConfig,
};
use codeagent_plugin_session_management::plugin::codeagent::transcript_jsonl::{
    TranscriptJsonl, TranscriptJsonlApplyError, TranscriptJsonlPrepareError,
};
use context_management_contracts::BoxFuture;
use context_management_contracts::session::{ListSessionsParams, MessageBlock, MessageId};
use context_management_contracts::transcript::JSONL_BACKEND_KIND;
use context_management_contracts::transcript::empty_entry_stream;
use context_management_contracts::transcript::service::TranscriptService;
use context_management_contracts::transcript::transcript::{
    AppendReceipt, BoxEntryStream, ChainEntryInput, DeleteReport, EntryInput, EntryRecord,
    EntryValue, OperationId, ReadChunk, ReadParams, ReadStreamParams, Revision, StoreError,
    TranscriptApi, TranscriptError, TranscriptMessageInput, TranscriptStoreBackend,
    TranscriptSummary, TranscriptTarget,
};
use cordis_plugin_sdk::{
    FiberHandle, FiberSnapshot, FiberState, GenerationId, InjectSpec, LifecycleError, Plugin,
    PluginRunContext, PreparationError, PreparedPlugin, ResourceError, Runtime, Service,
    UpdateOutcome,
};
use core_contracts::SessionId;
use tokio::{runtime::Handle, time::timeout};

/// 测试用后端配置：`config_home = home`。
fn config(home: &Path) -> JsonlStoreConfig {
    JsonlStoreConfig::new(home)
}

/// 一条用户消息；`uuid` 缺省，由后端生成并经回执返回。
fn user_input(cwd: &str, text: &str) -> EntryInput {
    EntryInput::TranscriptMessage(Box::new(TranscriptMessageInput::User(UserEntryInput::new(
        ChainEntryInput {
            uuid: None,
            timestamp: "2026-12-02T00:00:00.000Z".into(),
            is_sidechain: false,
            cwd: cwd.to_owned(),
            user_type: "external".into(),
            version: "1".into(),
        },
        Default::default(),
        UserMessage::from_blocks(
            MessageId::default(),
            &[MessageBlock::Text {
                text: text.to_owned(),
            }],
            false,
        ),
        false,
    ))))
}

/// 单个文本块的消息内容在磁盘上的形态（内容块以 `part_type` 判别）。
fn text_content(text: &str) -> EntryValue {
    // 单文本块的消息把内容写成字符串。
    serde_json::json!(text)
}

/// 断言再注册一个**配置不同**的 jsonl 后端被拒：服务里已经有同类后端，且配置指纹不相等（R35）。
#[track_caller]
fn assert_jsonl_already_registered(home: &Path, service: &TranscriptService) {
    let other_home = home.join("another-config-home");
    assert!(
        matches!(
            service
                .api
                .register_store(Box::new(JsonlStore::new(config(&other_home)))),
            Err(StoreError::AlreadyRegistered { backend_kind }) if backend_kind == JSONL_BACKEND_KIND
        ),
        "a jsonl backend with a different config must be rejected with AlreadyRegistered"
    );
}

/// 断言以**相同配置**再注册一个 jsonl 后端是幂等的：`Ok(())`，先注册的实例保留（R35）。
#[track_caller]
fn assert_same_config_reregistration_is_idempotent(home: &Path, service: &TranscriptService) {
    service
        .api
        .register_store(Box::new(JsonlStore::new(config(home))))
        .expect("re-registering the same jsonl config must be idempotent");
}

/// 等待 fiber 离开 `Pending`（上限 5 s），返回它的启动快照；启动失败由 `ready` 报错。
async fn leave_pending(fiber: &FiberHandle) -> FiberSnapshot {
    timeout(Duration::from_secs(5), async {
        let mut revision = fiber.state().revision;
        loop {
            let snapshot = fiber.ready().await.unwrap();
            if snapshot.state != FiberState::Pending {
                return snapshot;
            }
            revision = fiber.wait_state(revision).await.unwrap().revision;
        }
    })
    .await
    .expect("fiber must leave Pending within 5 s")
}

/// 等待 fiber 在一个不同于 `previous` 的代次里重新到达 `Active`（上限 5 s），返回该快照。
/// 期间若启动失败，`ready` 会带着失败原因 panic。
async fn await_new_active_generation(
    fiber: &FiberHandle,
    previous: Option<GenerationId>,
) -> FiberSnapshot {
    timeout(Duration::from_secs(5), async {
        let mut revision = fiber.state().revision;
        loop {
            let snapshot = fiber.ready().await.unwrap();
            if snapshot.state == FiberState::Active && snapshot.generation_id != previous {
                return snapshot;
            }
            revision = fiber.wait_state(revision).await.unwrap().revision;
        }
    })
    .await
    .expect("fiber must become Active in a new generation within 5 s")
}

/// 另一种类别的后端（`kind = "test-other"`），所有操作都是空操作。只用来证明提供方重启之后
/// 服务的注册表仍然健康：不同类别的后端照常注册成功，被拒的只有同类的 jsonl。
struct OtherKindBackend;

impl TranscriptStoreBackend for OtherKindBackend {
    fn kind(&self) -> &'static str {
        "test-other"
    }

    fn create_transcripts<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _working_directory: &'a Path,
        _parent_session_id: Option<SessionId>,
    ) -> BoxFuture<'a, Result<(), TranscriptError>> {
        Box::pin(ready(Ok(())))
    }

    fn append_entry<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _entry: EntryValue,
        _expected_revision: Option<Revision>,
        _operation_id: Option<OperationId>,
    ) -> BoxFuture<'a, Result<AppendReceipt, TranscriptError>> {
        Box::pin(ready(Ok(AppendReceipt {
            entry_seq: 0,
            revision: 0,
            receipt_id: String::new(),
            uuid: String::new(),
        })))
    }

    fn read_events<'a>(
        &'a self,
        _target: &'a TranscriptTarget,
        _params: &'a ReadParams,
    ) -> BoxFuture<'a, Result<Vec<EntryRecord>, TranscriptError>> {
        Box::pin(ready(Ok(Vec::new())))
    }

    fn read_events_stream<'a>(
        self: Arc<Self>,
        _target: &'a TranscriptTarget,
        _params: ReadStreamParams,
        _chunk: ReadChunk,
    ) -> BoxEntryStream<'a> {
        empty_entry_stream()
    }

    fn flush<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), TranscriptError>> {
        Box::pin(ready(Ok(())))
    }

    /// 该替身只用于"同类后端去重"用例，迁移不做真实动作，直接成功。
    fn relocate_transcript<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _to_working_directory: &'a Path,
    ) -> BoxFuture<'a, Result<(), TranscriptError>> {
        Box::pin(ready(Ok(())))
    }

    fn delete_transcript<'a>(
        &'a self,
        session_id: &'a SessionId,
        await_deletion: bool,
    ) -> BoxFuture<'a, Result<DeleteReport, TranscriptError>> {
        Box::pin(ready(Ok(DeleteReport {
            session_id: session_id.as_str().to_owned(),
            unflushed_count: 0,
            file_removed: None,
            awaited: await_deletion,
        })))
    }

    fn list_transcripts(
        &self,
        _limit: Option<u32>,
    ) -> BoxFuture<'_, Result<Vec<TranscriptSummary>, TranscriptError>> {
        Box::pin(ready(Ok(Vec::new())))
    }
}

/// 经 `service` 完成 创建 → 追加 → flush → 读回，断言恰好一条内容为 `text` 的用户消息。
async fn assert_round_trip(service: &TranscriptService, home: &Path, text: &str) -> SessionId {
    let session: SessionId = uuid::Uuid::new_v4().to_string().into();
    service
        .api
        .create_transcripts(&session, home, None)
        .await
        .unwrap();
    service
        .api
        .append_entry(&session, user_input("/w", text), None, None)
        .await
        .unwrap();
    service.api.flush(&session).await.unwrap();
    let records = service
        .api
        .read_events(
            &TranscriptTarget::Session(session.clone()),
            &ReadParams::default(),
        )
        .await
        .unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].revision, 0);
    assert_eq!(records[0].entry["message"]["content"], text_content(text));
    session
}

#[test]
fn transcript_jsonl_plugin_prepare_rejects_an_empty_config_home() {
    assert_eq!(TranscriptJsonl.name(), "transcript-jsonl");
    assert!(matches!(
        PreparedPlugin::prepare(TranscriptJsonl, JsonlStoreConfig::new("")),
        Err(PreparationError::Configuration(
            TranscriptJsonlPrepareError::EmptyConfigHome
        ))
    ));
    assert_eq!(
        TranscriptJsonlPrepareError::EmptyConfigHome.to_string(),
        "transcript-jsonl: config_home must not be empty"
    );
    // 非空 `config_home` 通过校验，原样进入运行输入。
    let prepared = PreparedPlugin::prepare(TranscriptJsonl, config(Path::new("/home/x"))).unwrap();
    assert_eq!(prepared.name(), "transcript-jsonl");
}

#[test]
fn transcript_jsonl_plugin_declares_the_transcript_service_as_its_only_requirement() {
    let prepared = PreparedPlugin::prepare(TranscriptJsonl, config(Path::new("/home/x"))).unwrap();
    let dependencies = prepared.dependencies().entries();
    assert_eq!(dependencies.len(), 1);
    assert_eq!(dependencies[0].name, TranscriptService::NAME);
    assert!(dependencies[0].required);
    assert_eq!(
        dependencies[0].rust_type,
        std::any::type_name::<TranscriptService>()
    );
}

#[tokio::test]
async fn transcript_jsonl_plugin_registers_the_backend_and_the_service_routes_to_it() {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let home = tempfile::tempdir().unwrap();
    let provider = context
        .spawn(PreparedPlugin::prepare(Transcript::new(), ()).unwrap())
        .await
        .unwrap();
    provider.ready().await.unwrap();
    let service = context.service_snapshot::<TranscriptService>().unwrap();
    let session: SessionId = uuid::Uuid::new_v4().to_string().into();

    // 挂载后端之前：服务里没有可路由的后端。
    assert!(matches!(
        service
            .api
            .create_transcripts(&session, home.path(), None)
            .await,
        Err(TranscriptError::BackendUnavailable { .. })
    ));

    let backend = context
        .spawn(PreparedPlugin::prepare(TranscriptJsonl, config(home.path())).unwrap())
        .await
        .unwrap();
    assert_eq!(leave_pending(&backend).await.state, FiberState::Active);

    // apply 已把一个 jsonl 后端注册进服务：同配置再注册是幂等重注册（先注册者保留）；配置不同的
    // 同类后端被拒（R35）。
    assert_same_config_reregistration_is_idempotent(home.path(), &service);
    assert_jsonl_already_registered(home.path(), &service);

    // 服务把会话路由到 jsonl 后端：创建 → 追加 → flush → 读回。
    service
        .api
        .create_transcripts(&session, home.path(), None)
        .await
        .unwrap();
    let receipt = service
        .api
        .append_entry(
            &session,
            user_input("/w", "hello from the plugin"),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(receipt.entry_seq, 0);
    assert_eq!(receipt.revision, 0);
    assert_eq!(receipt.receipt_id, format!("{}:0", session.as_str()));
    service.api.flush(&session).await.unwrap();
    let target = TranscriptTarget::Session(session.clone());
    let records = service
        .api
        .read_events(&target, &ReadParams::default())
        .await
        .unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].revision, 0);
    assert_eq!(records[0].entry["type"], "user");
    assert_eq!(records[0].entry["uuid"], receipt.uuid.to_string());
    assert_eq!(
        records[0].entry["message"]["content"],
        text_content("hello from the plugin")
    );
    // 条目落在 `config_home` 之下：后端的全量扫描能列出这个会话。
    let listed = service
        .api
        .list_transcripts(&ListSessionsParams::default())
        .await
        .unwrap();
    assert_eq!(
        listed
            .iter()
            .map(|summary| summary.session_id.as_str())
            .collect::<Vec<_>>(),
        [session.as_str()]
    );

    backend.dispose().await.unwrap();
    provider.dispose().await.unwrap();
    assert!(context.service_snapshot::<TranscriptService>().is_err());
}

#[tokio::test]
async fn transcript_jsonl_plugin_waits_for_the_transcript_service_before_it_registers() {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let home = tempfile::tempdir().unwrap();

    // `TranscriptService` 尚未发布：停在 Pending，并点名缺失的依赖。
    let backend = context
        .spawn(PreparedPlugin::prepare(TranscriptJsonl, config(home.path())).unwrap())
        .await
        .unwrap();
    let snapshot = backend.state();
    assert_eq!(snapshot.state, FiberState::Pending);
    assert_eq!(snapshot.missing_dependencies, [TranscriptService::NAME]);
    assert!(context.service_snapshot::<TranscriptService>().is_err());

    // 服务发布之后自动启动并注册后端。
    let provider = context
        .spawn(PreparedPlugin::prepare(Transcript::new(), ()).unwrap())
        .await
        .unwrap();
    assert_eq!(leave_pending(&backend).await.state, FiberState::Active);
    let service = context.service_snapshot::<TranscriptService>().unwrap();
    assert_same_config_reregistration_is_idempotent(home.path(), &service);
    assert_jsonl_already_registered(home.path(), &service);

    // 提供方退出时撤回服务，后端插件回到 Pending（不失败、不再注册）。
    provider.dispose().await.unwrap();
    assert!(context.service_snapshot::<TranscriptService>().is_err());
    let snapshot = timeout(Duration::from_secs(5), async {
        let mut revision = backend.state().revision;
        loop {
            let snapshot = backend.state();
            if snapshot.state == FiberState::Pending {
                return snapshot;
            }
            revision = backend.wait_state(revision).await.unwrap().revision;
        }
    })
    .await
    .expect("backend must return to Pending within 5 s");
    assert_eq!(snapshot.missing_dependencies, [TranscriptService::NAME]);

    backend.dispose().await.unwrap();
}

#[tokio::test]
async fn provider_restart_keeps_the_registered_backend_and_the_plugin_becomes_active_again() {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let home = tempfile::tempdir().unwrap();
    let provider = context
        .spawn(PreparedPlugin::prepare(Transcript::new(), ()).unwrap())
        .await
        .unwrap();
    provider.ready().await.unwrap();
    let backend = context
        .spawn(PreparedPlugin::prepare(TranscriptJsonl, config(home.path())).unwrap())
        .await
        .unwrap();
    let first = leave_pending(&backend).await;
    assert_eq!(first.state, FiberState::Active);

    // 重启之前：会话已选型到 jsonl 后端，并写入一条带幂等键的条目。
    let previous_service = context.service_snapshot::<TranscriptService>().unwrap();
    let session = assert_round_trip(
        &previous_service,
        home.path(),
        "before the provider restart",
    )
    .await;
    let operation: OperationId = "op-survives-the-provider-restart".into();
    let before = previous_service
        .api
        .append_entry(
            &session,
            user_input("/w", "idempotent entry"),
            None,
            Some(operation.clone()),
        )
        .await
        .unwrap();
    assert_eq!(before.revision, 1);
    previous_service.api.flush(&session).await.unwrap();

    // 提供方重启：restart() 复用同一个 Transcript 准备值，只换一代服务发布；框架随即重启
    // 依赖它的本插件，本插件在新代次里再次 apply。
    provider.restart().await.unwrap();
    assert_eq!(provider.state().state, FiberState::Active);
    let again = await_new_active_generation(&backend, first.generation_id).await;
    assert_ne!(again.generation_id, first.generation_id);

    // 服务是新一代的发布，背后仍是同一个 Transcript——也就是第一次 apply 注册的那个后端实例：
    // 进程内幂等表命中，重复提交返回原回执、不再写入。
    let service = context.service_snapshot::<TranscriptService>().unwrap();
    assert!(
        !Arc::ptr_eq(&previous_service, &service),
        "the provider must publish a new service value"
    );
    let replay = service
        .api
        .append_entry(
            &session,
            user_input("/w", "must not be written"),
            None,
            Some(operation),
        )
        .await
        .unwrap();
    assert_eq!(
        (
            replay.entry_seq,
            replay.revision,
            replay.receipt_id.as_str(),
            replay.uuid
        ),
        (
            before.entry_seq,
            before.revision,
            before.receipt_id.as_str(),
            before.uuid
        ),
        "the replayed operation must return the original receipt"
    );
    let records = service
        .api
        .read_events(
            &TranscriptTarget::Session(session.clone()),
            &ReadParams::default(),
        )
        .await
        .unwrap();
    assert_eq!(
        records.len(),
        2,
        "the replayed operation must not add a record"
    );
    assert_eq!(
        records[0].entry["message"]["content"],
        text_content("before the provider restart")
    );
    assert_eq!(
        records[1].entry["message"]["content"],
        text_content("idempotent entry")
    );

    // 服务照常把新会话路由到 jsonl 后端：创建 → 追加 → flush → 读回。
    assert_round_trip(&service, home.path(), "after the provider restart").await;

    // 从服务的角度：以相同配置再注册是幂等的（新代次的 apply 正是靠它重新 Active）；配置不同的
    // jsonl 后端仍被拒；不同类别的后端照常注册成功。
    assert_same_config_reregistration_is_idempotent(home.path(), &service);
    assert_jsonl_already_registered(home.path(), &service);
    service
        .api
        .register_store(Box::new(OtherKindBackend))
        .unwrap();
    assert_same_config_reregistration_is_idempotent(home.path(), &service);
    assert_jsonl_already_registered(home.path(), &service);

    backend.dispose().await.unwrap();
    provider.dispose().await.unwrap();
}

/// 配置更新会先撤销旧代次注册的后端，再让新代次按新配置注册并接管：新会话落在新 `config_home`，
/// 旧后端不再接收请求。
#[tokio::test]
async fn a_config_update_switches_the_backend_to_the_new_config_home() {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let home = tempfile::tempdir().unwrap();
    let other_home = tempfile::tempdir().unwrap();
    let provider = context
        .spawn(PreparedPlugin::prepare(Transcript::new(), ()).unwrap())
        .await
        .unwrap();
    provider.ready().await.unwrap();
    let backend = context
        .spawn(PreparedPlugin::prepare(TranscriptJsonl, config(home.path())).unwrap())
        .await
        .unwrap();
    assert_eq!(leave_pending(&backend).await.state, FiberState::Active);

    // 配置更新：新输入经 prepare，新代次再次 apply。
    let outcome = backend
        .update::<TranscriptJsonl>(config(other_home.path()))
        .await
        .unwrap();
    assert!(
        matches!(outcome, UpdateOutcome::Committed(ref snapshot) if snapshot.state == FiberState::Active),
        "the updated generation must activate, got {outcome:?}"
    );
    backend.ready().await.unwrap();

    // 新代次的后端接管：新会话 创建 → 追加 → flush → 读回，落在新的 config_home。
    let service = context.service_snapshot::<TranscriptService>().unwrap();
    let session = assert_round_trip(&service, other_home.path(), "after the config update").await;
    let stored = other_home.path().join("projects");
    assert!(
        std::fs::read_dir(stored)
            .unwrap()
            .flatten()
            .any(|entry| entry.path().join(format!("{session}.v2.jsonl")).is_file()),
        "the new backend owns the transcript under the new config_home"
    );
    assert!(
        !home.path().join("projects").exists(),
        "the withdrawn backend no longer receives new transcripts"
    );
    // 注册表已换新：新配置仍幂等，旧配置仍冲突。
    assert_same_config_reregistration_is_idempotent(other_home.path(), &service);
    assert_jsonl_already_registered(home.path(), &service);

    backend.dispose().await.unwrap();
    let withdrawn = service
        .api
        .create_transcripts(&SessionId::from("after-unload"), other_home.path(), None)
        .await;
    assert!(
        matches!(withdrawn, Err(TranscriptError::BackendUnavailable { .. })),
        "卸载后不能再把新请求写进旧后端"
    );
    provider.dispose().await.unwrap();
}

/// 只对 `register_store` 有响应的假 API：无论传入什么后端都返回预先设定的答复（`None` 即 `Ok(())`）；
/// 其余方法不应被调用。
#[derive(Clone)]
struct ScriptedApi(Option<StoreError>);

impl TranscriptApi for ScriptedApi {
    fn register_store(&self, _: Box<dyn TranscriptStoreBackend>) -> Result<(), StoreError> {
        match &self.0 {
            Some(error) => Err(error.clone()),
            None => Ok(()),
        }
    }

    fn unregister_store(&self, _: &str) -> Result<(), StoreError> {
        Ok(())
    }

    fn create_transcripts<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _working_directory: &'a Path,
        _parent_session_id: Option<SessionId>,
    ) -> BoxFuture<'a, Result<(), TranscriptError>> {
        unreachable!("this test only calls register_store")
    }

    fn append_entry<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _entry: EntryInput,
        _expected_revision: Option<Revision>,
        _operation_id: Option<OperationId>,
    ) -> BoxFuture<'a, Result<AppendReceipt, TranscriptError>> {
        unreachable!("this test only calls register_store")
    }

    fn read_events<'a>(
        &'a self,
        _target: &'a TranscriptTarget,
        _params: &'a ReadParams,
    ) -> BoxFuture<'a, Result<Vec<EntryRecord>, TranscriptError>> {
        unreachable!("this test only calls register_store")
    }

    fn read_events_stream<'a>(
        &'a self,
        _target: &'a TranscriptTarget,
        _params: ReadStreamParams,
        _chunk: ReadChunk,
    ) -> BoxEntryStream<'a> {
        empty_entry_stream()
    }

    fn flush<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), TranscriptError>> {
        unreachable!("this test only calls register_store")
    }

    fn relocate_transcript<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _to_working_directory: &'a Path,
    ) -> BoxFuture<'a, Result<(), TranscriptError>> {
        unreachable!("this test only calls register_store")
    }

    fn delete_transcript<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _await_deletion: bool,
    ) -> BoxFuture<'a, Result<DeleteReport, TranscriptError>> {
        unreachable!("this test only calls register_store")
    }

    fn list_transcripts<'a>(
        &'a self,
        _params: &'a ListSessionsParams,
    ) -> BoxFuture<'a, Result<Vec<TranscriptSummary>, TranscriptError>> {
        unreachable!("this test only calls register_store")
    }
}

/// 发布一个 `api` 由测试指定的 `TranscriptService`：用来给后端插件喂各种 `register_store` 的答复。
struct ScriptedProvider;

impl Plugin for ScriptedProvider {
    type Config = ScriptedApi;
    type Input = Arc<ScriptedApi>;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        TranscriptService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(Arc::new(config))
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(Arc::new(TranscriptService {
            api: Box::new((**input).clone()),
        }))?;
        Ok(())
    }
}

/// 适配器对 `register_store` 答复的映射（R35，取代 R30）：`Ok(())` → 本插件 Active；**任何** `Err`
/// → `Register(..)` 启动失败——包括同类的 `AlreadyRegistered`（同配置的幂等重注册由契约层直接返回
/// `Ok(())`，根本不会走到这里；能走到这里的 `AlreadyRegistered` 只可能是配置不同的冲突）。
#[tokio::test]
async fn every_register_store_error_fails_the_activation() {
    let cases: [(&str, Option<StoreError>, bool); 4] = [
        // 首次注册，或同配置的幂等重注册：契约层放行，插件就绪。
        ("registered", None, true),
        // 同类后端已在位：契约层只在配置指纹不同（或缺失）时才这样答复，必须失败。
        (
            "same kind already registered",
            Some(StoreError::AlreadyRegistered {
                backend_kind: JSONL_BACKEND_KIND.into(),
            }),
            false,
        ),
        // 被别的类别占位：必须失败。
        (
            "another kind already registered",
            Some(StoreError::AlreadyRegistered {
                backend_kind: "sqlite".into(),
            }),
            false,
        ),
        // 契约校验失败：必须失败。
        (
            "contract violation",
            Some(StoreError::ContractViolation {
                reason: "contract rejected".into(),
            }),
            false,
        ),
    ];
    for (name, answer, succeeds) in cases {
        let runtime = Runtime::new(Handle::current());
        let context = runtime.context();
        let home = tempfile::tempdir().unwrap();
        let provider = context
            .spawn(PreparedPlugin::prepare(ScriptedProvider, ScriptedApi(answer.clone())).unwrap())
            .await
            .unwrap();
        provider.ready().await.unwrap();
        let backend = context
            .spawn(PreparedPlugin::prepare(TranscriptJsonl, config(home.path())).unwrap())
            .await
            .unwrap();

        if succeeds {
            let snapshot = leave_pending(&backend).await;
            assert_eq!(snapshot.state, FiberState::Active, "{name}");
        } else {
            let answer = answer.expect("failing cases carry a scripted error");
            let Err(LifecycleError::ActivationFailed(failure)) = backend.ready().await else {
                panic!("{name}: the backend plugin must fail to activate");
            };
            let cause = failure
                .cause
                .downcast_ref::<TranscriptJsonlApplyError>()
                .unwrap_or_else(|| panic!("{name}: the activation failure must be the adapter's"));
            assert!(
                matches!(cause, TranscriptJsonlApplyError::Register(_)),
                "{name}: {cause}"
            );
            assert_eq!(
                cause.to_string(),
                format!("register store failed: {answer:?}"),
                "{name}"
            );
        }

        backend.dispose().await.unwrap();
        provider.dispose().await.unwrap();
    }
}
