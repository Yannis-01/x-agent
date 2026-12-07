use crate::usage::{
    RESIDENT_LIMIT, USAGE_FILE, UsageKind, UsageRecord, UsageStat, config_dir, read_usage_stats,
    record_usage, resident_names,
};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn record(seconds: u64, kind: UsageKind) -> UsageRecord {
    UsageRecord {
        skill_name: "deploy".into(),
        skill_directory: PathBuf::from("/home/me/.cac/skills/deploy"),
        unix_seconds: seconds,
        project: PathBuf::from("/work/project"),
        kind,
    }
}

#[test]
fn a_record_is_one_json_line_with_the_field_names_of_the_design() {
    let value: serde_json::Value =
        serde_json::from_str(&record(1_796_530_000, UsageKind::Active).to_json_line()).unwrap();
    assert_eq!(value["skillName"], "deploy");
    assert_eq!(value["skillPath"], "/home/me/.cac/skills/deploy");
    assert_eq!(value["time"], "2026-12-06T04:06:40Z");
    assert_eq!(value["project"], "/work/project");
    assert_eq!(value["type"], "active");
    let value: serde_json::Value =
        serde_json::from_str(&record(1_796_530_000, UsageKind::Prompt).to_json_line()).unwrap();
    assert_eq!(value["type"], "prompt");
}

#[test]
fn unix_time_converts_to_iso_dates_at_year_boundaries() {
    let time_of = |seconds: u64| {
        let value: serde_json::Value =
            serde_json::from_str(&record(seconds, UsageKind::Active).to_json_line()).unwrap();
        value["time"].as_str().unwrap().to_owned()
    };
    assert_eq!(time_of(0), "1970-01-01T00:00:00Z");
    assert_eq!(time_of(1_767_225_599), "2025-12-31T23:59:59Z");
    assert_eq!(time_of(1_767_225_600), "2026-01-01T00:00:00Z");
    assert_eq!(time_of(1_798_761_599), "2026-12-31T23:59:59Z");
    // 2028 is a leap year: the day after February 28 is the 29th.
    assert_eq!(time_of(1_835_395_200), "2028-02-29T00:00:00Z");
}

#[test]
fn paths_use_forward_slashes() {
    let mut windows = record(0, UsageKind::Active);
    windows.project = PathBuf::from(r"C:\work\project");
    let value: serde_json::Value = serde_json::from_str(&windows.to_json_line()).unwrap();
    assert_eq!(value["project"], "C:/work/project");
}

#[test]
fn records_are_appended_to_the_file_under_the_config_directory() {
    let directory = tempfile::tempdir().unwrap();
    // SAFETY: this crate's tests run one at a time, and the variable is removed
    // again before the test ends.
    unsafe {
        std::env::set_var("CODEAGENT3_CONFIG_DIR", directory.path());
    }
    assert_eq!(config_dir(), directory.path());
    let first = UsageRecord::now(
        "deploy",
        Path::new("/skills/deploy"),
        Path::new("/work"),
        UsageKind::Active,
    );
    let second = UsageRecord::now(
        "deploy",
        Path::new("/skills/deploy"),
        Path::new("/work"),
        UsageKind::Prompt,
    );
    record_usage(&first);
    record_usage(&second);
    let text = std::fs::read_to_string(directory.path().join(USAGE_FILE)).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    let last: serde_json::Value = serde_json::from_str(lines[1]).unwrap();
    assert_eq!(last["type"], "prompt");
    assert_eq!(last["skillName"], "deploy");
    assert!(last["time"].as_str().unwrap().ends_with('Z'));
    // SAFETY: as above.
    unsafe {
        std::env::remove_var("CODEAGENT3_CONFIG_DIR");
    }
}

const DAY: u64 = 86_400;

#[test]
fn the_resident_score_follows_use_and_recency() {
    // Never used: no points at all.
    assert_eq!(UsageStat::default().resident_score(1_000 * DAY), 0.0);

    // Used once just now: 0.6 x log2(2) + 0.4 x 1 = 1.0.
    let mut stat = UsageStat::default();
    stat.record_used(1_000 * DAY);
    assert!((stat.resident_score(1_000 * DAY) - 1.0).abs() < 1e-9);

    // A week later the recency part has halved: 0.6 + 0.2.
    assert!((stat.resident_score(1_007 * DAY) - 0.8).abs() < 1e-9);
    // Two weeks later it has halved again.
    assert!((stat.resident_score(1_014 * DAY) - 0.7).abs() < 1e-9);

    // Used three times: 0.6 x log2(4) = 1.2 from frequency alone.
    let mut often = UsageStat::default();
    for day in 1_000..1_003 {
        often.record_used(day * DAY);
    }
    assert_eq!(often.count, 3);
    assert_eq!(often.last_used, Some(1_002 * DAY));
    assert!((often.resident_score(1_002 * DAY) - 1.6).abs() < 1e-9);

    // A record older than the latest one does not move the latest one back.
    often.record_used(500 * DAY);
    assert_eq!(often.last_used, Some(1_002 * DAY));
}

#[test]
fn usage_is_counted_per_name_from_the_record_file() {
    let directory = tempfile::tempdir().unwrap();
    // No file yet: nothing has been used.
    assert!(read_usage_stats(directory.path()).unwrap().is_empty());

    let record = |name: &str, at: u64| {
        let mut record = UsageRecord::now(
            name,
            Path::new("/skills"),
            Path::new("/work"),
            UsageKind::Prompt,
        );
        record.unix_seconds = at;
        record.to_json_line()
    };
    let mut text = String::new();
    for (name, at) in [("deploy", 10), ("deploy", 12), ("review", 11)] {
        text.push_str(&format!("{}\n", record(name, at * DAY)));
    }
    text.push_str("not json at all\n");
    text.push_str("{\"skillName\": \"no timestamp\"}\n");
    fs::write(directory.path().join(USAGE_FILE), text).unwrap();

    let stats = read_usage_stats(directory.path()).unwrap();
    assert_eq!(
        stats["deploy"],
        UsageStat {
            count: 2,
            last_used: Some(12 * DAY)
        }
    );
    assert_eq!(stats["review"].count, 1);
    assert_eq!(stats.len(), 2, "{stats:?}");
}

#[test]
fn the_most_used_names_stay_and_the_rest_give_way() {
    let names = |range: std::ops::Range<u32>| -> Vec<String> {
        range.map(|index| format!("s{index:02}")).collect()
    };
    let candidates = names(0..35);
    let mut stats: std::collections::BTreeMap<String, UsageStat> =
        std::collections::BTreeMap::new();
    // `s34` was used yesterday; everything else was never used.
    stats
        .entry("s34".to_owned())
        .or_default()
        .record_used(999 * DAY);

    let resident = resident_names(&candidates, &stats, &[], 1_000 * DAY, RESIDENT_LIMIT);
    assert_eq!(resident.len(), RESIDENT_LIMIT);
    // The used one is in; among the never-used ones the order of the names decides.
    assert!(resident.contains("s34"));
    assert!(resident.contains("s00"));
    assert!(!resident.contains("s33"));
    assert!(!resident.contains("s29"));

    // Forced names stay whatever their use, and names that are not candidates
    // are ignored.
    let forced = ["s33".to_owned(), "gone".to_owned()];
    let resident = resident_names(&candidates, &stats, &forced, 1_000 * DAY, RESIDENT_LIMIT);
    assert!(resident.contains("s33"));
    assert!(!resident.contains("gone"));
    assert_eq!(resident.len(), RESIDENT_LIMIT + 1);

    // With fewer candidates than the limit everything stays.
    let few = names(0..3);
    let resident = resident_names(&few, &stats, &[], 1_000 * DAY, RESIDENT_LIMIT);
    assert_eq!(resident.len(), 3);

    // A skill used today outranks one used twice four weeks ago: recent use
    // counts for more than one extra use long ago.
    let mut stats: std::collections::BTreeMap<String, UsageStat> =
        std::collections::BTreeMap::new();
    for _ in 0..2 {
        stats
            .entry("old".to_owned())
            .or_default()
            .record_used(972 * DAY);
    }
    stats
        .entry("new".to_owned())
        .or_default()
        .record_used(1_000 * DAY);
    assert!(
        stats["new"].resident_score(1_000 * DAY) > stats["old"].resident_score(1_000 * DAY),
        "{stats:?}"
    );
}
