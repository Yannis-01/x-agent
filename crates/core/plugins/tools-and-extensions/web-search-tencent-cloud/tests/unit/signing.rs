//! Signing against the fixed, secret-independent vectors of Tencent Cloud's
//! API 3.0 signing documentation, plus the checks the vectors do not cover.

use crate::signing::{self, SigningTarget, YUANBAO_SEARCH};

/// The `DescribeInstances` example of the API 3.0 signing documentation.
const CVM: SigningTarget<'static> = SigningTarget {
    host: "cvm.tencentcloudapi.com",
    service: "cvm",
    action: "DescribeInstances",
    version: "2017-03-12",
};
/// The documentation's body, whose Chinese value takes the escaped form that
/// is sent on the wire and therefore takes part in the signature.
const CVM_BODY: &str =
    r#"{"Limit": 1, "Filters": [{"Values": ["\u672a\u547d\u540d"], "Name": "instance-name"}]}"#;
const CVM_TIMESTAMP: u64 = 1_551_113_065;

#[test]
fn the_utc_date_ignores_the_local_time_zone() {
    // 1551113065 is 2019-02-25T18:44:25Z; in UTC+8 it is already 2019-02-26.
    assert_eq!(signing::utc_date(CVM_TIMESTAMP), "2019-02-25");
}

#[test]
fn the_canonical_request_matches_the_official_hash() {
    let canonical = signing::canonical_request(CVM, CVM_BODY.as_bytes());
    assert_eq!(
        sha256(&canonical),
        "7019a55be8395899b900fb5564e4200d984910f34794a27cb3fb7d10ff6a1e84"
    );
    assert!(
        canonical.contains("x-tc-action:describeinstances\n"),
        "the signed action header must be lower case"
    );
    assert!(
        !canonical.contains("x-tc-action:DescribeInstances"),
        "the signed action header must not keep its original case"
    );
}

#[test]
fn the_string_to_sign_matches_the_official_example() {
    assert_eq!(
        signing::string_to_sign(CVM, CVM_BODY.as_bytes(), CVM_TIMESTAMP),
        "TC3-HMAC-SHA256\n1551113065\n2019-02-25/cvm/tc3_request\n\
         7019a55be8395899b900fb5564e4200d984910f34794a27cb3fb7d10ff6a1e84"
    );
}

#[test]
fn the_derived_signature_depends_on_every_signed_component() {
    let body = br#"{"Query":"rust","Cnt":10}"#;
    let base = signing::sign_for_target("id", "key", YUANBAO_SEARCH, body, CVM_TIMESTAMP);
    let signature = |request: &signing::SignedRequest| {
        request
            .headers
            .iter()
            .find(|(name, _)| name == "Authorization")
            .map(|(_, value)| value.clone())
            .expect("an Authorization header")
    };
    let base_signature = signature(&base);
    assert_ne!(
        base_signature,
        signature(&signing::sign_for_target(
            "id",
            "other-key",
            YUANBAO_SEARCH,
            body,
            CVM_TIMESTAMP
        )),
        "the secret key must take part in the signature"
    );
    assert_ne!(
        base_signature,
        signature(&signing::sign_for_target(
            "id",
            "key",
            YUANBAO_SEARCH,
            br#"{"Query":"other","Cnt":10}"#,
            CVM_TIMESTAMP
        )),
        "the body must take part in the signature"
    );
    assert_ne!(
        base_signature,
        signature(&signing::sign_for_target(
            "id",
            "key",
            YUANBAO_SEARCH,
            body,
            CVM_TIMESTAMP + 60
        )),
        "the timestamp must take part in the signature"
    );
    assert!(base_signature.contains("Credential=id/2019-02-25/wsa/tc3_request"));
    assert!(base_signature.contains("SignedHeaders=content-type;host;x-tc-action"));
}

#[test]
fn the_sent_headers_keep_the_action_spelling() {
    let signed = signing::sign_request("id", "key", br#"{"Query":"rust","Cnt":10}"#, CVM_TIMESTAMP);
    assert_eq!(signed.url, "https://wsa.tencentcloudapi.com/");
    assert_eq!(signed.body, br#"{"Query":"rust","Cnt":10}"#);
    let header = |name: &str| {
        signed
            .headers
            .iter()
            .find(|(candidate, _)| candidate.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    };
    assert_eq!(header("X-TC-Action"), Some("SearchPro"));
    assert_eq!(header("X-TC-Version"), Some("2025-05-08"));
    assert_eq!(header("X-TC-Timestamp"), Some("1551113065"));
    assert_eq!(header("Content-Type"), Some(signing::CONTENT_TYPE));
    assert_eq!(header("Host"), Some("wsa.tencentcloudapi.com"));
}

fn sha256(text: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(text.as_bytes()))
}
