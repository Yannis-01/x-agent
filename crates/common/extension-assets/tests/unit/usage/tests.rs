use crate::usage::{
    DEBOUNCE, RESIDENT_LIMIT, Recorded, STATE_FILE, USAGE_KEY, UsageStat, read_usage_stats,
    record_usage_in, resident_names, state_file,
};
use std::{collections::BTreeMap, fs, path::Path};

const DAY: u64 = 86_400;

const NOW: u64 = 1_000 * DAY;

/// Records a use and unwraps the result: these tests always use a writable
/// temporary directory.
fn record_in(file: &Path, name: &str, now: u64) -> Recorded {
    record_usage_in(file, name, now).expect("recording works on a writable file")
}

fn used(usage_count: u64, timestamp: u64) -> UsageStat {
    UsageStat {
        usage_count,
        timestamp: Some(timestamp),
    }
}

/// A fresh global state file with the fields of other features in it, as a real
/// one would have.
fn state_file_with_other_fields(directory: &Path) -> std::path::PathBuf {
    let file = directory.join(STATE_FILE);
    fs::write(
        &file,
        "{\n  \"numStartups\": 12,\n  \"hasCompletedOnboarding\": true\n}",
    )
    .unwrap();
    file
}

fn other_fields(file: &Path) -> serde_json::Value {
    let value: serde_json::Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    value
        .as_object()
        .unwrap()
        .iter()
        .filter(|(key, _)| key.as_str() != USAGE_KEY)
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

#[test]
fn the_resident_score_follows_use_and_recency() {
    // Never used: no points at all.
    assert_eq!(UsageStat::default().resident_score(NOW), 0.0_f64);

    // Used once just now: 0.6 x log2(2) + 0.4 x 1 = 1.0.
    assert!((used(1, NOW).resident_score(NOW) - 1.0).abs() < 1e-9_f64);

    // A week later the recency part has halved: 0.6 + 0.2.
    assert!((used(1, NOW).resident_score(NOW + 7 * DAY) - 0.8).abs() < 1e-9_f64);
    // Two weeks later it has halved again.
    assert!((used(1, NOW).resident_score(NOW + 14 * DAY) - 0.7).abs() < 1e-9_f64);

    // Used three times: 0.6 x log2(4) = 1.2 from frequency alone.
    assert!((used(3, NOW).resident_score(NOW) - 1.6).abs() < 1e-9_f64);

    // A skill used today outranks one used twice four weeks ago: recent use
    // counts for more than one extra use long ago.
    assert!(used(1, NOW).resident_score(NOW) > used(2, NOW - 28 * DAY).resident_score(NOW));
}

#[test]
fn a_use_stores_the_count_and_the_time_under_the_skill_name() {
    let directory = tempfile::tempdir().unwrap();
    let file = state_file_with_other_fields(directory.path());
    assert!(read_usage_stats(&file).unwrap().is_empty());

    assert_eq!(record_in(&file, "deploy", NOW), Recorded::Counted);
    let text = fs::read_to_string(&file).unwrap();
    let stored: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        stored[USAGE_KEY]["deploy"],
        serde_json::json!({ "usageCount": 1_u64, "lastUseAt": NOW })
    );
    assert_eq!(stored[USAGE_KEY]["deploy"].as_object().unwrap().len(), 2);
    // The fields of other features are still there, with their values.
    assert_eq!(other_fields(&file)["numStartups"], 12_i32);
    assert_eq!(other_fields(&file)["hasCompletedOnboarding"], true);
    // The file stays readable: indented, one entry per line.
    assert!(
        text.starts_with("{\n  \"") && text.ends_with("}\n"),
        "{text}"
    );
    assert_eq!(read_usage_stats(&file).unwrap()["deploy"], used(1, NOW));
}

#[test]
fn a_record_stored_under_the_earlier_field_name_is_still_read() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join(STATE_FILE);
    std::fs::write(
        &file,
        format!("{{\"{USAGE_KEY}\":{{\"deploy\":{{\"usageCount\":2,\"timestamp\":{NOW}}}}}}}"),
    )
    .unwrap();
    // It is read, and the next write stores it under the current name.
    assert_eq!(read_usage_stats(&file).unwrap()["deploy"], used(2, NOW));
    record_usage_in(&file, "review", NOW).unwrap();
    let stored: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(stored[USAGE_KEY]["deploy"]["lastUseAt"], NOW);
    assert!(stored[USAGE_KEY]["deploy"].get("timestamp").is_none());
}

#[test]
fn a_missing_state_file_is_created_for_the_first_use() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join(STATE_FILE);
    record_usage_in(&file, "deploy", NOW).unwrap();
    let stored: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(stored.as_object().unwrap().len(), 1, "{stored}");
    assert_eq!(stored[USAGE_KEY]["deploy"]["usageCount"], 1_i32);
}

#[test]
fn repeated_uses_within_a_minute_are_counted_once() {
    let directory = tempfile::tempdir().unwrap();
    let file = state_file_with_other_fields(directory.path());
    let record = |name: &str, now: u64| record_in(&file, name, now);

    assert_eq!(record("deploy", NOW), Recorded::Counted);
    // Still inside the debounce window: not counted, and the stored time does
    // not move.
    assert_eq!(record("deploy", NOW + 1), Recorded::Ignored);
    assert_eq!(record("deploy", NOW + 59), Recorded::Ignored);
    assert_eq!(read_usage_stats(&file).unwrap()["deploy"], used(1, NOW));

    // Sixty seconds after the counted use the next one counts again.
    assert_eq!(record("deploy", NOW + 60), Recorded::Counted);
    assert_eq!(
        read_usage_stats(&file).unwrap()["deploy"],
        used(2, NOW + 60)
    );

    // The debounce applies to each name separately, and a name that was never
    // used is counted at once.
    assert_eq!(record("review", NOW + 61), Recorded::Counted);
    assert_eq!(record("review", NOW + 62), Recorded::Ignored);
    assert_eq!(record("deploy", NOW + 61), Recorded::Ignored);
    assert_eq!(read_usage_stats(&file).unwrap().len(), 2);
}

#[test]
fn the_debounce_window_is_sixty_seconds() {
    assert_eq!(DEBOUNCE, std::time::Duration::from_secs(60));
}

#[test]
fn a_damaged_state_file_is_left_alone() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join(STATE_FILE);
    // Not JSON: nothing is written, so whatever else writes this file can
    // repair it.
    fs::write(&file, "{ not json").unwrap();
    let before = fs::read(&file).unwrap();
    assert!(record_usage_in(&file, "deploy", NOW).is_err());
    assert_eq!(fs::read(&file).unwrap(), before);
    assert!(read_usage_stats(&file).is_err());

    // A JSON array is not a state file either.
    fs::write(&file, "[]").unwrap();
    assert!(record_usage_in(&file, "deploy", NOW).is_err());

    // A single damaged record does not take the others down with it.
    fs::write(
        &file,
        format!("{{\"{USAGE_KEY}\":{{\"deploy\":{{\"usageCount\":2,\"timestamp\":{NOW}}},\"broken\":\"nope\"}}}}"),
    )
    .unwrap();
    assert_eq!(read_usage_stats(&file).unwrap()["deploy"], used(2, NOW));
    assert_eq!(read_usage_stats(&file).unwrap().len(), 1);
}

#[test]
fn records_of_the_earlier_separate_file_are_moved_over_at_the_next_use() {
    let directory = tempfile::tempdir().unwrap();
    let legacy = directory.path().join(".cac").join("skill-usage.jsonl");
    fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    fs::write(
        &legacy,
        concat!(
            "{\"skillName\":\"deploy\",\"usageCount\":3,\"timestamp\":100}\n",
            "{\"skillName\":\"review\",\"timestamp\":110}\n",
            "not json at all\n",
        ),
    )
    .unwrap();
    let file = directory.path().join(STATE_FILE);

    // Before any use the earlier records are already read.
    let stats = read_usage_stats(&file).unwrap();
    assert_eq!(stats["deploy"], used(3, 100));
    assert_eq!(stats["review"], used(1, 110));
    assert!(legacy.exists(), "reading does not move anything");

    // The next use writes everything into the state file and removes the old
    // file.
    record_usage_in(&file, "review", NOW).unwrap();
    let stats = read_usage_stats(&file).unwrap();
    assert_eq!(stats["deploy"], used(3, 100));
    assert_eq!(stats["review"], used(2, NOW));
    assert!(!legacy.exists());
}

#[test]
fn the_state_file_sits_in_the_home_directory() {
    // SAFETY: the variable is restored before the test ends.
    let previous = std::env::var_os("USERPROFILE");
    unsafe {
        std::env::set_var("USERPROFILE", "D:\\somewhere");
    }
    let file = state_file();
    unsafe {
        match previous {
            Some(value) => std::env::set_var("USERPROFILE", value),
            None => std::env::remove_var("USERPROFILE"),
        }
    }
    assert_eq!(file, Path::new("D:\\somewhere").join(".cac.json"));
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
