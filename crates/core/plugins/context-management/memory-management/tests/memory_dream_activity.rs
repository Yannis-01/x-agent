use std::collections::HashMap;

use codeagent_plugin_memory_management::memory_dream::{
    DreamActivity, DreamGateDecision, DreamGateReason, DreamScheduleConfig,
    build_consolidation_prompt, generate_report, redact_error, redact_secrets, schedule_decision,
    should_scan_sessions, write_report,
};
use context_management_contracts::memory::{
    ExperienceCategory, ExperienceIndex, ExperienceIndexEntry, ExperienceNature, MemoryStatEntry,
    MemoryStats, REFINE_INSTRUCTIONS, TierLevel,
};

fn entry(filename: &str, updated_at: serde_json::Value) -> ExperienceIndexEntry {
    ExperienceIndexEntry {
        filename: filename.into(),
        title: filename.into(),
        category: ExperienceCategory::Debugging,
        nature: ExperienceNature::Pitfall,
        tier: TierLevel::B,
        quality_score: 80.0_f64,
        keywords: vec!["cache".into()],
        problem_patterns: vec!["build error".into()],
        updated_at,
        low_quality_recall_count: 0_u32,
        positive_feedback: false,
    }
}

fn index(entries: Vec<ExperienceIndexEntry>) -> ExperienceIndex {
    ExperienceIndex {
        last_updated: "1".into(),
        last_refined: None,
        active_count: entries.len() as u32,
        archived_count: 0_u32,
        entries,
        corrupted: false,
    }
}

fn stat(pos: u64, neg: u64, low: u32) -> MemoryStatEntry {
    MemoryStatEntry {
        recall_count: 1_i32,
        last_accessed_at_ms: pos,
        low_quality_recall_count: low as i32,
        last_negative_feedback_at_ms: neg,
        last_positive_feedback_at_ms: pos,
        low_quality_hit_count: 0_i32,
    }
}

#[test]
fn gate_short_circuits_disabled_remote_and_auto_memory() {
    let cfg = DreamScheduleConfig::default();
    assert_eq!(cfg.min_hours, 24_u32);
    assert_eq!(cfg.min_sessions, 5_u32);
    assert_eq!(
        schedule_decision(1_000_i64, 0_i64, 5_u32, true, &cfg, false, false),
        DreamGateDecision {
            allowed: false,
            reason: DreamGateReason::Disabled
        }
    );
    assert_eq!(
        schedule_decision(1_000_i64, 0_i64, 5_u32, true, &cfg, true, false),
        DreamGateDecision {
            allowed: false,
            reason: DreamGateReason::Disabled
        }
    );
}

#[test]
fn gate_cheapest_first_order() {
    let cfg = DreamScheduleConfig::default();
    let hour = 3_600_000_i64;
    assert_eq!(
        schedule_decision(hour, 1_000_i64, 10_u32, true, &cfg, true, true).reason,
        DreamGateReason::NotEnoughHours
    );
    assert_eq!(
        schedule_decision(30_i64 * hour, 1_000_i64, 4_u32, true, &cfg, true, true).reason,
        DreamGateReason::NotEnoughSessions
    );
    assert_eq!(
        schedule_decision(30_i64 * hour, 1_000_i64, 5_u32, false, &cfg, true, true).reason,
        DreamGateReason::LockHeld
    );
    assert_eq!(
        schedule_decision(30_i64 * hour, 1_000_i64, 5_u32, true, &cfg, true, true),
        DreamGateDecision {
            allowed: true,
            reason: DreamGateReason::Allowed
        }
    );
    assert!(should_scan_sessions(1_000_000_i64, 0_i64));
    assert!(!should_scan_sessions(
        1_000_000_i64,
        1_000_000_i64 - 600_000_i64 + 1_i64
    ));
}

#[test]
fn consolidation_prompt_has_five_phases_and_refine_instructions() {
    let prompt = build_consolidation_prompt("/tmp/memory", Some("extra context"));
    for phase in [
        "Orient",
        "Gather",
        "Consolidate",
        "Prune",
        "Experience Refinement",
    ] {
        assert!(prompt.contains(phase));
    }
    assert!(prompt.contains(REFINE_INSTRUCTIONS));
    assert!(prompt.contains("grep"));
    assert!(prompt.contains("tail -50"));
    assert!(prompt.contains("200"));
    assert!(prompt.contains("25000") || prompt.contains("25KB"));
    assert!(prompt.contains(".archived/"));
    assert!(prompt.contains("SKILL"));
    assert!(prompt.contains("extra context"));
}

#[test]
fn collect_activity_and_report_cover_all_sections_and_followups() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().to_string_lossy().into_owned();
    std::fs::create_dir_all(temp.path().join(".archived/debugging")).unwrap();
    std::fs::write(
        temp.path().join(".archived/debugging/experience_old.md"),
        "Archived: Superseded by experience_new.md",
    )
    .unwrap();
    std::fs::write(
        temp.path().join(".archived/debugging/experience_gone.md"),
        "Archived: obsolete",
    )
    .unwrap();
    let before = index(vec![
        entry("experience_keep.md", serde_json::json!(1_i64)),
        entry("experience_gone.md", serde_json::json!(2_i64)),
    ]);
    let after = index(vec![
        entry("experience_keep.md", serde_json::json!(3_i64)),
        entry("experience_new.md", serde_json::json!(4_i64)),
    ]);
    let mut stats = HashMap::new();
    stats.insert("experience_keep.md".into(), stat(500_u64, 600_u64, 3_u32));
    stats.insert("experience_new.md".into(), stat(100_u64, 0_u64, 0_u32));
    let stats = MemoryStats::from(stats);
    let workspace = codeagent_plugin_memory_management::memory_dream::MemoryDream::new(
        codeagent_plugin_memory_management::memory_dream::DreamConfig::default(),
    );
    let activity = workspace.collect_activity(&dir, 100_i64, &before, &after, &stats);
    assert_eq!(activity.extracted, 1_u32);
    assert_eq!(activity.extracted_files, vec!["experience_new.md"]);
    assert_eq!(activity.refined, 1_u32);
    assert_eq!(activity.merged, 1_u32);
    assert_eq!(activity.archived, 1_u32);
    assert_eq!(activity.feedback_positive, 1_u32);
    assert_eq!(activity.feedback_negative, 1_u32);
    assert_eq!(activity.skipped, vec!["experience_keep.md"]);
    let report = generate_report(&activity);
    for section in [
        "## Overview",
        "## Extraction",
        "## Refinement",
        "## Feedback",
        "## Quality Observations",
        "## Follow-up Items",
    ] {
        assert!(report.contains(section));
    }
    assert!(report.contains("Review") || report.contains("Archive"));

    let empty = DreamActivity::default();
    let report = generate_report(&empty);
    assert!(report.contains("No new experiences"));
    assert!(report.contains("No feedback detected"));
    assert!(report.contains("No quality issues detected"));

    write_report(&dir, "2026-01-01", "FIRST").unwrap();
    write_report(&dir, "2026-01-01", "SECOND").unwrap();
    let path = temp.path().join("dream-reports/2026-01-01.md");
    let content = std::fs::read_to_string(path).unwrap();
    assert!(content.contains("FIRST"));
    assert!(content.contains("SECOND"));
    assert!(content.find("FIRST").unwrap() < content.find("SECOND").unwrap());
}

#[test]
fn redaction_removes_secrets_and_url_queries() {
    let raw =
        "api_key=abc123 token: xyz sk-verysecret Bearer tok123 https://example.com/a?secret=1&x=2";
    let redacted = redact_secrets(raw);
    assert!(!redacted.contains("abc123"));
    assert!(!redacted.contains("xyz"));
    assert!(!redacted.contains("verysecret"));
    assert!(!redacted.contains("tok123"));
    assert!(!redacted.contains("secret=1"));
    assert!(redacted.contains("https://example.com/a"));
    assert_eq!(
        redact_error("api_key=abc123"),
        redact_secrets("api_key=abc123")
    );
    let _ = DreamActivity::default();
}
