use super::Attributes;
use configuration_and_feature_flags_contracts::feature_flags::FeatureAttributes;
use serde_json::{Value, json};
use std::{
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

const DEADLINE: Duration = Duration::from_secs(2);
const MODEL: &str = "model_id";

#[test]
fn reentrant_collector_replacement_discards_the_old_sample() {
    let store = Arc::new(Attributes::new(Default::default()));
    let within_collector = store.clone();
    store.register(
        "model_id",
        Arc::new(move || {
            within_collector.set("model_id", json!("current"));
            within_collector.register("model_id", Arc::new(|| Some(json!("replacement"))));
            Some(json!("stale"))
        }),
    );

    let (send, samples) = mpsc::channel();
    let collector = thread::spawn(move || {
        send.send((store.collect(), store.collect())).unwrap();
    });
    let (first, second) = samples.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(first["model_id"], "current");
    assert_eq!(second["model_id"], "replacement");
    collector.join().unwrap();
}

#[test]
fn late_sample_cannot_overwrite_a_newer_sample() {
    let store = Arc::new(Attributes::new(Default::default()));
    let (release, earlier) = block_first_sample(&store);
    let reader = store.clone();
    let later = start_worker(move || reader.collect());
    assert_eq!(later.recv_timeout(DEADLINE).unwrap()[MODEL], json!("new"));

    release.send(()).unwrap();
    assert_eq!(earlier.recv_timeout(DEADLINE).unwrap()[MODEL], json!("new"));
    assert_eq!(store.get(MODEL), Some(json!("new")));
}

#[test]
fn late_sample_cannot_undo_an_explicit_write_or_delete() {
    for new_value in [Some(json!("written")), None] {
        let store = Arc::new(Attributes::new(FeatureAttributes::from([(
            MODEL.into(),
            json!("initial"),
        )])));
        store.register("client_type", Arc::new(|| Some(json!("core"))));
        let (release, earlier) = block_first_sample(&store);
        let writer = store.clone();
        let value = new_value.clone();
        start_worker(move || match value {
            Some(value) => writer.set(MODEL, value),
            None => writer.delete(MODEL),
        })
        .recv_timeout(DEADLINE)
        .unwrap();

        release.send(()).unwrap();
        let snapshot = earlier.recv_timeout(DEADLINE).unwrap();
        assert_eq!(snapshot.get(MODEL), new_value.as_ref());
        assert_eq!(snapshot["client_type"], json!("core"));
        assert_eq!(store.get(MODEL), new_value);
        assert_eq!(store.collect()[MODEL], json!("new"));
    }
}

#[test]
fn replacing_or_unregistering_a_collector_allows_reentrant_drop() {
    for replace in [true, false] {
        let store = Arc::new(Attributes::new(Default::default()));
        store.set(MODEL, json!("current"));
        let (on_drop, dropped) = mpsc::channel();
        let read_on_drop = ReadAttributeOnDrop(Arc::downgrade(&store), on_drop);
        store.register(
            MODEL,
            Arc::new(move || {
                let _ = &read_on_drop;
                None
            }),
        );
        let worker = store.clone();
        let completed = start_worker(move || {
            if replace {
                worker.register(MODEL, Arc::new(|| None));
            } else {
                worker.unregister(MODEL);
            }
        });

        assert_eq!(
            dropped.recv_timeout(DEADLINE).unwrap(),
            Some(json!("current"))
        );
        completed.recv_timeout(DEADLINE).unwrap();
    }
}

#[test]
fn discarding_an_unregistered_in_flight_collector_allows_reentrant_drop() {
    let store = Arc::new(Attributes::new(Default::default()));
    store.set(MODEL, json!("current"));
    let (on_drop, dropped) = mpsc::channel();
    let read_on_drop = ReadAttributeOnDrop(Arc::downgrade(&store), on_drop);
    let (begin, begun) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let released = Mutex::new(released);
    store.register(
        MODEL,
        Arc::new(move || {
            let _ = &read_on_drop;
            begin.send(()).unwrap();
            released.lock().unwrap().recv_timeout(DEADLINE).unwrap();
            Some(json!("stale"))
        }),
    );
    let reader = store.clone();
    let sampled = start_worker(move || reader.collect());
    begun.recv_timeout(DEADLINE).unwrap();
    let writer = store.clone();
    start_worker(move || writer.unregister(MODEL))
        .recv_timeout(DEADLINE)
        .unwrap();

    release.send(()).unwrap();
    assert_eq!(
        dropped.recv_timeout(DEADLINE).unwrap(),
        Some(json!("current"))
    );
    assert_eq!(
        sampled.recv_timeout(DEADLINE).unwrap()[MODEL],
        json!("current")
    );
}

fn block_first_sample(
    store: &Arc<Attributes>,
) -> (mpsc::Sender<()>, mpsc::Receiver<FeatureAttributes>) {
    let first = AtomicBool::new(true);
    let (begin, begun) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let released = Mutex::new(released);
    store.register(
        MODEL,
        Arc::new(move || {
            if first.swap(false, Ordering::Relaxed) {
                begin.send(()).unwrap();
                released.lock().unwrap().recv_timeout(DEADLINE).unwrap();
                Some(json!("old"))
            } else {
                Some(json!("new"))
            }
        }),
    );
    let reader = store.clone();
    let sampled = start_worker(move || reader.collect());
    begun.recv_timeout(DEADLINE).unwrap();
    (release, sampled)
}

fn start_worker<T: Send + 'static>(
    operation: impl FnOnce() -> T + Send + 'static,
) -> mpsc::Receiver<T> {
    let (result, received) = mpsc::channel();
    thread::spawn(move || {
        let _ = result.send(operation());
    });
    received
}

struct ReadAttributeOnDrop(Weak<Attributes>, mpsc::Sender<Option<Value>>);

impl Drop for ReadAttributeOnDrop {
    fn drop(&mut self) {
        let value = self.0.upgrade().and_then(|store| store.get(MODEL));
        let _ = self.1.send(value);
    }
}
