//! Public shutdown result and resource release after an artifact drain timeout.

use cordis_rs::{Plugin, PluginRunContext};
use core_bootstrap::{
    ArtifactGateway, AssemblyContext, AssemblyRequest, HostAssembly, HostMount, ShutdownError,
    ShutdownReason, assemble,
};
use core_contracts::{ApprovalCapability, ApprovalId, Budget, CallContext, TextToolCall};
use futures_util::future::BoxFuture;
use std::{
    convert::Infallible,
    future::pending,
    io,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::time::timeout;
use tool_execution_contracts::services::{
    ArtifactBackend, ArtifactFiles, EffectEvidence, ToolFuture, ToolGatewayBackend,
};

const FIXTURE_ID: &str = "test.running-core.drain-timeout";
const DEADLINE: Duration = Duration::from_secs(120);

#[derive(Clone)]
struct StalledArtifactDrain(Arc<AtomicUsize>);

impl ToolGatewayBackend for StalledArtifactDrain {
    fn invoke<'a>(
        &'a self,
        _: &'a TextToolCall,
        _: Option<&'a ApprovalId>,
        _: CallContext,
    ) -> ToolFuture<'a> {
        panic!("fixture does not execute tools")
    }

    fn invoke_for_turn<'a>(
        &'a self,
        _: &'a TextToolCall,
        _: Option<&'a ApprovalId>,
        _: CallContext,
        _: i64,
        _: Budget,
    ) -> ToolFuture<'a> {
        panic!("fixture does not execute turns")
    }

    fn approval_capability(&self, _: &TextToolCall, _: &CallContext) -> Option<ApprovalCapability> {
        None
    }
}

impl ArtifactBackend for StalledArtifactDrain {
    fn close_and_drain(&self, allowance: Duration) -> BoxFuture<'_, io::Result<()>> {
        Box::pin(async move {
            self.0.fetch_add(1, Ordering::SeqCst);
            timeout(allowance, pending::<()>()).await?;
            unreachable!("the fixture holds the drain open until its allowance expires")
        })
    }

    fn runtime_files(&self) -> Option<ArtifactFiles> {
        None
    }

    fn current_evidence(&self) -> Option<Arc<dyn EffectEvidence + Send + Sync>> {
        None
    }
}

struct DrainFixture;

impl Plugin for DrainFixture {
    type Config = StalledArtifactDrain;
    type Input = StalledArtifactDrain;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        FIXTURE_ID
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(config)
    }

    async fn apply(&self, ctx: PluginRunContext, backend: &Self::Input) -> io::Result<()> {
        ctx.provide(Arc::new(ArtifactGateway::from_backend(backend.clone())))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

impl HostMount for StalledArtifactDrain {
    fn mount<'a>(
        self: Box<Self>,
        context: &'a mut AssemblyContext<'_>,
    ) -> BoxFuture<'a, io::Result<()>> {
        Box::pin(async move {
            context
                .mount(FIXTURE_ID.into(), DrainFixture, *self)
                .await?;
            Ok(())
        })
    }
}

#[tokio::test]
async fn drain_timeout_is_shared_and_releases_port_and_instance_lock() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().canonicalize().unwrap();
    let request = |address| AssemblyRequest::new(&path, address, "fixture");
    let drains = Arc::new(AtomicUsize::new(0));
    let mut profile = core_bootstrap::LocalServiceProfile::default();
    profile.runtime.artifact_tool_enabled = false;
    let core = timeout(
        DEADLINE,
        assemble(
            request("127.0.0.1:0".parse().unwrap())
                .with_profile(profile)
                .with_assembly(
                    HostAssembly::default()
                        .with_post_assembly(StalledArtifactDrain(drains.clone())),
                ),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    let address = core.local_addr().unwrap();

    let (first, repeated, observed) = timeout(DEADLINE, async {
        tokio::join!(
            core.shutdown(ShutdownReason::Requested),
            core.shutdown(ShutdownReason::Maintenance),
            core.wait(),
        )
    })
    .await
    .unwrap();
    let expected = Err(ShutdownError::DrainTimedOut);
    assert_eq!(first, expected);
    assert_eq!(repeated, expected);
    assert_eq!(observed, expected);
    assert_eq!(drains.load(Ordering::SeqCst), 1);

    // Keep the old handle alive while reclaiming both the listener and instance lock.
    let reopened = timeout(DEADLINE, assemble(request(address)))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reopened.local_addr().unwrap(), address);
    timeout(DEADLINE, reopened.shutdown(ShutdownReason::Requested))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(timeout(DEADLINE, core.wait()).await.unwrap(), expected);
}
