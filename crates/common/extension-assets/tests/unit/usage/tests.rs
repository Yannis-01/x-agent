use crate::usage::{
    DEBOUNCE, RESIDENT_LIMIT, Recorded, USAGE_FILE, UsageStat, config_dir, read_usage_stats,
    record_usage_in, resident_names,
};
use std::{collections::BTreeMap, fs};

const DAY: u64 = 86_400;

const NOW: u64 = 1_000 * DAY;

/// Records a use and unwraps the result: these tests always write to a
/// writable temporary directory.
fn record_in(directory: &std::path::Path, name: &str, now: u64) -> Recorded {
    record_usage_in(directory, name, now).expect("recording works on a writable directory")
}

fn used(usage_count: u64, timestamp: u64) -> UsageStat {
    UsageStat {
        usage_count,
        timestamp: Some(timestamp),
    }
}

#[test]
fn the_resident_score_follows_use_and_recency() {
    // Never used: no points at all.
    assert_eq!(UsageStat::default().resident_score(NOW), 0.0);

    // Used once just now: 0.6 x log2(2) + 0.4 x 1 = 1.0.
    assert!((used(1, NOW).resident_score(NOW) - 1.0).abs() < 1e-9);

    // A week later the recency part has halved: 0.6 + 0.2.
    assert!((used(1, NOW).resident_score(NOW + 7 * DAY) - 0.8).abs() < 1e-9);
    // Two weeks later it has halved again.
    assert!((used(1, NOW).resident_score(NOW + 14 * DAY) - 0.7).abs() < 1e-9);

    // Used three times: 0.6 x log2(4) = 1.2 from frequency alone.
    assert!((used(3, NOW).resident_score(NOW) - 1.6).abs() < 1e-9);

    // A skill used today outranks one used twice four weeks ago: recent use
    // counts for more than one extra use long ago.
    assert!(used(1, NOW).resident_score(NOW) > used(2, NOW - 28 * DAY).resident_score(NOW));
}

#[test]
fn a_use_stores_the_name_the_count_and_the_time() {
    let directory = tempfile::tempdir().unwrap();
    assert!(read_usage_stats(directory.path()).unwrap().is_empty());

    assert_eq!(
        record_in(directory.path(), "deploy", NOW),
        Recorded::Counted
    );
    let text = fs::read_to_string(directory.path().join(USAGE_FILE)).unwrap();
    assert_eq!(
        text,
        "{\"skillName\":\"deploy\",\"usageCount\":1,\"timestamp\":86400000}\n"
    );
    let stats = read_usage_stats(directory.path()).unwrap();
    assert_eq!(stats["deploy"], used(1, NOW));
}

#[test]
fn repeated_uses_within_a_minute_are_counted_once() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(USAGE_FILE);
    let record = |name: &str, now: u64| record_in(directory.path(), name, now);

    assert_eq!(record("deploy", NOW), Recorded::Counted);
    // Still inside the debounce window: not counted, and the stored time does
    // not move.
    assert_eq!(record("deploy", NOW + 1), Recorded::Ignored);
    assert_eq!(record("deploy", NOW + 59), Recorded::Ignored);
    let stats = read_usage_stats(directory.path()).unwrap();
    assert_eq!(stats["deploy"], used(1, NOW));

    // Sixty seconds after the counted use the next one counts again.
    assert_eq!(record("deploy", NOW + 60), Recorded::Counted);
    let stats = read_usage_stats(directory.path()).unwrap();
    assert_eq!(stats["deploy"], used(2, NOW + 60));

    // The debounce applies to each name separately, and a name that was never
    // used is counted at once.
    assert_eq!(record("review", NOW + 61), Recorded::Counted);
    assert_eq!(record("review", NOW + 62), Recorded::Ignored);
    assert_eq!(record("deploy", NOW + 61), Recorded::Ignored);

    // One line per name, in order of the names.
    let text = fs::read_to_string(&path).unwrap();
    assert_eq!(text.lines().count(), 2, "{text}");
    assert!(text.starts_with("{\"skillName\":\"deploy\""), "{text}");
    assert!(text.contains("\n{\"skillName\":\"review\""), "{text}");
}

#[test]
fn the_debounce_window_is_sixty_seconds() {
    assert_eq!(DEBOUNCE, std::time::Duration::from_secs(60));
}

#[test]
fn records_of_the_earlier_format_are_still_read() {
    let directory = tempfile::tempdir().unwrap();
    // Earlier every use was one line without a count.
    fs::write(
        directory.path().join(USAGE_FILE),
        concat!(
            "{\"skillName\":\"deploy\",\"timestamp\":100}\n",
            "{\"skillName\":\"deploy\",\"timestamp\":120}\n",
            "{\"skillName\":\"review\",\"usageCount\":3,\"timestamp\":110}\n",
            "not json at all\n",
            "{\"skillName\":\"no time\"}\n",
        ),
    )
    .unwrap();
    let stats = read_usage_stats(directory.path()).unwrap();
    assert_eq!(stats["deploy"], used(2, 120));
    assert_eq!(stats["review"], used(3, 110));
    // A record without a time still counts as used.
    assert_eq!(
        stats["no time"],
        UsageStat {
            usage_count: 1,
            timestamp: None
        }
    );
    assert_eq!(stats.len(), 3, "{stats:?}");

    // The next use rewrites the whole file in the current format.
    assert_eq!(
        record_in(directory.path(), "review", NOW),
        Recorded::Counted
    );
    let text = fs::read_to_string(directory.path().join(USAGE_FILE)).unwrap();
    assert_eq!(text.lines().count(), 3, "{text}");
    assert!(
        text.contains("{\"skillName\":\"review\",\"usageCount\":4,\"timestamp\":86400000}"),
        "{text}"
    );
}

#[test]
fn the_configuration_directory_can_be_moved_with_an_environment_variable() {
    let directory = tempfile::tempdir().unwrap();
    // SAFETY: this is the only test in this file that changes the variable,
    // and it is removed again before the test ends.
    unsafe {
        std::env::set_var("CODEAGENT3_CONFIG_DIR", directory.path());
    }
    assert_eq!(config_dir(), directory.path());
    // SAFETY: as above.
    unsafe {
        std::env::remove_var("CODEAGENT3_CONFIG_DIR");
    }
}

#[test]
fn the_most_used_names_stay_and_the_rest_give_way() {
    let names = |range: std::ops::Range<u32>| -> Vec<String> {
        range.map(|index| format!("s{index:02}")).collect()
    };
    let candidates = names(0..35);
    let mut stats: BTreeMap<String, UsageStat> = BTreeMap::new();
    // `s34` was used yesterday; everything else was never used.
    stats.insert("s34".to_owned(), used(1, NOW - DAY));

    let resident = resident_names(&candidates, &stats, &[], NOW, RESIDENT_LIMIT);
    assert_eq!(resident.len(), RESIDENT_LIMIT);
    // The used one is in; among the never-used ones the order of the names decides.
    assert!(resident.contains("s34"));
    assert!(resident.contains("s00"));
    assert!(!resident.contains("s33"));
    assert!(!resident.contains("s29"));

    // Forced names stay whatever their use, and names that are not candidates
    // are ignored.
    let forced = ["s33".to_owned(), "gone".to_owned()];
    let resident = resident_names(&candidates, &stats, &forced, NOW, RESIDENT_LIMIT);
    assert!(resident.contains("s33"));
    assert!(!resident.contains("gone"));
    assert_eq!(resident.len(), RESIDENT_LIMIT + 1);

    // With fewer candidates than the limit everything stays.
    let few = names(0..3);
    let resident = resident_names(&few, &stats, &[], NOW, RESIDENT_LIMIT);
    assert_eq!(resident.len(), 3);
}
