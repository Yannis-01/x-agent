//! A retained internal snapshot/control receipt must not retain a withdrawn
//! callback and its real producer. Only an actual evaluation upgrades its weak
//! entry; this test uses an actual SDK generation rather than forged liveness.
use super::*;
use crate::runtime_unit_support::{echo, name, options, test_recorder, tool};
use cordis_plugin_sdk::*;
use std::convert::Infallible;
use tool_execution_contracts::{ToolAuthority, ToolGuardDecision};

type Sink = Arc<Mutex<Option<(GenerationCancellation, FiberHandle)>>>;
struct Producer;
impl Plugin for Producer {
    type Config = Sink;
    type Input = Sink;
    type PrepareError = Infallible;
    type ApplyError = Infallible;
    fn name(&self) -> &str {
        "test.guard.weak-snapshot"
    }
    fn prepare(&self, c: Sink) -> Result<Sink, Infallible> {
        Ok(c)
    }
    fn inject(&self, _: &Sink) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, c: PluginRunContext, sink: &Sink) -> Result<(), Infallible> {
        *sink.lock().unwrap() = Some((c.cancellation(), c.context().fiber().unwrap()));
        Ok(())
    }
}

#[tokio::test]
async fn old_weak_snapshots_and_receipts_do_not_keep_withdrawn_domain_captures_alive() {
    for mode in 0..3 {
        let sdk = Runtime::new(tokio::runtime::Handle::current());
        let sink = Arc::new(Mutex::new(None));
        let owner = sdk.context().plugin(Producer, sink.clone()).await.unwrap();
        let (cancel, producer) = sink.lock().unwrap().take().unwrap();
        let authority = ToolAuthority::new();
        let n = |v| std::num::NonZeroUsize::new(v).unwrap();
        let registry =
            LocalToolRegistry::new(authority.verifier(), n(4), n(4), n(65536), test_recorder());
        let target = registry
            .register(&authority.root_scope(), tool("target", echo()), options())
            .unwrap();
        let resource = Arc::new(());
        let witness = Arc::downgrade(&resource);
        let guard = registry
            .register_guard(
                ToolGuardBinding::new(
                    target.clone(),
                    Arc::new(move |_| {
                        let _ = &resource;
                        Box::pin(async { Ok(ToolGuardDecision::Allow) })
                    }),
                    cancel,
                    producer,
                ),
                1,
            )
            .unwrap();
        let snapshot = registry.guards_snapshot(&target).unwrap();
        assert!(snapshot.entries[0].upgrade().unwrap().is_ready());
        match mode {
            0 => {
                registry.unregister_guard(&guard).unwrap();
            }
            1 => {
                registry.unregister(&target).unwrap();
            }
            _ => {
                registry.retire().unwrap();
            }
        }
        assert!(
            witness.upgrade().is_none(),
            "old snapshot is not a callback/producer owner"
        );
        assert!(snapshot.entries[0].upgrade().is_none());
        assert_eq!(guard.target().name(), &name("target"));
        assert!(owner.dispose().await.unwrap().cleanup_failures.is_empty());
        registry.retire().unwrap();
    }
}
