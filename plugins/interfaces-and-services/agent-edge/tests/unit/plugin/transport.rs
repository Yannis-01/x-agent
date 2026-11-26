use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::test]
async fn cancellation_is_terminal_across_read_write_flush_and_shutdown() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (client, peer) = tokio::join!(TcpStream::connect(address), listener.accept());
    let _peer = peer.unwrap();
    let activity = DetachedWrites::default();
    let mut io = RetiringIo {
        stream: client.unwrap(),
        cancelled: Box::pin(async {}),
        terminated: false,
        lease: Arc::new(Mutex::new(activity.admit())),
        _closed: None,
    };
    assert_eq!(
        io.read_u8().await.unwrap_err().kind(),
        io::ErrorKind::ConnectionAborted
    );
    assert_eq!(
        io.write_u8(0).await.unwrap_err().kind(),
        io::ErrorKind::ConnectionAborted
    );
    assert_eq!(
        io.flush().await.unwrap_err().kind(),
        io::ErrorKind::ConnectionAborted
    );
    assert_eq!(
        io.shutdown().await.unwrap_err().kind(),
        io::ErrorKind::ConnectionAborted
    );
}
