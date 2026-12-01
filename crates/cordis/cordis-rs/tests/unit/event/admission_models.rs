//! Models the actual occurrence admission transition, not Tokio scheduling.
use super::*;
use loom::{
    sync::{
        Arc as ModelArc, Mutex as ModelMutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
};
#[test]
fn concurrent_once_claims_and_close_admit_at_most_one_callback() {
    loom::model(|| {
        let state = ModelArc::new(ModelMutex::new(Admission {
            phase: Phase::Active,
            ..Admission::default()
        }));
        let admitted = ModelArc::new(AtomicUsize::new(0));
        let mut workers = Vec::new();
        for _ in 0..2 {
            let state = state.clone();
            let admitted = admitted.clone();
            workers.push(thread::spawn(move || {
                if state.lock().unwrap().begin(true) {
                    admitted.fetch_add(1, Ordering::SeqCst);
                }
            }));
        }
        let closer = state.clone();
        workers.push(thread::spawn(move || {
            let mut state = closer.lock().unwrap();
            state.phase = Phase::Closed;
            assert!(!state.begin(false));
        }));
        for worker in workers {
            worker.join().unwrap();
        }
        assert!(admitted.load(Ordering::SeqCst) <= 1);
    });
}
