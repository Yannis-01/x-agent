//! Agent Runtime event subscriptions for the network page.
//!
//! The model service's own request events are subscribed alongside them; see
//! [`super::attempt_listeners`].

use super::request;
use super::store::{BlockRecord, NetworkStore, RequestSeed};
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use cordis_plugin_sdk::{Listener, PluginRunContext};
use std::{io, sync::Arc};

/// Subscribe the inspector to the Agent Runtime and model service events.
pub(crate) fn mount(ctx: &PluginRunContext, store: Arc<NetworkStore>) -> io::Result<()> {
    register_request(ctx, Arc::clone(&store))?;
    super::attempt_listeners::mount(ctx, Arc::clone(&store))?;
    register_reply_started(ctx, Arc::clone(&store))?;
    register_chunks(ctx, Arc::clone(&store))?;
    register_blocks(ctx, Arc::clone(&store))?;
    register_reply_completed(ctx, store)
}

fn register_request(ctx: &PluginRunContext, store: Arc<NetworkStore>) -> io::Result<()> {
    // Capture the final request projection after every downstream listener had
    // a chance to rewrite it; the waterfall output is returned unchanged.
    ctx.on(Listener::<ev::LoopLlmRequestPreWaterfall>::around(
        move |_, args: ev::LoopLlmRequestPreArgs, next| {
            let store = Arc::clone(&store);
            Box::pin(async move {
                let session_id = args.session_id.to_string();
                let run_id = args.run_id.to_string();
                let turn_id = args.turn_id.to_string();
                let output = next.run(args).await?;
                if !output.abort
                    && output.error.is_none()
                    && let Some(request) = &output.request
                {
                    let body = serde_json::to_vec(&request::body(request)).unwrap_or_default();
                    let (provider_id, model_id) = request
                        .model
                        .as_ref()
                        .map(|model| (model.provider_id.clone(), Some(model.model_id.clone())))
                        .unwrap_or((None, None));
                    store.begin_request(RequestSeed {
                        session_id,
                        run_id,
                        turn_id,
                        request_id: request.request_id.to_string(),
                        query_source: request.query_source.clone(),
                        provider_id,
                        model_id,
                        body,
                        truncated: false,
                    });
                }
                Ok(output)
            })
        },
    ))
    .map(|_| ())
    .map_err(io::Error::other)
}

fn register_reply_started(ctx: &PluginRunContext, store: Arc<NetworkStore>) -> io::Result<()> {
    ctx.on(Listener::<ev::LlmReplyStartedEvent>::observer_sync(
        move |_, envelope| {
            let reply = envelope.properties;
            store.reply_started(
                reply.session_id.as_str(),
                reply.run_id.as_str(),
                reply.turn_id.as_str(),
                &reply.message_id,
                &reply.provider_id,
                &reply.model_id,
                &reply.mode,
            );
            Ok(())
        },
    ))
    .map(|_| ())
    .map_err(io::Error::other)
}

fn register_chunks(ctx: &PluginRunContext, store: Arc<NetworkStore>) -> io::Result<()> {
    ctx.on(Listener::<ev::LlmChunkReceivedEvent>::observer_sync(
        move |_, envelope| {
            let chunk = envelope.properties;
            store.chunk(
                chunk.session_id.as_str(),
                chunk.run_id.as_str(),
                chunk.turn_id.as_str(),
                &chunk.message_id,
                &chunk.part_id,
                chunk_field_name(chunk.field),
                &chunk.chunk,
            );
            Ok(())
        },
    ))
    .map(|_| ())
    .map_err(io::Error::other)
}

fn register_blocks(ctx: &PluginRunContext, store: Arc<NetworkStore>) -> io::Result<()> {
    ctx.on(Listener::<ev::LlmBlockReceivedEvent>::observer_sync(
        move |_, envelope| {
            let event = envelope.properties;
            let block = block_record(&event.block);
            let mut records = store.records();
            if let Some(record) = records.iter_mut().find(|record| {
                record.session_id == event.session_id.as_str()
                    && record.run_id == event.run_id.as_str()
                    && record.turn_id == event.turn_id.as_str()
                    && record.message_id.as_deref() == Some(event.block.message_id.as_str())
            }) {
                store.block(record, block);
            }
            Ok(())
        },
    ))
    .map(|_| ())
    .map_err(io::Error::other)
}

fn register_reply_completed(ctx: &PluginRunContext, store: Arc<NetworkStore>) -> io::Result<()> {
    ctx.on(Listener::<ev::LlmReplyCompletedEvent>::observer_sync(
        move |_, envelope| {
            let reply = envelope.properties;
            let (outcome, error) = outcome_name(&reply.outcome);
            store.completed(
                reply.session_id.as_str(),
                reply.run_id.as_str(),
                reply.turn_id.as_str(),
                &reply.message_id,
                outcome,
                error,
            );
            Ok(())
        },
    ))
    .map(|_| ())
    .map_err(io::Error::other)
}

fn chunk_field_name(field: ev::LlmChunkField) -> &'static str {
    match field {
        ev::LlmChunkField::Text => "Text",
        ev::LlmChunkField::Thinking => "Thinking",
        ev::LlmChunkField::ToolInput => "ToolInput",
    }
}

fn block_record(block: &ev::LlmBlock) -> BlockRecord {
    match &block.content {
        ev::LlmBlockContent::Text { text } => BlockRecord {
            part_id: block.part_id.clone(),
            kind: "text".to_owned(),
            text: Some(text.clone()),
            signature: None,
            call_id: None,
            tool: None,
            input: None,
            started_at_ms: block.started_at_ms,
            ended_at_ms: block.ended_at_ms,
        },
        ev::LlmBlockContent::Reasoning { text, signature } => BlockRecord {
            part_id: block.part_id.clone(),
            kind: "reasoning".to_owned(),
            text: Some(text.clone()),
            signature: signature.clone(),
            call_id: None,
            tool: None,
            input: None,
            started_at_ms: block.started_at_ms,
            ended_at_ms: block.ended_at_ms,
        },
        ev::LlmBlockContent::Tool {
            call_id,
            tool,
            input,
        } => BlockRecord {
            part_id: block.part_id.clone(),
            kind: "tool".to_owned(),
            text: None,
            signature: None,
            call_id: Some(call_id.clone()),
            tool: Some(tool.clone()),
            input: Some(input.clone()),
            started_at_ms: block.started_at_ms,
            ended_at_ms: block.ended_at_ms,
        },
    }
}

fn outcome_name(outcome: &ev::LlmReplyOutcome) -> (&'static str, Option<String>) {
    match outcome {
        ev::LlmReplyOutcome::Completed => ("completed", None),
        ev::LlmReplyOutcome::Abandoned { reason } => ("abandoned", Some(reason.clone())),
        ev::LlmReplyOutcome::Failed { error } => ("failed", Some(error.clone())),
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/inspector/listeners.rs"]
mod tests;
