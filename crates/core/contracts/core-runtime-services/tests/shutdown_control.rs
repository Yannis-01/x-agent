use core_runtime_services::shutdown::{ShutdownError, ShutdownReason, shutdown_channel};
use std::{
    future::Future,
    task::{Context, Poll},
};

#[test]
fn dropped_waiter_preserves_first_request_and_shared_completion() {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(async {
            let (control, mut driver) = shutdown_channel();
            let mut first = Box::pin(control.shutdown(ShutdownReason::Maintenance));
            assert_eq!(
                first
                    .as_mut()
                    .poll(&mut Context::from_waker(std::task::Waker::noop())),
                Poll::Pending
            );
            drop(first);
            let mut second = Box::pin(control.shutdown(ShutdownReason::Requested));
            assert_eq!(
                second
                    .as_mut()
                    .poll(&mut Context::from_waker(std::task::Waker::noop())),
                Poll::Pending
            );
            assert_eq!(driver.requested().await, Some(ShutdownReason::Maintenance));
            driver.finish(Err(ShutdownError::DrainTimedOut));
            assert_eq!(second.await, Err(ShutdownError::DrainTimedOut));
            assert_eq!(
                control.shutdown(ShutdownReason::Requested).await,
                Err(ShutdownError::DrainTimedOut)
            );
        });
}

#[test]
fn driver_exit_and_caller_exit_are_observable() {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(async {
            let (control, driver) = shutdown_channel();
            drop(driver);
            assert_eq!(control.outcome().await, Err(ShutdownError::DriverExited));
            let (control, mut driver) = shutdown_channel();
            drop(control);
            assert_eq!(driver.requested().await, None);
        });
}
