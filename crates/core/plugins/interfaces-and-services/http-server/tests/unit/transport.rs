use super::*;
use std::task::Waker;

#[tokio::test]
async fn only_a_stalled_writer_times_out_and_progress_disarms_the_timer() {
    let mut slow = WriteDeadline::default();
    let mut fast = WriteDeadline::default();
    let mut cx = Context::from_waker(Waker::noop());
    assert!(slow.poll::<usize>(&mut cx, Poll::Pending).is_pending());
    assert!(fast.poll::<usize>(&mut cx, Poll::Pending).is_pending());
    assert!(matches!(
        fast.poll(&mut cx, Poll::Ready(Ok(8))),
        Poll::Ready(Ok(8))
    ));
    assert!(fast.0.is_none());
    slow.0
        .as_mut()
        .unwrap()
        .as_mut()
        .reset(tokio::time::Instant::now());
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    assert!(
        matches!(slow.poll::<usize>(&mut cx, Poll::Pending), Poll::Ready(Err(e)) if e.kind() == io::ErrorKind::TimedOut)
    );
    assert!(fast.poll::<usize>(&mut cx, Poll::Pending).is_pending());
}
