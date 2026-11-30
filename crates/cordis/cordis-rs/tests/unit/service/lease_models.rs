//! Models the same admission transition used by PublicationReaders, under Loom locks.
use super::*;
use loom::{
    sync::{Arc as ModelArc, Mutex as ModelMutex},
    thread,
};
#[test]
fn close_linearizes_before_or_after_a_pin_and_never_reopens_admission() {
    loom::model(|| {
        let state = ModelArc::new(ModelMutex::new(LeaseAdmission::default()));
        let reader = state.clone();
        let acquire = thread::spawn(move || {
            let token = Arc::new(());
            let admitted = reader.lock().unwrap().admit(token.clone());
            if admitted {
                reader
                    .lock()
                    .unwrap()
                    .tokens
                    .remove(&(Arc::as_ptr(&token) as usize));
            }
        });
        let closer = state.clone();
        let close = thread::spawn(move || {
            let mut state = closer.lock().unwrap();
            state.close();
            assert!(!state.admit(Arc::new(())));
        });
        acquire.join().unwrap();
        close.join().unwrap();
        let state = state.lock().unwrap();
        assert!(state.closed);
        assert!(state.tokens.is_empty());
    });
}
