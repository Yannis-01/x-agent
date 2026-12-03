use super::*;
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::timeout;

/// UT for the CLI command's ownership of a mounted login endpoint.
///
/// # Brief
/// Drive both command paths through the registered backend interface. A failing login
/// and a successful offline status both release the event sender before the mount shuts down.
/// Preserve the command error when shutdown also fails.
#[tokio::test]
async fn ut_commands_close_the_mount_and_preserve_the_first_error() {
    use cordis_plugin_sdk::Runtime;
    use identity_and_credentials_contracts::platform_login::LoginStatus;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, mpsc};

    #[derive(Default)]
    struct Host(Arc<AtomicUsize>);
    struct Mount {
        closes: Arc<AtomicUsize>,
        requests: mpsc::Receiver<()>,
    }
    struct Endpoint {
        _sender: mpsc::Sender<()>,
        offline: bool,
    }

    impl LoginCommandHost for Host {
        type Mount = Mount;
        type Endpoint = Endpoint;

        async fn open(
            &self,
            _: &Context,
            options: LoginMountOptions,
        ) -> io::Result<(Endpoint, Mount)> {
            let (sender, requests) = mpsc::channel();
            Ok((
                Endpoint {
                    _sender: sender,
                    offline: options.allow_offline,
                },
                Mount {
                    closes: self.0.clone(),
                    requests,
                },
            ))
        }
    }

    impl LoginCommandMount for Mount {
        async fn close(self) -> io::Result<()> {
            assert_eq!(
                self.requests.try_recv(),
                Err(mpsc::TryRecvError::Disconnected),
                "the CLI still holds the event sender during plugin shutdown"
            );
            self.closes.fetch_add(1, Ordering::Relaxed);
            Err(io::Error::other("failed to close the fixture"))
        }
    }

    impl PlatformLoginCommandEndpoint for Endpoint {
        async fn request(&self, command: Request) -> Result<Response, LoginError> {
            match command {
                Request::Login { .. } if !self.offline => Err(LoginError::ProviderUnavailable),
                Request::Status if self.offline => Ok(Response::Status(LoginStatus {
                    session: None,
                    provider_available: false,
                })),
                _ => panic!("unexpected platform login command or mount policy"),
            }
        }
    }

    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Host::default();
    let closes = host.0.clone();
    let (_signal, interrupted) = watch::channel(false);
    let backend = PlatformLoginCommands::new(host, interrupted);
    for (id, expected) in [
        (AUTH_LOGIN, LoginError::ProviderUnavailable.to_string()),
        (AUTH_STATUS, "failed to close the fixture".into()),
    ] {
        let intent = CommandIntent {
            id: id.into(),
            ..Default::default()
        };
        let error = backend
            .execute(&runtime.context(), &intent)
            .await
            .unwrap_err();
        assert_eq!(error.0, expected);
    }
    assert_eq!(closes.load(Ordering::Relaxed), 2);
}

struct LoginEndpoint<F>(F);

impl<F, Fut> PlatformLoginCommandEndpoint for LoginEndpoint<F>
where
    F: Fn(Request) -> Fut + Send + Sync,
    Fut: Future<Output = Result<Response, LoginError>> + Send,
{
    async fn request(&self, command: Request) -> Result<Response, LoginError> {
        (self.0)(command).await
    }
}

fn prompt(code: &str) -> (PlatformLoginPrompt, oneshot::Receiver<()>) {
    let (displayed, confirmation) = oneshot::channel();
    (
        PlatformLoginPrompt {
            verification_url: "https://login.example.invalid".into(),
            user_code: Some(code.into()),
            displayed,
        },
        confirmation,
    )
}

/// UT for a prompt queued in the same poll as the final login response.
///
/// # Brief
/// Return immediately after sending the code and verify the CLI presents it before returning.
#[tokio::test]
async fn ut_renders_prompt_queued_with_the_terminal_response() {
    let endpoint = LoginEndpoint(|command| async move {
        let Request::Login { progress, .. } = command else {
            panic!("expected login");
        };
        let (prompt, _confirmation) = prompt("ready");
        progress.send(prompt).await.unwrap();
        Ok(Response::Login(PlatformLoginOutcome::Terminal(
            LoginTerminal::Denied,
        )))
    });
    let (_signal, interrupted) = watch::channel(false);
    let mut shown = None;
    let error = render_login(&endpoint, interrupted, |prompt| {
        shown.clone_from(&prompt.user_code);
        Ok(())
    })
    .await
    .unwrap_err();
    assert_eq!(shown.as_deref(), Some("ready"));
    assert_eq!(error.to_string(), "platform login denied");
}

/// UT for one login request carrying progress and the process interruption signal.
///
/// # Brief
/// Wait for display confirmation, verify duplicate notifications get none, and
/// observe the process interruption through that same login request.
#[tokio::test]
async fn ut_renders_only_the_first_prompt_and_forwards_the_interrupt() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let requests = AtomicUsize::new(0);
    let endpoint = LoginEndpoint(|command| {
        requests.fetch_add(1, Ordering::Relaxed);
        async move {
            let Request::Login {
                progress,
                mut interrupted,
            } = command
            else {
                panic!("expected login");
            };
            let (first, displayed) = prompt("first");
            progress.send(first).await.unwrap();
            displayed
                .await
                .expect("the rendered prompt was not confirmed");
            for code in ["second", "third"] {
                let (duplicate, displayed) = prompt(code);
                progress.send(duplicate).await.unwrap();
                assert!(displayed.await.is_err(), "an unseen prompt was confirmed");
            }
            interrupted.wait_for(|flag| *flag).await.unwrap();
            Ok(Response::Login(PlatformLoginOutcome::Terminal(
                LoginTerminal::Cancelled,
            )))
        }
    });
    let (signal, interrupted) = watch::channel(false);
    let mut shown = Vec::new();
    let login = render_login(&endpoint, interrupted, |prompt| {
        shown.push(prompt.user_code.as_ref().unwrap().clone());
        signal.send_replace(true);
        Ok(())
    });
    let error = timeout(Duration::from_secs(2), login)
        .await
        .expect("login did not drain progress and forward the interruption")
        .unwrap_err();
    assert_eq!(shown, ["first"]);
    assert_eq!(requests.load(Ordering::Relaxed), 1);
    assert_eq!(error.to_string(), "platform login cancelled");
}

/// UT for a failed prompt write during a pending login.
///
/// # Brief
/// Observe the display confirmation and progress channel closing after a failed
/// write. The CLI waits for the endpoint and returns the original output error.
#[tokio::test]
async fn ut_prompt_write_error_waits_for_the_endpoint_to_settle() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let settled = AtomicBool::new(false);
    let endpoint = LoginEndpoint(|command| async {
        let Request::Login { progress, .. } = command else {
            panic!("expected login");
        };
        let (prompt, displayed) = prompt("pending");
        progress.send(prompt).await.unwrap();
        assert!(displayed.await.is_err(), "a failed write was confirmed");
        progress.closed().await;
        settled.store(true, Ordering::Relaxed);
        Err(LoginError::ProviderUnavailable)
    });
    let (_signal, interrupted) = watch::channel(false);
    let login = render_login(&endpoint, interrupted, |_| {
        Err(io::ErrorKind::BrokenPipe.into())
    });
    let error = timeout(Duration::from_secs(2), login)
        .await
        .expect("the endpoint did not observe the progress receiver closing")
        .unwrap_err();
    assert!(settled.load(Ordering::Relaxed));
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
}
