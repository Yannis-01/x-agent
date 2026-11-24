use super::*;

#[test]
fn memory_index_ranks_and_replaces_documents() {
    let mut index = MemoryIndex::default();
    index.upsert(MemoryDocument {
        id: "a".into(),
        text: "Rust plugin runtime".into(),
        source: "event:a".into(),
    });
    index.upsert(MemoryDocument {
        id: "b".into(),
        text: "plugin policy".into(),
        source: "event:b".into(),
    });
    index.upsert(MemoryDocument {
        id: "a".into(),
        text: "Rust plugin policy".into(),
        source: "event:a2".into(),
    });
    let hits = index.search("plugin policy", 2);
    assert_eq!(hits[0].id, "a");
    assert_eq!(hits[0].score, 2);
    assert_eq!(hits[0].source, "event:a2");
}
