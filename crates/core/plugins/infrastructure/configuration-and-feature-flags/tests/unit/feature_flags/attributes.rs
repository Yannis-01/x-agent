use super::Attributes;
use serde_json::json;
use std::{
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};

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
