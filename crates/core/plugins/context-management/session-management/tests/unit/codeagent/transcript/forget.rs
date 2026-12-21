//! `Transcript::forget_session` releases per-session selection and serialization lock slots.

use super::*;

#[test]
fn forget_session_clears_selection_and_lock_slots() {
    let transcript = Transcript::new();
    let session = SessionId::from("session");
    transcript.remember_selection(&session, 1_usize);
    transcript
        .init_lock(&session)
        .expect("init lock slot is created");
    transcript
        .import_lock(&session)
        .expect("import lock slot is created");
    assert_eq!(transcript.selected_index(&session), Some(1_usize));

    transcript.forget_session(&session);

    assert_eq!(transcript.selected_index(&session), None);
    assert!(!transcript.init_locks.lock().unwrap().contains_key(&session));
    assert!(
        !transcript
            .import_locks
            .lock()
            .unwrap()
            .contains_key(&session)
    );
}
