//! Model service event subscriptions for the network page.
//!
//! `model-request/started` and `model-request/retried` are notifications.
//! `model-request/failed` and `post/model-request` are waterfalls: the payload
//! is recorded first, the downstream decision is returned untouched and only
//! annotated onto the record.

use super::attempt::{AttemptFailed, AttemptFinished, AttemptKey};
use super::store::NetworkStore;
use cac_llm_contracts::{
    ModelRequestFailedArgs, ModelRequestFailedEvent, ModelRequestFinishedArgs,
    ModelRequestFinishedEvent, ModelRequestRetriedEvent, ModelRequestStartedEvent,
};
use cordis_plugin_sdk::{Listener, PluginRunContext};
use model_access_contracts::inference::AdapterCall;
use std::{io, sync::Arc};

/// Subscribe the inspector to the model service's request lifecycle events.
pub(super) fn mount(ctx: &PluginRunContext, store: Arc<NetworkStore>) -> io::Result<()> {
    register_started(ctx, Arc::clone(&store))?;
    register_retried(ctx, Arc::clone(&store))?;
    register_failed(ctx, Arc::clone(&store))?;
    register_finished(ctx, store)
}

fn register_started(ctx: &PluginRunContext, store: Arc<NetworkStore>) -> io::Result<()> {
    ctx.on(Listener::<ModelRequestStartedEvent>::observer_sync(
        move |_, args| {
            store.attempt_started(AttemptKey {
                model: &args.model,
                attempt: args.attempt,
                request: &args.request,
            });
            Ok(())
        },
    ))
    .map(|_| ())
    .map_err(io::Error::other)
}

fn register_retried(ctx: &PluginRunContext, store: Arc<NetworkStore>) -> io::Result<()> {
    ctx.on(Listener::<ModelRequestRetriedEvent>::observer_sync(
        move |_, args| {
            store.attempt_hook_retry(AttemptKey {
                model: &args.model,
                attempt: args.attempt,
                request: &args.request,
            });
            Ok(())
        },
    ))
    .map(|_| ())
    .map_err(io::Error::other)
}

fn register_failed(ctx: &PluginRunContext, store: Arc<NetworkStore>) -> io::Result<()> {
    ctx.on(Listener::<ModelRequestFailedEvent>::around(
        move |_, args: ModelRequestFailedArgs, next| {
            let store = Arc::clone(&store);
            Box::pin(async move {
                let id = store.attempt_failed(AttemptFailed {
                    model: &args.model,
                    purpose: args.purpose,
                    attempt: args.attempt,
                    request: &args.request,
                    session_id: session_id(args.call.as_ref()),
                    failure: &args.failure,
                });
                let output = next.run(args).await?;
                let retried = output.retry.is_some() || output.retry_call.is_some();
                store.attempt_decision(id, output.failure.as_ref(), retried);
                Ok(output)
            })
        },
    ))
    .map(|_| ())
    .map_err(io::Error::other)
}

fn register_finished(ctx: &PluginRunContext, store: Arc<NetworkStore>) -> io::Result<()> {
    ctx.on(Listener::<ModelRequestFinishedEvent>::around(
        move |_, args: ModelRequestFinishedArgs, next| {
            let store = Arc::clone(&store);
            Box::pin(async move {
                let id = store.attempt_finished(AttemptFinished {
                    model: &args.model,
                    purpose: args.purpose,
                    attempt: args.attempt,
                    request: &args.request,
                    session_id: session_id(args.call.as_ref()),
                    reply: &args.reply,
                });
                let output = next.run(args).await?;
                let retried = output.retry.is_some() || output.retry_call.is_some();
                store.attempt_decision(id, None, retried);
                Ok(output)
            })
        },
    ))
    .map(|_| ())
    .map_err(io::Error::other)
}

/// The session a structured call reports; kernel-compat attempts report none.
fn session_id(call: Option<&AdapterCall>) -> Option<&str> {
    call.and_then(|call| call.metadata.session_id.as_deref())
}
