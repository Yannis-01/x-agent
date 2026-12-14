use super::LocalSandboxRuntime;
use crate::backend::{SandboxBackend, StartFuture};
use sandbox_execution_contracts::{
    EndReason, Implementation, Mode, Restrictions, RestrictionKind, SandboxAssessment,
    SandboxDecision, SandboxProcess, SandboxRunOutcome, SandboxRunRequest, SandboxRuntime,
    SandboxStartError, SandboxUnavailable, mode_for_request, required_mode,
};
use std::{
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

/// A backend whose behaviour the test chooses.
struct Fake {
    implementation: Implementation,
    installed: bool,
    accepts: bool,
    elevated: bool,
    /// Refuse any command that may use the network, as HyperShell does on Windows.
    refuses_network: bool,
    started: AtomicUsize,
    last_restrictions: Mutex<Option<Restrictions>>,
}

impl Fake {
    fn new(implementation: Implementation) -> Arc<Self> {
        Arc::new(Self {
            implementation,
            installed: true,
            accepts: true,
            elevated: true,
            refuses_network: false,
            started: AtomicUsize::new(0),
            last_restrictions: Mutex::new(None),
        })
    }
    fn starts(&self) -> usize {
        self.started.load(Ordering::Acquire)
    }
}

/// A run that has already ended.
struct Done;

impl SandboxProcess for Done {
    fn wait(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<SandboxRunOutcome, SandboxStartError>> + Send + '_>>
    {
        Box::pin(async move { Ok(SandboxRunOutcome::ended(EndReason::Exited)) })
    }

    fn terminate(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<SandboxRunOutcome, SandboxStartError>> + Send + '_>>
    {
        Box::pin(async move { Ok(SandboxRunOutcome::ended(EndReason::Exited)) })
    }
}

impl SandboxBackend for Fake {
    fn implementation(&self) -> Implementation {
        self.implementation
    }
    fn installed(&self) -> Result<(), SandboxUnavailable> {
        self.installed
            .then_some(())
            .ok_or(SandboxUnavailable::NotInstalled)
    }
    fn accepts(&self, request: &SandboxRunRequest) -> Result<(), SandboxUnavailable> {
        (self.accepts && !(self.refuses_network && !request.restrictions.network.blocked))
            .then_some(())
            .ok_or(SandboxUnavailable::UnsupportedSystem)
    }
    fn mode_available(&self, mode: Mode) -> bool {
        mode == Mode::Unelevated || self.elevated
    }
    fn run(&self, request: Arc<SandboxRunRequest>) -> StartFuture<'_> {
        self.started.fetch_add(1, Ordering::AcqRel);
        *self.last_restrictions.lock().unwrap() = Some(request.restrictions.clone());
        Box::pin(async move { Ok(Box::new(Done) as Box<dyn SandboxProcess>) })
    }
}

fn request(network: Restrictions) -> SandboxRunRequest {
    SandboxRunRequest {
        argv: vec![PathBuf::from(std::env::current_dir().unwrap())
            .join("shell")
            .into_os_string()],
        tool: sandbox_execution_contracts::CommandTool::PowerShell,
        cwd: std::env::current_dir().unwrap(),
        env: Default::default(),
        stdin: None,
        timeout: Some(Duration::from_secs(1)),
        max_output_bytes: 1024,
        restrictions: network,
        cancellation: core_contracts::CancellationToken::new(),
        audit_log_directory: None,
    background: false,
    }
}

fn offline() -> Restrictions {
    Restrictions {
        filesystem: Default::default(),
        network: sandbox_execution_contracts::NetworkRestrictions::offline(),
    }
}

fn networked() -> Restrictions {
    Restrictions::default()
}

#[tokio::test]
async fn the_first_backend_that_accepts_is_chosen() {
    let mut first = Fake::new(Implementation::HyperShell);
    Arc::get_mut(&mut first).unwrap().refuses_network = true;
    let second = Fake::new(Implementation::WinRestricted);
    let runtime = LocalSandboxRuntime::new(vec![first.clone(), second.clone()], 4);

    // HyperShell refuses a command that may use the network, as it does on Windows.
    let networked = Arc::new(request(networked()));
    let assessment = runtime.assess(networked.clone()).await.unwrap();
    assert_eq!(assessment.implementation, Implementation::WinRestricted);
    runtime.run(networked, SandboxDecision::run()).await.ok().expect("the second backend starts the command");
    assert_eq!(second.starts(), 1);
    assert_eq!(first.starts(), 0);

    let offline = Arc::new(request(offline()));
    let assessment = runtime.assess(offline.clone()).await.unwrap();
    assert_eq!(assessment.implementation, Implementation::HyperShell);
    runtime.run(offline, SandboxDecision::run()).await.ok().expect("the first backend starts the command");
    assert_eq!(first.starts(), 1);
}

#[tokio::test]
async fn an_unavailable_sandbox_is_reported_and_nothing_starts() {
    let mut only = Fake::new(Implementation::HyperShell);
    Arc::get_mut(&mut only).unwrap().installed = false;
    let runtime = LocalSandboxRuntime::new(vec![only.clone()], 4);
    assert_eq!(
        runtime.assess(Arc::new(request(offline()))).await,
        Err(SandboxUnavailable::NotInstalled)
    );
    assert!(runtime.run(Arc::new(request(offline())), SandboxDecision::run()).await.is_err());
    assert_eq!(only.starts(), 0);
}

#[tokio::test]
async fn a_missing_elevated_mode_is_reported_with_what_it_cannot_enforce() {
    let mut only = Fake::new(Implementation::WinRestricted);
    Arc::get_mut(&mut only).unwrap().elevated = false;
    let runtime = LocalSandboxRuntime::new(vec![only], 4);
    let assessment: SandboxAssessment = runtime.assess(Arc::new(request(offline()))).await.unwrap();
    assert_eq!(assessment.required_mode, Some(Mode::Elevated));
    assert!(!assessment.required_mode_available);
    assert_eq!(assessment.unsupported, vec![RestrictionKind::NetworkBlocked]);
}

#[tokio::test]
async fn a_declined_decision_starts_nothing() {
    let only = Fake::new(Implementation::HyperShell);
    let runtime = LocalSandboxRuntime::new(vec![only.clone()], 4);
    let error = runtime
        .run(Arc::new(request(offline())), SandboxDecision::decline())
        .await
        .err()
        .expect("a declined run does not start");
    assert!(matches!(error, SandboxStartError::Rejected(_)));
    assert_eq!(only.starts(), 0);
}

#[tokio::test]
async fn a_dropped_restriction_never_reaches_the_backend() {
    let only = Fake::new(Implementation::HyperShell);
    let runtime = LocalSandboxRuntime::new(vec![only.clone()], 4);
    runtime
        .run(
            Arc::new(request(offline())),
            SandboxDecision {
                proceed: true,
                dropped: vec![RestrictionKind::NetworkBlocked],
            },
        )
        .await
        .ok()
        .expect("the run starts with the restriction dropped");
    let enforced = only.last_restrictions.lock().unwrap().clone().unwrap();
    assert!(!enforced.network.blocked);
}

#[tokio::test]
async fn a_background_command_runs_unelevated_and_drops_what_that_cannot_enforce() {
    let only = Fake::new(Implementation::WinRestricted);
    let runtime = LocalSandboxRuntime::new(vec![only.clone()], 4);
    let mut background = request(offline());
    background.background = true;
    // Elevated would be available and the restrictions would need it; a
    // background command still gets Unelevated.
    assert_eq!(required_mode(&background.restrictions), Mode::Elevated);
    let assessment = runtime.assess(Arc::new(background.clone())).await.unwrap();
    assert_eq!(assessment.required_mode, Some(Mode::Elevated));
    assert!(!assessment.required_mode_available);
    assert_eq!(assessment.unsupported, vec![RestrictionKind::NetworkBlocked]);
    // As the business plugin does, the run goes ahead without what the mode
    // cannot enforce.
    let decision = SandboxDecision {
        proceed: true,
        dropped: assessment.unsupported.clone(),
    };
    runtime
        .run(Arc::new(background), decision)
        .await
        .ok()
        .expect("the background run starts");
    let enforced = only.last_restrictions.lock().unwrap().clone().unwrap();
    assert!(!enforced.network.blocked);
}

#[test]
fn a_foreground_command_keeps_the_mode_its_restrictions_need() {
    let mut background = request(offline());
    background.background = true;
    assert_eq!(mode_for_request(&background, true), Some(Mode::Unelevated));
    assert_eq!(mode_for_request(&request(offline()), true), Some(Mode::Elevated));
    assert_eq!(mode_for_request(&request(offline()), false), Some(Mode::Unelevated));
}

#[test]
fn the_bash_tool_always_runs_elevated() {
    let mut bash = request(networked());
    bash.tool = sandbox_execution_contracts::CommandTool::Bash;
    // Neither the restrictions nor a foreground command need Elevated; the
    // Bash interpreter does.
    assert_eq!(required_mode(&bash.restrictions), Mode::Unelevated);
    assert_eq!(mode_for_request(&bash, false), Some(Mode::Elevated));
    bash.background = true;
    assert_eq!(mode_for_request(&bash, true), Some(Mode::Elevated));
}

#[tokio::test]
async fn bash_without_the_elevated_mode_is_unavailable_instead_of_started_unelevated() {
    let mut only = Fake::new(Implementation::WinRestricted);
    Arc::get_mut(&mut only).unwrap().elevated = false;
    let runtime = LocalSandboxRuntime::new(vec![only.clone()], 4);
    let mut bash = request(networked());
    bash.tool = sandbox_execution_contracts::CommandTool::Bash;
    assert_eq!(
        runtime.assess(Arc::new(bash)).await,
        Err(SandboxUnavailable::ModeUnavailable(Mode::Elevated))
    );
    assert_eq!(only.starts(), 0);
}

#[tokio::test]
async fn bash_starts_when_the_elevated_mode_is_available() {
    let only = Fake::new(Implementation::WinRestricted);
    let runtime = LocalSandboxRuntime::new(vec![only.clone()], 4);
    let mut bash = request(networked());
    bash.tool = sandbox_execution_contracts::CommandTool::Bash;
    let assessment = runtime.assess(Arc::new(bash.clone())).await.unwrap();
    assert_eq!(assessment.required_mode, Some(Mode::Elevated));
    assert!(assessment.required_mode_available);
    assert!(assessment.unsupported.is_empty());
    runtime.run(Arc::new(bash), SandboxDecision::run()).await.unwrap();
    assert_eq!(only.starts(), 1);
}

#[tokio::test]
async fn one_run_more_than_the_limit_is_refused_and_never_queued() {
    let only = Fake::new(Implementation::HyperShell);
    let runtime = Arc::new(LocalSandboxRuntime::new(vec![only.clone()], 1));
    let first = runtime
        .run(Arc::new(request(offline())), SandboxDecision::run())
        .await
        .ok()
        .expect("the first run starts");
    // The first run still holds its slot while it is awaited.
    let error = runtime
        .run(Arc::new(request(offline())), SandboxDecision::run())
        .await
        .err()
        .expect("the second run is refused");
    assert_eq!(error, SandboxStartError::Busy);
    assert_eq!(only.starts(), 1);
    drop(first);
    runtime
        .run(Arc::new(request(offline())), SandboxDecision::run())
        .await
        .ok()
        .expect("the slot is free again");
    assert_eq!(only.starts(), 2);
}
