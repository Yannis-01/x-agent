//! `transcript-jsonl` 的 Cordis 适配入口：把 JSONL 后端注册进已发布的 `TranscriptService`，
//! 并把它的 fork 能力登记到服务的 fork 槽位。
//!
//! 与 [`super::transcript`]（`transcript` 契约插件）互为镜像：`transcript` **提供** 服务，本适配器
//! **依赖** 它。服务类型由共享契约层 `core-services` 定义，本 crate 只负责生命周期：
//! `prepare` 校验配置并生成运行输入 → `inject` 声明对 `TranscriptService` 的必需依赖 →
//! `apply` 取到服务后调用 `register_store` 注册一个 [`JsonlStore`]。
//!
//! - `TranscriptService` 未发布时本插件停在 `Pending`，不会 `apply`；提供方撤回服务后回到 `Pending`。
//! - `register_store` 按 `kind()` 去重：同类后端（`kind() == "jsonl"`）只能有一个；本插件代次
//!   退出时经 `unregister_store` 撤回自己注册的后端、撤销 fork 能力，并排空已入队写入。
//! - 后端实例用 `Arc` 共享：注册进转录层的句柄与本插件登记的 fork 能力指向同一个存储实例，
//!   写队列、加载缓存与会话登记表因此只有一份。
//!
//! # 提供方重启与配置更新
//! 本代次注册的后端由生命周期任务托管：
//! - **提供方 `restart()`**：旧代次结束先撤回注册并排空已入队写入，新代次再注册同配置后端；
//!   进程内回执表按 `config_home` 共享，因此同一 operation_id 的重放仍返回原回执。
//! - **配置更新**（例如换 `config_home`）：旧代次撤回后，新代次按新配置注册并接管；旧目录不再
//!   接收新请求。若撤回失败，`register_store` 仍会以 `AlreadyRegistered` 让新代次失败，错误可见。
//!
//! 适配器只做接线；路径布局、写队列与链逻辑都在 [`crate::codeagent::transcript_jsonl`]。

use std::sync::Arc;

use context_management_contracts::session::service::{SessionClosedEvent, SessionDeletedEvent};
use context_management_contracts::transcript::JSONL_BACKEND_KIND;
use context_management_contracts::transcript::list_facts::{
    TranscriptListFactsApi, TranscriptListFactsService,
};
use context_management_contracts::transcript::service::TranscriptService;
use context_management_contracts::transcript::transcript::{Revision, StoreError};
use context_management_contracts::{BoxFuture, SessionId};
use cordis_plugin_sdk::{
    InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, ServiceLookupError,
};

use crate::codeagent::event_envelope::unpack;
use crate::codeagent::transcript_jsonl::{JsonlStore, JsonlStoreConfig, SharedJsonlStore};

/// `transcript-jsonl` 的 Cordis 适配器：`apply` 时把一个 [`JsonlStore`] 注册进 `TranscriptService`。
///
/// 不发布任何服务；插件名恒为 `transcript-jsonl`。
pub struct TranscriptJsonl;

/// `prepare` 阶段的失败：配置不合法，插件不会进入运行代次。
#[derive(Debug, thiserror::Error)]
pub enum TranscriptJsonlPrepareError {
    /// `config_home` 为空：没有它无法推导任何转录路径。
    #[error("transcript-jsonl: config_home must not be empty")]
    EmptyConfigHome,
}

/// `apply` 阶段的失败。
#[derive(Debug, thiserror::Error)]
pub enum TranscriptJsonlApplyError {
    /// 取不到 `TranscriptService`：依赖在 `apply` 期间被撤回、类型冲突或访问上下文已结束。
    #[error("transcript service unavailable: {0}")]
    Lookup(String),
    /// `register_store` 拒绝：同类后端已以**不同配置**注册（`AlreadyRegistered`，配置更新因此不会被
    /// 静默吞掉），或契约校验失败（`ContractViolation`）。同配置的幂等重注册由契约层放行，不会到这里。
    #[error("register store failed: {0}")]
    Register(String),
    /// 生命周期清理任务无法托管时启动失败。
    #[error("lifecycle task failed: {0}")]
    Lifecycle(String),
}

impl From<ServiceLookupError> for TranscriptJsonlApplyError {
    fn from(error: ServiceLookupError) -> Self {
        Self::Lookup(error.to_string())
    }
}

impl From<StoreError> for TranscriptJsonlApplyError {
    fn from(error: StoreError) -> Self {
        // `StoreError` 没有实现 `Display`，取 `Debug` 形态（如 `AlreadyRegistered { backend_kind: "…" }`）。
        Self::Register(format!("{error:?}"))
    }
}

/// 列表扫描事实提供方：只读 JsonlStore 的头尾扫描缓存，不打开转录文件。
struct ScanFactsProvider(Arc<JsonlStore>);

impl TranscriptListFactsApi for ScanFactsProvider {
    fn max_revisions<'a>(
        &'a self,
        session_ids: &'a [SessionId],
    ) -> BoxFuture<'a, Vec<(SessionId, Revision)>> {
        let store = Arc::clone(&self.0);
        let ids = session_ids.to_vec();
        Box::pin(async move { store.cached_max_revisions(&ids).await })
    }
}

/// 由共享的 JsonlStore 构造列表扫描事实服务；测试夹具注册自定义 store 时复用同一实现。
#[doc(hidden)]
pub fn scan_facts_service(store: Arc<JsonlStore>) -> TranscriptListFactsService {
    TranscriptListFactsService {
        api: Box::new(ScanFactsProvider(store)),
    }
}

impl Plugin for TranscriptJsonl {
    type Config = JsonlStoreConfig;
    type Input = Arc<JsonlStoreConfig>;
    type PrepareError = TranscriptJsonlPrepareError;
    type ApplyError = TranscriptJsonlApplyError;

    fn name(&self) -> &str {
        "transcript-jsonl"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        if config.config_home.as_os_str().is_empty() {
            return Err(TranscriptJsonlPrepareError::EmptyConfigHome);
        }
        Ok(Arc::new(config))
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        // 必需依赖：`TranscriptService` 未发布时本插件停在 Pending，不进入 apply。
        InjectSpec::none().require::<TranscriptService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let transcript = context.service_snapshot::<TranscriptService>()?;
        let store = Arc::new(JsonlStore::new((**input).clone()));
        let engine = store.write_engine();
        let shared = SharedJsonlStore::new(Arc::clone(&store));
        transcript.api.register_store(Box::new(shared.clone()))?;
        context
            .provide(Arc::new(scan_facts_service(Arc::clone(&store))))
            .map_err(|error| TranscriptJsonlApplyError::Lifecycle(error.to_string()))?;
        let closed_store = Arc::clone(&store);
        context
            .on(
                Listener::<SessionClosedEvent>::observer(move |_, envelope| {
                    let (session_id, _) = unpack(envelope);
                    let store = Arc::clone(&closed_store);
                    async move {
                        store.forget_session(&session_id).await;
                        Ok(())
                    }
                })
                .options(ListenerOptions::global()),
            )
            .map_err(|error| TranscriptJsonlApplyError::Lifecycle(error.to_string()))?;
        let deleted_store = Arc::clone(&store);
        context
            .on(
                Listener::<SessionDeletedEvent>::observer(move |_, envelope| {
                    let (session_id, _) = unpack(envelope);
                    let store = Arc::clone(&deleted_store);
                    async move {
                        store.forget_session(&session_id).await;
                        Ok(())
                    }
                })
                .options(ListenerOptions::global()),
            )
            .map_err(|error| TranscriptJsonlApplyError::Lifecycle(error.to_string()))?;
        let registration = BackendRegistration {
            transcript,
            kind: JSONL_BACKEND_KIND,
            engine,
        };
        let cancellation = context.cancellation();
        context
            .spawn_task(async move {
                cancellation.cancelled().await;
                registration.shutdown().await;
            })
            .map_err(|error| TranscriptJsonlApplyError::Lifecycle(error.to_string()))?;
        Ok(())
    }
}

/// 插件代次结束：先撤销注册（新请求不再落到旧目录），再排空已入队的写入。
struct BackendRegistration {
    transcript: Arc<TranscriptService>,
    kind: &'static str,
    engine: crate::codeagent::transcript_jsonl::WriteEngine,
}

impl BackendRegistration {
    async fn shutdown(mut self) {
        let _ = self.transcript.api.unregister_store(self.kind);
        self.engine.flush_all().await.ok();
        // 显式清理完成，Drop 不再重复撤回。
        self.kind = "";
    }
}

impl Drop for BackendRegistration {
    fn drop(&mut self) {
        if !self.kind.is_empty() {
            let _ = self.transcript.api.unregister_store(self.kind);
        }
    }
}
