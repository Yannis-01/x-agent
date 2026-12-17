use codeagent_plugin_updates_and_operations::maintenance_command::{
    CommandIntent, CommandRejection, classify,
};

#[test]
fn identities_are_checked_before_tokens() {
    let limit = "é".repeat(128);
    assert!(matches!(
        classify(&limit, "key", None),
        Ok(CommandIntent::Preview)
    ));
    for invalid in ["", "  ", "embedded\tcontrol", &format!("{limit}x")] {
        for (request_id, key) in [(invalid, "key"), ("request", invalid)] {
            assert!(matches!(
                classify(request_id, key, Some("bad")),
                Err(CommandRejection::InvalidIdentity)
            ));
        }
    }
}

#[test]
fn confirmation_requires_hex_and_hashes_the_supplied_case() {
    let token = "Ab".repeat(32);
    let Ok(CommandIntent::Confirm { digest }) = classify("request", "key", Some(&token)) else {
        panic!("expected confirmation");
    };
    assert_eq!(
        digest,
        "e7995a0386ed8896b8ce3aef0b884389df1ebd939c91b036ff165d072242f044"
    );
    for invalid in ["", &token[..63], &"g".repeat(64)] {
        assert!(matches!(
            classify("request", "key", Some(invalid)),
            Err(CommandRejection::InvalidToken)
        ));
    }
}
