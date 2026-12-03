use super::{input, output};
use std::{
    io::{Read, Write},
    sync::mpsc,
    time::Duration,
};

#[tokio::test]
async fn closing_a_pending_reader_closes_the_native_endpoint_before_its_future_is_repolled() {
    let (reader, mut external_writer) = output().unwrap();
    let mut bytes = [0u8; 8];
    let mut pending = Box::pin(reader.read(&mut bytes));
    std::future::poll_fn(|cx| {
        assert!(pending.as_mut().poll(cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    reader.close();
    let native_closed = external_writer.write_all(b"closed").is_err();
    // Drop even on a broken implementation, so this regression cannot retain
    // the real endpoint after reporting the failed observation.
    drop(pending);
    assert!(
        native_closed,
        "close must release the native reader without polling its pending future"
    );
}

#[tokio::test]
async fn closing_a_pending_writer_delivers_native_eof_before_its_future_is_repolled() {
    let (mut child_reader, writer) = input().unwrap();
    let bytes = vec![b'x'; 16 * 1024 * 1024];
    let mut pending = Box::pin(writer.write_all(&bytes));
    std::future::poll_fn(|cx| {
        assert!(pending.as_mut().poll(cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    writer.close();
    let (completed, result) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let mut drained = Vec::new();
        completed
            .send(child_reader.read_to_end(&mut drained))
            .unwrap();
    });
    let before_repoll = result.recv_timeout(Duration::from_secs(1));
    let closed_before_repoll = before_repoll.is_ok();
    // A live AsyncFd retained by the pending write must be dropped on the red
    // implementation before joining this real blocking reader thread.
    drop(pending);
    let drained = before_repoll.unwrap_or_else(|_| {
        result
            .recv_timeout(Duration::from_secs(2))
            .expect("dropping the pending future must release the fixture reader")
    });
    worker.join().unwrap();
    assert!(drained.is_ok());
    assert!(
        closed_before_repoll,
        "close must deliver real EOF without polling its pending write future"
    );
}

#[tokio::test]
async fn close_wakes_an_already_pending_reader_with_an_external_writer_still_open() {
    let (reader, _external_writer) = output().unwrap();
    let mut bytes = [0u8; 8];
    let pending = reader.read(&mut bytes);
    tokio::pin!(pending);
    std::future::poll_fn(|cx| {
        assert!(pending.as_mut().poll(cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    reader.close();
    assert!(
        tokio::time::timeout(Duration::from_secs(1), &mut pending)
            .await
            .expect("close must wake the live reader future")
            .is_err()
    );
}

#[tokio::test]
async fn close_wakes_an_already_pending_writer_when_the_child_does_not_read() {
    let (_child_reader, writer) = input().unwrap();
    let bytes = vec![b'x'; 16 * 1024 * 1024];
    let pending = writer.write_all(&bytes);
    tokio::pin!(pending);
    std::future::poll_fn(|cx| {
        assert!(pending.as_mut().poll(cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    writer.close();
    assert!(
        tokio::time::timeout(Duration::from_secs(1), &mut pending)
            .await
            .expect("close must wake the live writer future")
            .is_err()
    );
}

#[tokio::test]
async fn empty_reader_remains_cancellable_while_an_external_writer_is_open() {
    let (reader, mut external_writer) = output().unwrap();
    let mut bytes = [0u8; 32];
    assert!(
        tokio::time::timeout(Duration::from_millis(20), reader.read(&mut bytes))
            .await
            .is_err()
    );
    external_writer.write_all(b"tail").unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), reader.read(&mut bytes))
            .await
            .unwrap()
            .unwrap(),
        4
    );
    assert_eq!(&bytes[..4], b"tail");
    assert!(
        tokio::time::timeout(Duration::from_millis(20), reader.read(&mut bytes))
            .await
            .is_err()
    );
    reader.close();
    assert!(
        tokio::time::timeout(Duration::from_secs(1), reader.read(&mut bytes))
            .await
            .unwrap()
            .is_err()
    );
    assert!(external_writer.write_all(b"closed").is_err());
}

#[tokio::test]
async fn all_child_writers_closing_is_eof() {
    let (reader, writer) = output().unwrap();
    let second = writer.try_clone().unwrap();
    drop(writer);
    let mut bytes = [0u8; 8];
    assert!(
        tokio::time::timeout(Duration::from_millis(20), reader.read(&mut bytes))
            .await
            .is_err()
    );
    drop(second);
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), reader.read(&mut bytes))
            .await
            .unwrap()
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn closing_parent_reader_unblocks_a_full_synchronous_child_writer() {
    let (reader, mut writer) = output().unwrap();
    let (started, ready) = mpsc::channel();
    let (done, completed) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        started.send(()).unwrap();
        let result = writer.write_all(&vec![b'x'; 1024 * 1024]);
        done.send(result).unwrap();
    });
    ready.recv_timeout(Duration::from_secs(1)).unwrap();
    let was_blocked = matches!(
        completed.recv_timeout(Duration::from_millis(30)),
        Err(mpsc::RecvTimeoutError::Timeout)
    );
    reader.close();
    let result = completed
        .recv_timeout(Duration::from_secs(2))
        .expect("reader close must release blocked writer");
    worker.join().unwrap();
    assert!(
        was_blocked,
        "child writer must preserve normal blocking semantics"
    );
    assert!(result.is_err());
}

#[tokio::test]
async fn parent_stdin_pump_yields_when_full_and_closes_to_deliver_eof() {
    let (mut child_reader, writer) = input().unwrap();
    let (done, completed) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        child_reader.read_to_end(&mut bytes).unwrap();
        done.send(bytes).unwrap();
    });
    writer
        .write_all(&vec![0xA5; 2 * 1024 * 1024])
        .await
        .unwrap();
    writer.close();
    assert_eq!(
        completed.recv_timeout(Duration::from_secs(2)).unwrap(),
        vec![0xA5; 2 * 1024 * 1024]
    );
    worker.join().unwrap();
}
