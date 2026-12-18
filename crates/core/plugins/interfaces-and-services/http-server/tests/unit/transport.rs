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

async fn local_pair() -> (Connection, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (client, server) = tokio::join!(
        TcpStream::connect(listener.local_addr().unwrap()),
        listener.accept()
    );
    let client = client.unwrap();
    let stream = server.unwrap().0;
    socket2::SockRef::from(&stream)
        .set_send_buffer_size(8192)
        .unwrap();
    socket2::SockRef::from(&client)
        .set_recv_buffer_size(8192)
        .unwrap();
    let (tx, _rx) = oneshot::channel();
    (
        Connection {
            stream,
            _dropped: tx,
            stalled: WriteDeadline::default(),
        },
        client,
    )
}

#[tokio::test]
async fn blocked_socket_expires_without_stalling_an_independent_reader() {
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (mut slow, _unread) = local_pair().await;
    let (mut healthy, mut reader) = local_pair().await;
    let page = vec![7u8; 64 * 1024];
    // Fill the TCP window without buffering the whole stream in a test producer.
    let mut sent = 0;
    while let Ok(n) = tokio::time::timeout(Duration::from_millis(250), slow.write(&page)).await {
        let n = n.unwrap();
        assert!(n > 0);
        sent += n;
        assert!(sent < 64 * 1024 * 1024);
    }
    assert!(slow.stalled.0.is_some());
    let progress = async {
        for sequence in 0..256u64 {
            healthy.write_u64(sequence).await.unwrap();
            assert_eq!(reader.read_u64().await.unwrap(), sequence);
        }
    };
    tokio::time::timeout(Duration::from_secs(5), progress)
        .await
        .unwrap();
    // Drive the same deadline as a 30 s stall without a fixed wall-clock sleep.
    slow.stalled
        .0
        .as_mut()
        .unwrap()
        .as_mut()
        .reset(tokio::time::Instant::now());
    let err = tokio::time::timeout(Duration::from_secs(2), slow.write(&page))
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    drop(slow);
    healthy.write_u64(257).await.unwrap();
    assert_eq!(reader.read_u64().await.unwrap(), 257);
}
