//! Guards against drift between the protocol copies kept in this repository for
//! release scripts and the embedded sources that `external-wire` compiles.

use std::path::PathBuf;

#[test]
fn local_proto_copies_match_codeagent_contracts() {
    let proto_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../contracts/proto");
    for file in core_proto::PROTO_FILES {
        let local = std::fs::read_to_string(proto_root.join(file.path))
            .unwrap_or_else(|error| panic!("{}: {error}", file.path));
        assert_eq!(
            local.replace("\r\n", "\n"),
            file.source.replace("\r\n", "\n"),
            "{} drifted",
            file.path
        );
    }
}
