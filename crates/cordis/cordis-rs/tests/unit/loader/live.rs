use super::*;
use crate::wait_graph::WaitEdge;

fn controller() -> (LiveLoader, mpsc::UnboundedReceiver<Command>) {
    let (commands, receive) = mpsc::unbounded_channel();
    let shared = Arc::new(Shared {
        commands: commands.downgrade(),
        owner: Arc::new(()),
        catalog: RwLock::new(Catalog::default()),
        closing: AtomicBool::new(false),
        terminated: AtomicBool::new(false),
        revisions: Arc::new(AtomicU64::new(1)),
    });
    (
        LiveLoader {
            shared,
            commands,
            metadata: None,
        },
        receive,
    )
}

fn request(reply: Reply<LiveEntrySnapshot>) -> Command {
    Command::Refresh {
        key: "entry".into(),
        reply,
    }
}

#[tokio::test]
async fn cycle_before_enqueue_reports_rejection_and_sends_no_command() {
    let (loader, mut receive) = controller();
    let caller_identity = Arc::new(());
    let caller = WaitNode::Task(Arc::as_ptr(&caller_identity) as usize);
    let _barrier = WaitEdge::mandatory(Some(loader.shared.node()), caller);
    let result = crate::execution::in_node(caller, loader.request(request)).await;
    assert!(matches!(
        result,
        Err(LiveLoaderError::RequestRejected(
            LifecycleError::RecursiveWait
        ))
    ));
    assert!(matches!(
        receive.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn recursive_request_is_rejected_before_the_closing_check() {
    let (loader, mut receive) = controller();
    loader.shared.closing.store(true, Ordering::Release);
    let caller_identity = Arc::new(());
    let caller = WaitNode::Task(Arc::as_ptr(&caller_identity) as usize);
    let _barrier = WaitEdge::mandatory(Some(loader.shared.node()), caller);
    let result = crate::execution::in_node(caller, loader.request(request)).await;
    assert!(matches!(
        result,
        Err(LiveLoaderError::RequestRejected(
            LifecycleError::RecursiveWait
        ))
    ));
    assert!(matches!(
        receive.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn interruption_after_enqueue_reports_unknown_and_leaves_the_command_received() {
    let (loader, mut receive) = controller();
    let caller_identity = Arc::new(());
    let caller = WaitNode::Task(Arc::as_ptr(&caller_identity) as usize);
    let destination = loader.shared.node();
    let control = loader.clone();
    let task = tokio::spawn(crate::execution::in_node(caller, async move {
        control.request(request).await
    }));
    // Receiving the request proves the send completed. Keep its reply alive:
    // the result below must come from the interrupted wait, not channel loss.
    let accepted = receive.recv().await.unwrap();
    let _barrier = WaitEdge::mandatory(Some(destination), caller);
    let result = tokio::time::timeout(std::time::Duration::from_secs(4), task)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        result,
        Err(LiveLoaderError::OutcomeUnknown(
            LifecycleError::RecursiveWait
        ))
    ));
    drop(accepted);
}

#[tokio::test]
async fn lost_reply_after_enqueue_is_unknown_instead_of_a_rejected_closed_request() {
    let (loader, mut receive) = controller();
    let task = tokio::spawn(async move { loader.request(request).await });
    drop(receive.recv().await.unwrap());
    let result = tokio::time::timeout(std::time::Duration::from_secs(4), task)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        result,
        Err(LiveLoaderError::OutcomeUnknown(
            LifecycleError::DriverStopped
        ))
    ));
}

#[tokio::test]
async fn queue_closed_before_enqueue_reports_closing_without_unknown_outcome() {
    let (loader, receive) = controller();
    drop(receive);
    assert!(matches!(
        loader.request(request).await,
        Err(LiveLoaderError::Closing)
    ));
}
