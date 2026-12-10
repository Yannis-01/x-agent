//! `PrepareStore` 的单元测试：预备作用域的状态机与失败冷却。

use super::*;

fn scope(state: ScopeState) -> PrepareScope {
    PrepareScope {
        state,
        prefix_fingerprint: PrefixFingerprint("f1".to_owned()),
        policy_fingerprint: PrefixFingerprint("p1".to_owned()),
        model: crate::support::model_ref("m1"),
        anchor: MessageId("a".to_owned()),
        anchor_index: 0,
        boundary_id: None,
        created_at: Instant::now(),
        generation: 1,
        cancellation: CancellationToken::new(),
    }
}

fn store_with(state: ScopeState) -> (PrepareStore, SessionId) {
    let mut store = PrepareStore::default();
    let session_id = SessionId::from("s");
    store.insert(session_id.clone(), scope(state));
    (store, session_id)
}

/// UT for 失败冷却：以 `Aborted` 结束的生成不进入冷却。
///
/// # Brief
/// 作用域状态为「生成中」，记录一次以 `Aborted` 结束的生成，断言冷却截止时间为空。
#[test]
fn cooldown_aborts_do_not_start_cooldown() {
    let (mut store, session_id) = store_with(ScopeState::Generating);

    store.record_generation_outcome(
        &session_id,
        1,
        Err(CompactError::Aborted),
        Duration::from_millis(60_000),
    );

    assert_eq!(store.cooldown_until(&session_id), None);
}

/// UT for 失败冷却：引擎错误结束的生成进入冷却。
///
/// # Brief
/// 作用域状态为「生成中」，记录一次以引擎错误结束的生成，断言冷却截止时间约为
/// 当前时间加 60000 毫秒。
#[test]
fn cooldown_real_failure_starts_cooldown() {
    let (mut store, session_id) = store_with(ScopeState::Generating);
    let before = Instant::now();

    store.record_generation_outcome(
        &session_id,
        1,
        Err(CompactError::Engine("boom".to_owned())),
        Duration::from_millis(60_000),
    );

    let until = store
        .cooldown_until(&session_id)
        .expect("a real failure must start the cooldown");
    let expected = before + Duration::from_millis(60_000);
    // 截止时间只可能不早于 `before + 冷却时长`；留出 5 秒容差吸收用例本身的耗时。
    assert!(
        until >= expected,
        "cooldown must not end before the cooldown duration elapses"
    );
    let drift = until.saturating_duration_since(expected);
    assert!(drift < Duration::from_secs(5), "cooldown drift {drift:?}");
}

/// UT for 失败冷却：代次不一致的结果不进入冷却。
///
/// # Brief
/// 作用域代次为 1，以代次 2 记录一次引擎错误，断言冷却截止时间为空。
#[test]
fn stale_generation_failure_does_not_start_cooldown() {
    let (mut store, session_id) = store_with(ScopeState::Generating);

    store.record_generation_outcome(
        &session_id,
        2,
        Err(CompactError::Engine("boom".to_owned())),
        Duration::from_millis(60_000),
    );

    assert_eq!(store.cooldown_until(&session_id), None);
}

/// UT for 失败冷却：没有作用域的会话不在冷却期内。
///
/// # Brief
/// 对没有登记作用域的会话调用 `in_cooldown`，断言为假。
#[test]
fn session_without_scope_is_not_cooling_down() {
    let store = PrepareStore::default();

    assert!(!store.in_cooldown(&SessionId::from("s"), Instant::now()));
}
