use super::*;

const SCHEMA: &[u8] = br#"{
  "$schema":"https://json-schema.org/draft/2020-12/schema",
  "type":"object","required":["counter","items"],"additionalProperties":false,
  "properties":{
    "counter":{"type":"integer"},
    "items":{"type":"array","items":{"type":"string","maxLength":3},"maxItems":2}
  }
}"#;

#[test]
fn verifies_state_against_the_signed_shape_and_not_only_the_digest() {
    let schema = VerifiedStateSchema::parse(SCHEMA).unwrap();
    assert!(schema.validate(br#"{"counter":1,"items":["abc"]}"#).is_ok());
    assert_eq!(schema.digest(), hex::encode(Sha256::digest(SCHEMA)));
    for value in [
        br#"{"counter":1.5,"items":[]}"#.as_slice(),
        br#"{"counter":1,"items":[0]}"#,
        br#"{"counter":1,"items":[],"other":true}"#,
        br#"{"items":[]}"#,
        br#"{"counter":1,"items":["long"]}"#,
        br#"{"counter":1,"items":[],"counter":2}"#,
    ] {
        assert!(schema.validate(value).is_err(), "{value:?}");
    }
}

#[test]
fn refuses_unsupported_rules_even_when_their_property_is_absent() {
    assert!(
        VerifiedStateSchema::parse(
            br#"{"type":"object","properties":{"unused":{"$ref":"other.json"}}}"#
        )
        .is_err()
    );
    assert!(VerifiedStateSchema::parse(br#"{"type":"object","type":"string"}"#).is_err());
    assert!(
        VerifiedStateSchema::parse(
            br#"{"type":"object","properties":{"x":{"type":"string","maxLength":-1}}}"#
        )
        .is_err()
    );
}
