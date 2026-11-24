//! 共用的期限、发布候选和实例隔离校验。

use super::*;

fn slot() -> ScopedOperatorToken {
    ScopedOperatorToken::new(
        "127.0.0.1:8765".parse().unwrap(),
        Arc::new(tempfile::tempfile().unwrap()),
    )
}

fn publish(issuer: &ScopedOperatorToken) -> HeaderMap {
    let mut headers = HeaderMap::new();
    issuer
        .renew_with(|_, secret, _| {
            headers.insert(
                header::AUTHORIZATION,
                format!("Bearer {secret}").parse().unwrap(),
            );
            // 系统存储刚发布而尚未返回时，候选凭据已经可用。
            assert!(issuer.authorizes(&headers));
            Ok(())
        })
        .unwrap();
    headers
}

#[test]
fn current_and_previous_credentials_are_instance_local_and_both_clocks_expire() {
    let issuer = slot();
    let first = publish(&issuer);
    let second = publish(&issuer);
    assert!(issuer.authorizes(&first));
    assert!(issuer.authorizes(&second));
    assert!(!slot().authorizes(&second));
    let third = publish(&issuer);
    assert!(!issuer.authorizes(&first));
    assert!(issuer.authorizes(&second));
    assert!(issuer.authorizes(&third));

    let current = issuer.tokens.lock().unwrap().current.unwrap();
    let before_monotonic = current.expires - Duration::from_secs(1);
    let before_utc = current.unix_expires - 1;
    assert!(issuer.authorizes_at(&third, before_monotonic, before_utc));
    assert!(!issuer.authorizes_at(&third, current.expires, before_utc));
    assert!(!issuer.authorizes_at(&third, before_monotonic, current.unix_expires));

    let mut repeated = third.clone();
    repeated.append(header::AUTHORIZATION, third[header::AUTHORIZATION].clone());
    assert!(!issuer.authorizes(&repeated));
}
