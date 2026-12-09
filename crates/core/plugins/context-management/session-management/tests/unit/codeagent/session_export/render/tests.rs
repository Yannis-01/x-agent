use super::*;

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
fn reference_line_shows_label_id_and_availability() {
    let reference = ExportReference {
        kind: "attachment".to_owned(),
        reference_id: "sha256:abc".to_owned(),
        display_label: "notes.md".to_owned(),
        availability: ReferenceAvailability::Unverified,
    };
    assert_eq!(
        reference_line(&reference),
        "- [attachment] notes.md (sha256:abc) [unverified]\n"
    );
}
