//! 市场的白名单和黑名单。

use super::*;
use serde_json::json;

fn local(path: &str) -> MarketplaceSource {
    MarketplaceSource {
        source: "directory".to_owned(),
        path: Some(path.to_owned()),
        url: None,
        repo: None,
    }
}

#[test]
fn without_any_rule_every_source_is_allowed() {
    let policy = MarketplacePolicy::from_settings(&json!({"other": true}));

    assert!(policy.check(&local("/markets/team")).is_ok());
    assert!(policy.check(&local("relative/path")).is_ok());
    assert!(
        MarketplacePolicy::from_settings(&json!({"strictKnownMarketplaces": "x"}))
            .strict
            .is_empty()
    );
}

#[test]
fn a_blocked_source_is_rejected() {
    let policy = MarketplacePolicy::from_settings(&json!({
        "blockedMarketplaces": ["/markets/untrusted", {"pathPattern": "^/private/"}]
    }));

    assert!(policy.check(&local("/markets/untrusted")).is_err());
    assert!(policy.check(&local("/markets/untrusted/")).is_err());
    assert!(policy.check(&local("/private/team")).is_err());
    assert!(policy.check(&local("/markets/team")).is_ok());
}

#[test]
fn an_allow_list_admits_only_listed_sources() {
    let policy = MarketplacePolicy::from_settings(&json!({
        "strictKnownMarketplaces": [
            "/markets/team",
            {"source": "directory", "path": "/markets/other"},
            "/markets/wild/*"
        ]
    }));

    assert!(policy.check(&local("/markets/team")).is_ok());
    assert!(policy.check(&local("/markets/other")).is_ok());
    assert!(policy.check(&local("/markets/wild/anything")).is_ok());
    let error = policy.check(&local("/markets/elsewhere")).unwrap_err();
    assert!(error.contains("allow list"));
}

#[test]
fn rules_for_remote_sources_do_not_match_local_ones() {
    let policy = MarketplacePolicy::from_settings(&json!({
        "strictKnownMarketplaces": ["owner/repo", {"source": "git", "url": "https://example.com/x.git"}]
    }));

    assert!(policy.check(&local("/markets/team")).is_err());
    assert!(
        policy
            .check(&MarketplaceSource {
                source: "github".to_owned(),
                path: None,
                url: None,
                repo: Some("owner/repo".to_owned()),
            })
            .is_err()
    );
}

#[test]
fn wildcards_match_single_characters_and_whole_segments() {
    assert!(wildcard_matches("/m/team?/x", "/m/team1/x"));
    assert!(!wildcard_matches("/m/team?/x", "/m/team12/x"));
    assert!(wildcard_matches("/m/*/x", "/m/a/b/x"));
    assert!(wildcard_matches("/m/**", "/m/a"));
    assert!(wildcard_matches("/m/a*c", "/m/abbbc"));
    assert!(!wildcard_matches("/m/a*c", "/m/abbb"));
    assert!(!wildcard_matches("/m/a*", "/m/"));
    assert!(wildcard_matches("/m/a**b", "/m/axxbyyb"));
    assert!(wildcard_matches("*.example.com/*", "a.example.com/x"));
    assert!(wildcard_matches("/m\\a", "/m/a"));
}
