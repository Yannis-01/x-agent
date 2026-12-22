use super::{SessionFile, wire_session_file};
use serde_json::json;

#[test]
fn session_file_preserves_size_and_nullable_last_read_time() {
    let file = wire_session_file(SessionFile {
        file_path: "notes.txt".into(),
        size: 9_007_199_254_740_991,
        last_read_at: 0,
    })
    .unwrap();
    assert_eq!(
        serde_json::to_value(file).unwrap(),
        json!({"filePath":"notes.txt","size":9_007_199_254_740_991_i64,"lastReadAt":null})
    );
}

#[test]
fn session_file_rejects_size_that_would_wrap_to_a_negative_number() {
    assert!(
        wire_session_file(SessionFile {
            file_path: "notes.txt".into(),
            size: u64::MAX,
            last_read_at: 0,
        })
        .is_err()
    );
}
