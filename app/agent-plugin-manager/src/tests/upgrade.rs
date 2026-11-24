use super::*;

const PLUGIN: &str = "example.tool";
const OLD: &str = "1.2.3";
const NEW: &str = "1.3.0";

fn routed_pair() -> PluginRouter {
    let mut router = PluginRouter::default();
    for version in [OLD, NEW] {
        router.register(verified_manifest(version)).unwrap();
        router.start(PLUGIN, version).unwrap();
        router.confirm_ready(PLUGIN, version).unwrap();
        router.promote(PLUGIN, version).unwrap();
    }
    router
}

#[test]
fn an_unconfirmed_candidate_cannot_receive_new_turns() {
    let mut router = PluginRouter::default();
    router.register(verified_manifest(OLD)).unwrap();
    router.register(verified_manifest(NEW)).unwrap();
    assert!(router.confirm_ready(PLUGIN, OLD).is_err());
    router.start(PLUGIN, OLD).unwrap();
    router.confirm_ready(PLUGIN, OLD).unwrap();
    router.promote(PLUGIN, OLD).unwrap();

    router.start(PLUGIN, NEW).unwrap();
    assert_eq!(router.promote(PLUGIN, NEW), Err(RouteError::InvalidState));
    assert_eq!(router.pin_turn("new-turn", &[PLUGIN]).unwrap()[PLUGIN], OLD);
    router.fail_start(PLUGIN, NEW).unwrap();
    assert_eq!(
        router.confirm_ready(PLUGIN, NEW),
        Err(RouteError::InvalidState)
    );
    router.start(PLUGIN, NEW).unwrap();
    router.confirm_ready(PLUGIN, NEW).unwrap();
    router.promote(PLUGIN, NEW).unwrap();
    assert_eq!(
        router.pin_turn("next-turn", &[PLUGIN]).unwrap()[PLUGIN],
        NEW
    );
}

#[test]
fn rollback_restores_previous_route_without_switching_pinned_turns() {
    let mut router = routed_pair();
    router.pin_turn("on-new", &[PLUGIN]).unwrap();

    assert_eq!(router.rollback(PLUGIN, OLD), Err(RouteError::StaleRoute));
    assert_eq!(router.routed_version(PLUGIN).unwrap(), NEW);
    assert_eq!(router.rollback(PLUGIN, NEW).unwrap(), OLD);
    assert_eq!(router.turn_pins("on-new").unwrap()[PLUGIN], NEW);
    assert_eq!(
        router.pin_turn("after-rollback", &[PLUGIN]).unwrap()[PLUGIN],
        OLD
    );
    assert_eq!(router.pinned_turn_count(PLUGIN, NEW).unwrap(), 1);
    assert_eq!(
        router.complete_drain(PLUGIN, NEW),
        Err(RouteError::DrainInProgress)
    );
    assert!(router.release_turn("on-new"));
    assert_eq!(router.pinned_turn_count(PLUGIN, NEW).unwrap(), 0);
    router.complete_drain(PLUGIN, NEW).unwrap();

    router.start(PLUGIN, NEW).unwrap();
    assert_eq!(router.promote(PLUGIN, NEW), Err(RouteError::InvalidState));
    router.confirm_ready(PLUGIN, NEW).unwrap();
    router.promote(PLUGIN, NEW).unwrap();
}

#[test]
fn revoked_or_stopped_previous_version_cannot_be_rolled_back() {
    let mut revoked = routed_pair();
    revoked.revoke(PLUGIN, OLD).unwrap();
    assert!(revoked.rollback(PLUGIN, NEW).is_err());
    assert_eq!(revoked.routed_version(PLUGIN).unwrap(), NEW);

    let mut stopped = routed_pair();
    stopped.complete_drain(PLUGIN, OLD).unwrap();
    assert!(stopped.rollback(PLUGIN, NEW).is_err());
    assert_eq!(stopped.routed_version(PLUGIN).unwrap(), NEW);
}

#[test]
fn a_revoked_active_version_drains_existing_pins_and_never_restarts() {
    let mut router = routed_pair();
    router.pin_turn("existing", &[PLUGIN]).unwrap();
    router.revoke(PLUGIN, NEW).unwrap();
    router.revoke(PLUGIN, NEW).unwrap();
    assert_eq!(
        router.routed_version(PLUGIN),
        Err(RouteError::NoRoutedVersion)
    );
    assert_eq!(router.turn_pins("existing").unwrap()[PLUGIN], NEW);
    assert_eq!(
        router.complete_drain(PLUGIN, NEW),
        Err(RouteError::DrainInProgress)
    );
    assert!(router.release_turn("existing"));
    router.complete_drain(PLUGIN, NEW).unwrap();
    assert_eq!(router.start(PLUGIN, NEW), Err(RouteError::InvalidState));
}

#[test]
fn successive_upgrades_keep_each_turn_pinned_to_its_original_version() {
    let mut router = routed_pair();
    let newest = "1.4.0";
    router.pin_turn("first", &[PLUGIN]).unwrap();
    router.pin_turn("second", &[PLUGIN]).unwrap();
    router.register(verified_manifest(newest)).unwrap();
    router.start(PLUGIN, newest).unwrap();
    router.confirm_ready(PLUGIN, newest).unwrap();
    router.promote(PLUGIN, newest).unwrap();
    router.pin_turn("third", &[PLUGIN]).unwrap();

    // 更早的排空版本完成停止不影响上一条仍可回滚的路由。
    router.complete_drain(PLUGIN, OLD).unwrap();
    assert_eq!(router.rollback(PLUGIN, newest).unwrap(), NEW);
    assert_eq!(router.pinned_turn_count(PLUGIN, NEW).unwrap(), 2);
    assert_eq!(router.pinned_turn_count(PLUGIN, newest).unwrap(), 1);
    assert!(router.release_turn("third"));
    router.complete_drain(PLUGIN, newest).unwrap();
    assert_eq!(router.routed_version(PLUGIN).unwrap(), NEW);
}

#[test]
fn a_delayed_outcome_cannot_change_a_restarted_candidate() {
    let mut router = PluginRouter::default();
    router.register(verified_manifest(NEW)).unwrap();
    let first = router.start_candidate(PLUGIN, NEW).unwrap();
    router.fail_candidate(&first).unwrap();
    let second = router.start_candidate(PLUGIN, NEW).unwrap();

    assert_eq!(
        router.confirm_candidate_ready(&first),
        Err(RouteError::StaleCandidateAttempt)
    );
    assert_eq!(
        router.fail_candidate(&first),
        Err(RouteError::StaleCandidateAttempt)
    );
    assert_eq!(
        router.confirm_ready(PLUGIN, NEW),
        Err(RouteError::InvalidState)
    );
    assert_eq!(
        router.fail_start(PLUGIN, NEW),
        Err(RouteError::InvalidState)
    );
    assert_eq!(router.promote(PLUGIN, NEW), Err(RouteError::InvalidState));

    router.confirm_candidate_ready(&second).unwrap();
    router.promote(PLUGIN, NEW).unwrap();
    assert_eq!(router.pin_turn("next", &[PLUGIN]).unwrap()[PLUGIN], NEW);
}

#[test]
fn candidate_handle_cannot_cross_routers_or_outlive_revocation() {
    let mut original = PluginRouter::default();
    original.register(verified_manifest(NEW)).unwrap();
    let plan = original
        .resolve_dependencies(&LoadRequest::new([PluginIdentity::new(PLUGIN, NEW)]))
        .unwrap();
    let attempt = original
        .start_candidate_from_plan(&plan, &PluginIdentity::new(PLUGIN, NEW))
        .unwrap();

    let mut other = PluginRouter::default();
    other.register(verified_manifest(NEW)).unwrap();
    let current = other.start_candidate(PLUGIN, NEW).unwrap();
    assert_eq!(
        other.confirm_candidate_ready(&attempt),
        Err(RouteError::StaleCandidateAttempt)
    );
    other.confirm_candidate_ready(&current).unwrap();

    original.revoke(PLUGIN, NEW).unwrap();
    assert_eq!(
        original.confirm_candidate_ready(&attempt),
        Err(RouteError::StaleCandidateAttempt)
    );
    assert_eq!(
        original.fail_candidate(&attempt),
        Err(RouteError::StaleCandidateAttempt)
    );
    assert_eq!(original.promote(PLUGIN, NEW), Err(RouteError::InvalidState));
}

#[test]
fn a_ready_candidate_that_loses_its_worker_cannot_be_promoted() {
    let mut router = PluginRouter::default();
    router.register(verified_manifest(OLD)).unwrap();
    let current = router.start_candidate(PLUGIN, OLD).unwrap();
    router.confirm_candidate_ready(&current).unwrap();
    router.promote(PLUGIN, OLD).unwrap();
    router.register(verified_manifest(NEW)).unwrap();
    let attempt = router.start_candidate(PLUGIN, NEW).unwrap();
    router.confirm_candidate_ready(&attempt).unwrap();

    // 就绪探测与最终切流之间仍可能失去 Worker 连接。
    router.fail_candidate(&attempt).unwrap();
    assert_eq!(router.promote(PLUGIN, NEW), Err(RouteError::InvalidState));
    assert_eq!(router.routed_version(PLUGIN).unwrap(), OLD);
    assert_eq!(
        router.fail_candidate(&current),
        Err(RouteError::StaleCandidateAttempt)
    );

    let retry = router.start_candidate(PLUGIN, NEW).unwrap();
    assert_eq!(
        router.confirm_candidate_ready(&attempt),
        Err(RouteError::StaleCandidateAttempt)
    );
    router.confirm_candidate_ready(&retry).unwrap();
    router.promote(PLUGIN, NEW).unwrap();
    assert_eq!(router.routed_version(PLUGIN).unwrap(), NEW);
}
