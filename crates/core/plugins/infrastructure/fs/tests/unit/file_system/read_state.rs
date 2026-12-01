//! Unit tests for the per-session read-before-write store.

use super::*;
use core_contracts::{
    SessionId, SubjectId,
    fs::{FsLineRange, FsMutationOwner, FsTarget, FsTargetKey, FsVersion},
};
use std::{path::PathBuf, time::SystemTime};

fn owner(session: &str) -> FsMutationOwner {
    FsMutationOwner {
        session_id: SessionId::new(session),
        subject_id: SubjectId::new("user"),
        workspace_id: None,
    }
}

fn target(name: &str) -> FsTarget {
    let path = PathBuf::from(format!("/tmp/{name}"));
    FsTarget::new(FsTargetKey::new(&path), path)
}

fn state(tag: u8) -> FsReadState {
    FsReadState {
        version: FsVersion::new(format!("v{tag}")),
        content_hash: [tag; 32],
        mtime: SystemTime::UNIX_EPOCH,
        range: None,
        read_at: SystemTime::UNIX_EPOCH,
    }
}

fn store(max_entries: usize) -> ReadStateStore {
    ReadStateStore::new(ReadStateLimits {
        max_entries,
        max_bytes: 1 << 20,
    })
}

fn is_stale(version: &FsVersion) -> bool {
    *version == stale_version()
}

/// UT for LRU eviction of the oldest entry.
/// # Brief
/// Record `max_entries + 1` targets for one session; the first target is evicted
/// and the last one is present.
#[test]
fn ut_lru_evicts_the_oldest_entry() {
    let store = store(16);
    let owner = owner("s");
    for index in 0..17 {
        let target = target(&format!("t{index}"));
        let ticket = store.begin(&owner).expect("a ticket for a live session");
        assert!(store.record(&ticket, &target, state(index as u8), 16));
    }
    assert_eq!(store.probe(&owner, &target("t0")), None);
    assert_eq!(
        store
            .probe(&owner, &target("t16"))
            .map(|state| state.content_hash[0]),
        Some(16)
    );
    assert_eq!(store.evicted(), 1);
}

/// UT for the generation check after `end_session`.
/// # Brief
/// Begin a read, end the session, then record with the ticket captured before the
/// end; nothing is recorded.
#[test]
fn ut_record_after_end_session_is_ignored() {
    let store = store(16);
    let owner = owner("s");
    let target = target("a");
    let ticket = store.begin(&owner).expect("a ticket for a live session");
    store.end_session(owner.session_id.clone());
    assert!(!store.record(&ticket, &target, state(1), 16));
    assert_eq!(store.probe(&owner, &target), None);
}

/// UT for `direct_edit` invalidation across sessions.
/// # Brief
/// Two sessions record the same target; invalidating the target clears both.
#[test]
fn ut_direct_edit_invalidates_every_session_for_the_target() {
    let store = store(16);
    let first = owner("a");
    let second = owner("b");
    let shared = target("shared");
    let other = target("other");
    for owner in [&first, &second] {
        let ticket = store.begin(owner).expect("a ticket for a live session");
        assert!(store.record(&ticket, &shared, state(1), 16));
    }
    let ticket = store.begin(&second).expect("a ticket for a live session");
    assert!(store.record(&ticket, &other, state(2), 16));

    store.invalidate_target(&shared);

    assert!(
        store
            .probe(&first, &shared)
            .is_some_and(|state| is_stale(&state.version))
    );
    assert!(
        store
            .probe(&second, &shared)
            .is_some_and(|state| is_stale(&state.version))
    );
    assert_eq!(
        store
            .probe(&second, &other)
            .map(|state| state.content_hash[0]),
        Some(2)
    );
}

/// UT for a stale record being replaced by a fresh read.
/// # Brief
/// After invalidation, a new record for the target carries the new version.
#[test]
fn ut_fresh_record_replaces_a_stale_one() {
    let store = store(16);
    let owner = owner("s");
    let target = target("a");
    let ticket = store.begin(&owner).expect("a ticket for a live session");
    assert!(store.record(&ticket, &target, state(1), 16));
    store.invalidate_target(&target);
    assert!(store.record(&ticket, &target, state(2), 16));
    assert_eq!(
        store.probe(&owner, &target).map(|state| state.version),
        Some(FsVersion::new("v2"))
    );
}

/// UT for the byte limit.
/// # Brief
/// A record larger than `max_bytes` is refused and leaves no entry.
#[test]
fn ut_record_over_the_byte_limit_is_refused() {
    let mut limits = ReadStateLimits {
        max_entries: 16,
        max_bytes: 1 << 20,
    };
    limits.max_bytes = 32;
    let store = ReadStateStore::new(limits);
    let owner = owner("s");
    let ticket = store.begin(&owner).expect("a ticket for a live session");
    assert!(!store.record(&ticket, &target("big"), state(1), 33));
    assert_eq!(store.probe(&owner, &target("big")), None);
}

/// UT for partial range records.
/// # Brief
/// A record carrying a range is returned with that range by `probe`.
#[test]
fn ut_probe_returns_the_recorded_range() {
    let store = store(16);
    let owner = owner("s");
    let target = target("a");
    let ticket = store.begin(&owner).expect("a ticket for a live session");
    let mut partial = state(3);
    partial.range = Some(FsLineRange { start: 2, end: 3 });
    assert!(store.record(&ticket, &target, partial, 16));
    assert_eq!(
        store.probe(&owner, &target).and_then(|state| state.range),
        Some(FsLineRange { start: 2, end: 3 })
    );
}
