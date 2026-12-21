//! 允许路径归一化与规则模板：展开、去重、能力映射和缺失工作目录的边界。

use agent_team_contracts::team::{AllowedPath, PathCapability};
use chrono::{TimeZone, Utc};
use std::path::Path;

use super::{normalize, rules_for};

/// 一条测试路径。
fn allowed(path: &str, capabilities: &[PathCapability]) -> AllowedPath {
    AllowedPath {
        path: path.to_owned(),
        capabilities: capabilities.to_vec(),
        added_by: "client".to_owned(),
        added_at: None,
    }
}

/// 绝对路径在规则里的写法：统一成正斜杠。
fn pattern(path: &Path) -> String {
    format!("{}/**", path.to_string_lossy().replace('\\', "/"))
}

#[test]
fn a_relative_path_is_expanded_and_duplicate_capabilities_are_merged() {
    let cwd = Path::new("/team");
    let normalized = normalize(
        vec![
            allowed("docs", &[PathCapability::Read]),
            allowed(" docs ", &[PathCapability::Edit]),
        ],
        Some(cwd),
        "leader",
        Utc.with_ymd_and_hms(2026, 12, 21, 9, 0, 0).unwrap(),
    );

    assert_eq!(normalized.len(), 1, "one entry per normalized path");
    assert_eq!(normalized[0].path, "/team/docs");
    assert_eq!(
        normalized[0].capabilities,
        vec![PathCapability::Read, PathCapability::Edit]
    );
    assert_eq!(normalized[0].added_by, "leader");
    assert!(normalized[0].added_at.is_some());
}

#[test]
fn capabilities_translate_to_the_documented_rule_set() {
    let docs = std::env::temp_dir().join("team-docs");
    let rules = rules_for(
        &allowed(&docs.to_string_lossy(), &[PathCapability::Read]),
        None,
    );
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].tool, "Read");
    assert_eq!(rules[0].content, pattern(&docs));

    let src = std::env::temp_dir().join("team-src");
    let rules = rules_for(
        &allowed(&src.to_string_lossy(), &[PathCapability::Edit]),
        None,
    );
    assert_eq!(
        rules
            .iter()
            .map(|rule| (rule.tool, rule.content.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("Edit", pattern(&src).as_str()),
            ("Write", pattern(&src).as_str())
        ]
    );

    let rules = rules_for(
        &allowed(&src.to_string_lossy(), &[PathCapability::Write]),
        None,
    );
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].tool, "Write");
}

#[test]
fn a_relative_path_without_a_working_directory_yields_no_rules() {
    assert!(rules_for(&allowed("docs", &[PathCapability::Read]), None).is_empty());
}

#[test]
fn an_empty_path_is_dropped() {
    assert!(
        normalize(
            vec![allowed("  ", &[PathCapability::Read])],
            None,
            "leader",
            Utc::now()
        )
        .is_empty()
    );
}
