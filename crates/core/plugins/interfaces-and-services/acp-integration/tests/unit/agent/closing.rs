use super::*;
use core_runtime_services::acp::{AcpEventStream, AcpKernel};
use futures_util::{StreamExt, future::BoxFuture, stream};
use tokio::sync::{Notify, mpsc};

#[derive(Default)]
struct Kernel {
    ack: Notify,
    lease: Arc<()>,
}
impl AcpKernel for Kernel {
    fn call(&self, op: AcpOperation, _: Value) -> BoxFuture<'_, io::Result<Value>> {
        Box::pin(async move {
            if op == AcpOperation::SessionAbort {
                self.ack.notified().await;
            }
            Ok(if op == AcpOperation::SessionCreate {
                json!({"id":"s"})
            } else {
                Value::Null
            })
        })
    }
    fn events(&self) -> AcpEventStream<'_> {
        stream::pending().boxed()
    }
    fn claim_session(&self, _: &str) -> io::Result<Option<Box<dyn Send + Sync>>> {
        Ok(Some(Box::new(self.lease.clone())))
    }
}

#[tokio::test]
async fn close_timeout_detaches_session_and_releases_lease_only_on_confirmation() {
    async fn trial(late_ack: bool) {
        let kernel = Arc::new(Kernel::default());
        let agent = Agent::new(kernel.clone(), false, "test", mpsc::channel(4).0);
        agent
            .open("session/new", &json!({"cwd":"/project"}))
            .await
            .unwrap();
        agent.sessions.lock().unwrap().get_mut("s").unwrap().turn =
            Some(PromptState::Started(Some("current".into())));
        agent
            .request("session/close", &json!({"sessionId":"s"}))
            .await
            .unwrap();
        assert!(!agent.sessions.lock().unwrap().contains_key("s"));
        agent
            .event(
                json!({"type":"session.completed","properties":{"sessionID":"s","promptID":"old"}}),
            )
            .await;
        assert_eq!(Arc::strong_count(&kernel.lease), 2);
        if late_ack {
            kernel.ack.notify_one()
        } else {
            agent.event(json!({"type":"session.completed","properties":{"sessionID":"s","promptID":"current"}})).await;
        }
        tokio::time::timeout(Duration::from_secs(1), async {
            while Arc::strong_count(&kernel.lease) != 1 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(agent.closing.lock().unwrap().is_empty());
    }
    tokio::join!(trial(true), trial(false));
}
