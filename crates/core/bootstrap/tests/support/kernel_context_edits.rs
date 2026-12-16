//! Checks model requests against the durable session view after editing history.

use std::{convert::Infallible, io, sync::Arc};

use context_management_contracts::session::{
    BoundaryMessage, ConversationMessage, ConversationMessageExt, Message, MessageBlock,
    MessageHead, MessageHeadExt, MessageId, MessageRange, service::SessionService,
};
use cordis_rs::{InjectSpec, Plugin, PluginRunContext};
use core_contracts::{PluginId, SessionId};
use model_access_contracts::inference::{ContentBlock, MessageContent};
use tokio::sync::mpsc;

use super::{
    DEADLINE, create_session, open_with_retry, prompt, readiness, serve_observed, stop, text_round,
    timeout, wait_idle,
};

struct SessionProbe;

impl Plugin for SessionProbe {
    type Config = mpsc::UnboundedSender<PluginRunContext>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.kernel-context-edits"
    }

    fn prepare(&self, sender: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(sender)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().require::<SessionService>()
    }

    async fn apply(&self, ctx: PluginRunContext, sender: &Self::Input) -> io::Result<()> {
        sender
            .send(ctx)
            .map_err(|_| io::Error::other("session probe receiver closed"))
    }
}

fn head(id: &str) -> MessageHead {
    MessageHead {
        id: MessageId(id.into()),
        ..MessageHead::new()
    }
}

fn text_message(id: &str, text: &str) -> Message {
    Message::User(ConversationMessage {
        head: head(id),
        ..ConversationMessage::new(vec![MessageBlock::Text { text: text.into() }])
    })
}

#[tokio::test]
async fn sdv_e2e_model_history_after_compact_and_rewind() {
    const SESSION: &str = "00000000-0000-4000-8000-000000000428";
    const KEEP: &str = "history-edits: keep";
    const BEFORE_COMPACT: &str = "history-edits: replace with summary";
    const SUMMARY: &str = "history-edits: compact summary";
    const BEFORE_REWIND: &str = "history-edits: remove anchor";
    const AFTER_REWIND: &str = "history-edits: remove suffix";
    const NEXT: &str = "history-edits: new input";

    let directory = tempfile::tempdir().unwrap();
    let mut service = open_with_retry(directory.path()).await;
    let (probe_tx, mut probe_rx) = mpsc::unbounded_channel();
    service
        .mount_plugin(
            PluginId::from("test.kernel-context-edits"),
            SessionProbe,
            probe_tx,
        )
        .await
        .expect("mount session probe");

    let (request_tx, mut request_rx) = mpsc::unbounded_channel();
    let observer = Arc::new(
        move |call: &core_contracts::structured_model::AdapterCall| {
            let mut history = Vec::new();
            for message in &call.messages {
                let mut record = |text: &str| {
                    if text.starts_with("history-edits: ") {
                        history.push(text.to_owned());
                    }
                };
                match &message.content {
                    MessageContent::Text(text) => record(text),
                    MessageContent::Blocks(blocks) => {
                        for block in blocks {
                            if let ContentBlock::Text { text, .. } = block {
                                record(text);
                            }
                        }
                    }
                }
            }
            request_tx.send(history).expect("model observer connected");
        },
    );
    let server = serve_observed(service, vec![text_round("ok")], Vec::new(), Some(observer)).await;
    readiness(server.address).await;
    create_session(server.address, SESSION, directory.path(), "default").await;

    let ctx = timeout(DEADLINE, probe_rx.recv())
        .await
        .expect("session probe timeout")
        .expect("session probe context");
    ctx.get::<SessionService>()
        .expect("session service")
        .call_async(|sessions, _| async move {
            let id = SessionId::new(SESSION);
            for (message_id, text) in [
                ("keep", KEEP),
                ("compact-source", BEFORE_COMPACT),
                ("rewind-anchor", BEFORE_REWIND),
                ("rewind-suffix", AFTER_REWIND),
            ] {
                sessions
                    .api
                    .append_message(&id, text_message(message_id, text), None)
                    .await
                    .expect("seed session history");
            }
            sessions
                .api
                .replace_message(
                    &id,
                    MessageRange {
                        start: MessageId("compact-source".into()),
                        end: MessageId("compact-source".into()),
                    },
                    vec![
                        Message::CompactBoundary(BoundaryMessage {
                            head: head("compact"),
                        }),
                        text_message("summary", SUMMARY),
                    ],
                    None,
                )
                .await
                .expect("compact the selected range");
            sessions
                .api
                .rewind_message(&id, MessageId("rewind-anchor".into()), None)
                .await
                .expect("rewind the anchor and suffix");
        })
        .await
        .expect("edit durable session history");

    let (status, body) = prompt(server.address, SESSION, NEXT).await;
    assert_eq!(status, 202, "{body}");
    let history = timeout(DEADLINE, request_rx.recv())
        .await
        .expect("model request timeout")
        .expect("model request observed");
    assert_eq!(history, [KEEP, SUMMARY, NEXT]);
    wait_idle(server.address, SESSION).await;
    assert_eq!(server.sends.load(std::sync::atomic::Ordering::SeqCst), 1);
    stop(server).await;
}
