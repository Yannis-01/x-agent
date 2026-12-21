//! `transcript` 的 Cordis 适配入口：把 Transcript 绑定进 `TranscriptService` 并发布到运行代次。
//!
//! 服务类型由共享契约层 `core-services` 定义，本 crate 只负责生命周期：
//! `prepare` 生成运行输入 → `inject` 声明服务依赖 → `apply` 提供服务实例；
//! 装配时启用一个后端（transcript-jsonl 或 transcript-sqlite），由该后端在 apply 阶段调用 `register_store`。
//!
//! 同时发布延迟初始化登记表 [`PendingInits`]（`codeagent.transcript.pending-init`）：它把握的是
//! [`Transcript`] 内部同一份内存 transcript 状态，`session` 在 `create_session` 时往里登记 init
//! 与首条 user 消息前的缓冲条目。

use std::convert::Infallible;
use std::sync::Arc;

use context_management_contracts::session::service::{SessionClosedEvent, SessionDeletedEvent};
use context_management_contracts::transcript::service::TranscriptService;
use cordis_plugin_sdk::{
    InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError, Service,
};

use crate::codeagent::event_envelope::unpack;
use crate::codeagent::transcript::{PendingInits, Transcript};

impl Service for PendingInits {
    const NAME: &'static str = "codeagent.transcript.pending-init";
}

impl Plugin for Transcript {
    type Config = ();
    type Input = Arc<Transcript>;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        TranscriptService::NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(Arc::new(Transcript::new()))
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        // 契约层不依赖其它业务服务；后端由装配方在 apply 时注册。
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let closed = Arc::clone(input);
        context.on(
            Listener::<SessionClosedEvent>::observer(move |_, envelope| {
                let (session_id, _) = unpack(envelope);
                let transcript = Arc::clone(&closed);
                async move {
                    transcript.forget_session(&session_id);
                    Ok(())
                }
            })
            .options(ListenerOptions::global()),
        )?;
        let deleted = Arc::clone(input);
        context.on(
            Listener::<SessionDeletedEvent>::observer(move |_, envelope| {
                let (session_id, _) = unpack(envelope);
                let transcript = Arc::clone(&deleted);
                async move {
                    transcript.forget_session(&session_id);
                    Ok(())
                }
            })
            .options(ListenerOptions::global()),
        )?;
        // 登记表先于服务发布：消费方（session）注入时两者都已就绪，且与转录侧共享同一份状态。
        context.provide(Arc::new((*input).pending_inits()))?;
        context.provide(Arc::new(TranscriptService {
            api: Box::new((**input).clone()),
        }))?;
        Ok(())
    }
}
