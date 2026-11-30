use cordis_rs::sdk::DisposableList;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[test]
fn head_tail_exact_tokens_and_duplicate_identity_follow_cordis_order() {
    let list = DisposableList::new();
    let first = Arc::new(1);
    let same_value = Arc::new(1);
    let token = list.push(first.clone());
    list.push(Arc::new(2));
    list.unshift(Arc::new(3));
    list.unshift(Arc::new(4));
    assert_eq!(
        (&list).into_iter().map(|value| *value).collect::<Vec<_>>(),
        vec![4, 3, 1, 2]
    );
    assert!(!list.delete(&same_value));
    let duplicate = list.push(first.clone());
    assert!(list.delete(&first));
    assert!(!duplicate.dispose());
    assert!(
        !list.delete(&first),
        "an older duplicate is not the latest identity target"
    );
    assert!(token.dispose());
    assert!(!token.dispose());
    assert_eq!(list.len(), 3);
}

#[test]
fn clear_preserves_order_and_old_tokens_cannot_remove_reinserted_values() {
    let list = DisposableList::new();
    let value = Arc::new(7);
    let old = list.push(value.clone());
    list.unshift(Arc::new(8));
    assert_eq!(
        list.clear()
            .into_iter()
            .map(|value| *value)
            .collect::<Vec<_>>(),
        vec![8, 7]
    );
    assert!(list.is_empty());
    let current = list.push(value.clone());
    assert!(!old.dispose());
    assert_eq!(list.len(), 1);
    assert!(current.dispose());
}

#[test]
fn disposers_retain_the_collection_until_called_and_destructors_can_reenter() {
    struct Item {
        list: DisposableList<Item>,
        dropped: Arc<AtomicUsize>,
    }
    impl Drop for Item {
        fn drop(&mut self) {
            assert!(self.list.is_empty());
            self.dropped.fetch_add(1, Ordering::SeqCst);
        }
    }
    let dropped = Arc::new(AtomicUsize::new(0));
    let list = DisposableList::new();
    let value = Arc::new(Item {
        list: list.clone(),
        dropped: dropped.clone(),
    });
    let weak = Arc::downgrade(&value);
    let token = list.push(value);
    assert!(token.dispose());
    assert!(weak.upgrade().is_none());
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
    let values = DisposableList::new();
    let value = Arc::new(1);
    let weak = Arc::downgrade(&value);
    let token = values.push(value);
    drop(values);
    assert!(weak.upgrade().is_some());
    assert!(token.dispose());
    assert!(weak.upgrade().is_none());
    assert!(!token.dispose());
}

#[test]
fn tail_iteration_is_live_until_exhaustion_and_head_iteration_is_a_snapshot() {
    let list = DisposableList::new();
    list.push(Arc::new(1));
    let mut live = list.iter();
    assert_eq!(*live.next().unwrap(), 1);
    list.push(Arc::new(2));
    list.unshift(Arc::new(3));
    assert_eq!(*live.next().unwrap(), 2);
    assert!(live.next().is_none());
    list.push(Arc::new(4));
    assert!(live.next().is_none());
    let snapshot = list.iter();
    list.clear();
    assert_eq!(
        snapshot.map(|value| *value).collect::<Vec<_>>(),
        vec![3, 1, 2, 4]
    );
    list.push(Arc::new(5));
    let mut live = list.iter();
    list.clear();
    list.push(Arc::new(6));
    assert_eq!(*live.next().unwrap(), 6);
    assert!(live.next().is_none());
}
