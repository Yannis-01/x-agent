//! `lsp.updated` 事件外层的标识与时间：格式、有序性与唯一性由发布方保证。

use super::{format_rfc3339_ms, now_event_id, now_rfc3339};
use std::collections::HashSet;

#[test]
fn event_ids_are_written_like_a_uuid_and_increase() {
    let first = now_event_id();
    let second = now_event_id();
    let lengths: Vec<usize> = first.split('-').map(str::len).collect();
    assert_eq!(lengths, [8, 4, 4, 4, 12], "{first}");
    assert_eq!(&first[14..15], "7", "{first}");
    assert!(matches!(&first[19..20], "8" | "9" | "a" | "b"), "{first}");
    assert!(second > first, "{first} {second}");
}

#[test]
fn a_hundred_ids_generated_in_a_rush_are_distinct() {
    let ids: Vec<String> = (0..100).map(|_| now_event_id()).collect();
    let unique: HashSet<&String> = ids.iter().collect();
    assert_eq!(unique.len(), 100);
}

#[test]
fn timestamps_are_rfc3339_in_utc_to_the_millisecond() {
    assert_eq!(format_rfc3339_ms(0), "1970-01-01T00:00:00.000Z");
    assert_eq!(
        format_rfc3339_ms(1_700_000_000_000),
        "2023-11-14T22:13:20.000Z"
    );
    let now = now_rfc3339();
    assert_eq!(now.len(), 24, "{now}");
    assert!(now.ends_with('Z'), "{now}");
}
