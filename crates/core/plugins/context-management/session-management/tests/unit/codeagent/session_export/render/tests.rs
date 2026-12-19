use super::*;

use crate::codeagent::session_export::ReferenceAvailability;

#[test]
fn header_lists_session_and_directory() {
    let header = header(&SessionId::from("s"), Path::new("/w"));
    assert_eq!(
        header,
        "# codeagent session export\nsession: s\ncwd: /w\n\n"
    );
}

#[test]
fn subagent_header_opens_a_separate_section() {
    assert_eq!(subagent_header("agent-1"), "\n# Subagent: agent-1\n\n");
}

#[test]
fn reference_line_shows_three_distinct_availability_states() {
    let reference = |availability| ExportReference {
        kind: "attachment".to_owned(),
        reference_id: "sha256:abc".to_owned(),
        display_label: "notes.md".to_owned(),
        availability,
    };
    assert_eq!(
        reference_line(&reference(ReferenceAvailability::Present)),
        "- [attachment] notes.md (sha256:abc) [present]\n"
    );
    assert_eq!(
        reference_line(&reference(ReferenceAvailability::Missing)),
        "- [attachment] notes.md (sha256:abc) [missing]\n"
    );
    // 未验证与缺失必须能读出来，不能混成同一个标注。
    assert_eq!(
        reference_line(&reference(ReferenceAvailability::Unverified)),
        "- [attachment] notes.md (sha256:abc) [unverified]\n"
    );
}
