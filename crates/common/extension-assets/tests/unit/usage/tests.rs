use crate::usage::{USAGE_FILE, UsageKind, UsageRecord, config_dir, record_usage};
use std::path::{Path, PathBuf};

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
