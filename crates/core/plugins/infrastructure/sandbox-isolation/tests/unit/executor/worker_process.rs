use super::*;
use tokio::time::timeout;

#[tokio::test]
async fn outbound_retirement_and_failure_both_wait_for_accepted_inbound_work() {
    for failure in [false, true] {
        let (stop, stopped) = oneshot::channel();
        let (entered, draining) = oneshot::channel();
        let (release, released) = oneshot::channel();
        let control = async move {
            stopped.await.unwrap();
            entered.send(()).unwrap();
            released.await.unwrap();
            Ok(())
        };
        let invocation = async move {
            if failure {
                Err(io::Error::other("outbound failed"))
            } else {
                Ok(())
            }
        };
        let supervised = drain_worker_channels(control, invocation, std::future::pending(), stop);
        tokio::pin!(supervised);
        tokio::select! {
            result = &mut supervised => panic!("inbound drain was cancelled: {result:?}"),
            result = timeout(Duration::from_secs(2), draining) => result.unwrap().unwrap(),
        }
        release.send(()).unwrap();
        assert_eq!(
            timeout(Duration::from_secs(2), supervised)
                .await
                .unwrap()
                .is_err(),
            failure
        );
    }
}
