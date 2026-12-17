use super::*;

#[tokio::test]
async fn summaries_jump_the_backlog_without_starving_children() {
    let (tx, mut rx) = channels(33, 1);
    tx.children
        .try_send(Span {
            name: "child".into(),
            ..Default::default()
        })
        .unwrap();
    for _ in 0..33 {
        tx.roots
            .try_send(Span {
                name: "root".into(),
                ..Default::default()
            })
            .unwrap();
    }
    drop(tx);
    for _ in 0..32 {
        assert_eq!(rx.recv().await.unwrap().name, "root");
    }
    assert_eq!(rx.recv().await.unwrap().name, "child");
    assert_eq!(rx.recv().await.unwrap().name, "root");
    assert!(rx.recv().await.is_none());
}
