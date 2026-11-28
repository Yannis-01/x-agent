use tokio::sync::watch;
pub(super) struct ShutdownSignal(pub(super) watch::Receiver<bool>);
pub(super) async fn wait_for_shutdown(signal: Option<ShutdownSignal>) {
    if let Some(ShutdownSignal(mut receiver)) = signal {
        let _ = receiver.wait_for(|stopped| *stopped).await;
    } else {
        std::future::pending::<()>().await;
    }
}
