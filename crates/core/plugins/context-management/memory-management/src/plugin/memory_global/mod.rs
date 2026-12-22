//! Cordis adapter for memory-global.

use std::{convert::Infallible, io, sync::Arc};

use configuration_and_feature_flags_contracts::services::SettingsProvider;
use context_management_contracts::{
    EventEnvelope, SessionEventEnvelope, SessionId,
    context::context_attachments::AttachmentCollectPayload,
    context::service::ContextAttachmentsService,
    context::service::context_attachments::AttachmentCollectEvent,
    memory::MemoryGlobalService,
    session::service::{SessionClosedEvent, SessionService},
};
use cordis_plugin_sdk::{InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, Service};
use fs_contracts::services::FileSystemService;
use tracing::warn;

use crate::memory_experience::is_main_query_source;
use crate::memory_global::{MemoryGlobal, MemoryGlobalConfig, settings::read_user_settings};
use crate::memory_workspace::{
    ATTACHMENT_GLOBAL_INSTRUCTIONS, InstructionAttachmentSerializer,
    settings::read_include_external,
};

/// Cordis component publishing global memory.
pub struct MemoryGlobalPlugin;

impl Plugin for MemoryGlobalPlugin {
    type Config = MemoryGlobalConfig;
    type Input = MemoryGlobalConfig;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        MemoryGlobalService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<FileSystemService>()
            .optional::<ContextAttachmentsService>()
            .optional::<SettingsProvider>()
            .optional::<SessionService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let _fs = context
            .service_snapshot::<FileSystemService>()
            .map_err(io::Error::other)?;
        let mut resolved = config.clone();
        if resolved.user_settings_enabled
            && let Ok(provider) = context.service_snapshot::<SettingsProvider>()
        {
            resolved.user_settings_enabled = read_user_settings(&provider).await;
        }
        let global = Arc::new(MemoryGlobal::new(resolved));
        let sessions = context.service_snapshot::<SessionService>().ok();
        let provider = context.service_snapshot::<SettingsProvider>().ok();
        register_global_listeners(&context, &global, sessions, provider)?;
        register_attachment_serializers(&context);
        context
            .provide(Arc::new(MemoryGlobalService::new(Box::new(
                (*global).clone(),
            ))))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

fn register_global_listeners(
    context: &PluginRunContext,
    global: &Arc<MemoryGlobal>,
    sessions: Option<Arc<SessionService>>,
    provider: Option<Arc<SettingsProvider>>,
) -> io::Result<()> {
    let collect_global = Arc::clone(global);
    context
        .on(Listener::<AttachmentCollectEvent>::mapper(
            move |_, mut payload: AttachmentCollectPayload| {
                let global = Arc::clone(&collect_global);
                let sessions = sessions.clone();
                let provider = provider.clone();
                async move {
                    if is_main_query_source(&payload.query_source.0) {
                        let approval = approval_for_session(
                            &global,
                            sessions.as_ref(),
                            provider.as_ref(),
                            &payload.session_id,
                        )
                        .await;
                        payload.attachments.extend(
                            global.collect_instruction_attachments(&payload.session_id, approval),
                        );
                    }
                    Ok(payload)
                }
            },
        )
        .options(ListenerOptions::global()))
        .map_err(io::Error::other)?;
    let closed_global = Arc::clone(global);
    context
        .on(
            Listener::<SessionClosedEvent>::observer(move |_, envelope: EventEnvelope<_>| {
                let session_id: SessionId = SessionEventEnvelope::session_id(&envelope);
                closed_global.reset_instruction_session(&session_id);
                async { Ok(()) }
            })
            .options(ListenerOptions::global()),
        )
        .map_err(io::Error::other)?;
    Ok(())
}

async fn approval_for_session(
    global: &MemoryGlobal,
    sessions: Option<&Arc<SessionService>>,
    provider: Option<&Arc<SettingsProvider>>,
    session_id: &SessionId,
) -> Option<bool> {
    let directory = sessions.and_then(|sessions| sessions.api.get_cwd(session_id).ok())?;
    let provider = provider?;
    Some(
        read_include_external(provider, &directory)
            .await
            .unwrap_or(global.config().include_external),
    )
}

fn register_attachment_serializers(context: &PluginRunContext) {
    let Ok(attachments) = context.service_snapshot::<ContextAttachmentsService>() else {
        return;
    };
    if attachments
        .api
        .register_attachment_serialize_service(
            ATTACHMENT_GLOBAL_INSTRUCTIONS,
            Box::new(InstructionAttachmentSerializer),
        )
        .is_err()
    {
        warn!(
            attachment_subtype = ATTACHMENT_GLOBAL_INSTRUCTIONS,
            "memory_instruction_serializer_register_failed"
        );
    }
}
