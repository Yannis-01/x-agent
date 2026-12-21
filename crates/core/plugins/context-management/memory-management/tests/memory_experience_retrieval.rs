//! SDV for V1/V2 experience retrieval, thresholds, injection and timeouts.
mod support;

use std::{
    fs,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use codeagent_plugin_memory_management::memory_experience::{
    INJECT_TOKEN_BUDGET, MemoryExperience, MemoryExperienceConfig,
    emit_prefetch_collected_telemetry, emit_retrieve_telemetry, prefetch_collected_telemetry,
    render_injection, retrieve_telemetry,
};
use context_management_contracts::CancellationToken;
use context_management_contracts::memory::{
    ExperienceDocument, ExperienceRetrieveOptions, RankedExperience, RetrievalResult,
    RetrieveExitReason,
};
use support::FakeEvents;

fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn experience_text(
    title: &str,
    keywords: &str,
    problem_patterns: &str,
    tier: &str,
    quality: u32,
    body: &str,
) -> String {
    format!(
        "---\ntitle: {title}\ndescription: {title}\ntype: experience\ncategory: debugging\nnature: pitfall\ntier: {tier}\nqualityScore: {quality}\nkeywords: [{keywords}]\nproblemPatterns: [{problem_patterns}]\nupdated_at: \"2024-01-01T00:00:00Z\"\n---\n{body}"
    )
}

fn service(v2: bool) -> MemoryExperience {
    MemoryExperience::new(MemoryExperienceConfig {
        force_v2: Some(v2),
        ..MemoryExperienceConfig::default()
    })
}

fn body() -> &'static str {
    "## 做法\nRestart the service after clearing the leak.\n## 关键信号\nERR_404 memory leak\n## 场景\nRust memory leak debugging\n## 证据或例子\nObserved with tests.\n"
}

#[test]
fn v1_retrieves_top_one_and_injects_guidance() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("experience_a.md"),
        &experience_text(
            "Rust memory leak",
            "rust, memory",
            "memory leak",
            "A",
            90,
            body(),
        ),
    );
    write(
        &root.join("experience_b.md"),
        &experience_text("Other rust note", "rust", "unrelated", "D", 0, body()),
    );
    let memory_dir = root.to_string_lossy().into_owned();
    let events = FakeEvents::default();
    let experience = service(false).with_event_emitter(Arc::new(events.clone()));
    let result = experience
        .retrieve_experiences("rust memory leak", &memory_dir, None)
        .unwrap();
    assert_eq!(result.exit_reason, RetrieveExitReason::Success);
    assert_eq!(result.experiences.len(), 1_usize);
    assert_eq!(result.experiences[0].experience.filename, "experience_a.md");
    assert!(result.experiences[0].sections.is_none());
    assert_eq!(
        result.experiences[0].guidance_summary,
        "Restart the service after clearing the leak."
    );
    let text = experience.inject_experiences(&result, &memory_dir).unwrap();
    assert!(text.contains("[Relevant experience]"));
    assert!(text.contains("Restart the service"));
    assert!(!text.contains("## 关键信号"));
    let events_state = events.state.lock().unwrap();
    assert_eq!(events_state.injects.len(), 1_usize);
    assert_eq!(events_state.injects[0].injected_count, 1_usize);
    assert_eq!(events_state.recalls.len(), 1_usize);
    assert_eq!(events_state.recalls[0].source, "experience");

    let mut index: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("_experienceIndex.json")).unwrap()).unwrap();
    for entry in index["entries"].as_array_mut().unwrap() {
        if entry["filename"] == "experience_a.md" {
            entry["lowQualityRecallCount"] = serde_json::json!(3_u32);
        }
    }
    fs::write(
        root.join("_experienceIndex.json"),
        serde_json::to_vec_pretty(&index).unwrap(),
    )
    .unwrap();
    let filtered = experience
        .retrieve_experiences("memory leak", &memory_dir, None)
        .unwrap();
    assert!(filtered.experiences.is_empty());
    assert_eq!(filtered.exit_reason, RetrieveExitReason::NoCandidates);
}

#[test]
fn v1_non_technical_query_exits_before_reading_index() {
    let dir = tempfile::tempdir().unwrap();
    let memory_dir = dir.path().to_string_lossy().into_owned();
    let experience = service(false);
    let result = experience
        .retrieve_experiences("你好", &memory_dir, None)
        .unwrap();
    assert!(result.experiences.is_empty());
    assert_eq!(result.exit_reason, RetrieveExitReason::EmptyQuery);
    assert!(!dir.path().join("_experienceIndex.json").exists());

    let low = tempfile::tempdir().unwrap();
    write(
        &low.path().join("experience_low.md"),
        &experience_text("rust", "", "", "D", 0, body()),
    );
    let low_dir = low.path().to_string_lossy().into_owned();
    let result = experience
        .retrieve_experiences("rust memory", &low_dir, None)
        .unwrap();
    assert!(result.experiences.is_empty());
    assert_eq!(result.exit_reason, RetrieveExitReason::NoCandidates);
}

#[test]
fn v2_bm25f_strong_signal_reflection_and_injection_order() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("experience_a.md"),
        &experience_text(
            "Rust memory leak",
            "rust, memory",
            "memory leak E1001 ERR_404",
            "S",
            95,
            body(),
        ),
    );
    write(
        &root.join("experience_b.md"),
        &experience_text(
            "Rust memory leak copy",
            "rust, memory",
            "memory leak",
            "B",
            50,
            body(),
        ),
    );
    let memory_dir = root.to_string_lossy().into_owned();
    let experience = service(true);
    let result = experience
        .retrieve_experiences(
            "rust memory leak",
            &memory_dir,
            Some(ExperienceRetrieveOptions {
                error_signature: Some("E1001".into()),
            }),
        )
        .unwrap();
    assert_eq!(result.exit_reason, RetrieveExitReason::Success);
    assert!(!result.experiences.is_empty());
    assert_eq!(result.experiences[0].experience.filename, "experience_a.md");
    assert!(result.experiences[0].sections.is_some());
    let text = experience.inject_experiences(&result, &memory_dir).unwrap();
    let practice = text.find("## 做法").unwrap();
    let signal = text.find("## 关键信号").unwrap();
    let evidence = text.find("## 证据或例子").unwrap();
    assert!(practice < signal && signal < evidence);
    let strong = experience
        .retrieve_experiences("ERR_404", &memory_dir, None)
        .unwrap();
    assert_eq!(strong.exit_reason, RetrieveExitReason::Success);
    assert!(!strong.experiences.is_empty());
}

#[test]
fn v2_rejects_single_low_score_token_and_empty_index() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("experience_a.md"),
        &experience_text("uniqueterm", "", "", "D", 0, "## 做法\nbody\n"),
    );
    let memory_dir = root.to_string_lossy().into_owned();
    let experience = service(true);
    let result = experience
        .retrieve_experiences("uniqueterm zzzz", &memory_dir, None)
        .unwrap();
    assert!(result.experiences.is_empty());
    assert_eq!(result.exit_reason, RetrieveExitReason::NoCandidates);

    let empty = tempfile::tempdir().unwrap();
    let empty_dir = empty.path().to_string_lossy().into_owned();
    let result = experience
        .retrieve_experiences("rust memory leak", &empty_dir, None)
        .unwrap();
    assert!(result.experiences.is_empty());
    assert_eq!(result.exit_reason, RetrieveExitReason::EmptyIndex);
}

#[test]
fn v2_decay_top_three_timeout_and_token_budget() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for (index, filename) in [
        "experience_a.md",
        "experience_b.md",
        "experience_c.md",
        "experience_d.md",
    ]
    .iter()
    .enumerate()
    {
        let quality = 90_u32 - index as u32 * 20_u32;
        write(
            &root.join(filename),
            &experience_text(
                "Rust memory leak",
                "rust, memory",
                "memory leak",
                "A",
                quality,
                body(),
            ),
        );
    }
    let memory_dir = root.to_string_lossy().into_owned();
    let experience = service(true);
    let result = experience
        .retrieve_experiences("rust memory leak", &memory_dir, None)
        .unwrap();
    assert!(result.experiences.len() <= 3_usize);
    if let Some(top) = result.experiences.first() {
        for ranked in &result.experiences {
            assert!(ranked.score >= top.score * 0.5_f64);
        }
    }

    let timeout = MemoryExperience::new(MemoryExperienceConfig {
        force_v2: Some(true),
        timeout_v2_ms: 0_u64,
        ..MemoryExperienceConfig::default()
    });
    let timed = timeout
        .retrieve_experiences("rust memory leak", &memory_dir, None)
        .unwrap();
    assert!(timed.experiences.is_empty());
    assert_eq!(timed.exit_reason, RetrieveExitReason::TimeoutStage2);

    let long_dir = tempfile::tempdir().unwrap();
    let long_body = format!("## 做法\n{}\n", "x".repeat(12_000_usize));
    write(
        &long_dir.path().join("experience_long.md"),
        &experience_text(
            "Rust memory leak",
            "rust, memory",
            "memory leak",
            "S",
            95,
            &long_body,
        ),
    );
    let long_experience = service(true);
    let long_result = long_experience
        .retrieve_experiences("rust memory leak", &long_dir.path().to_string_lossy(), None)
        .unwrap();
    assert!(!long_result.experiences.is_empty());
    let long_text = render_injection(&long_result, true);
    assert!(long_text.chars().count() <= INJECT_TOKEN_BUDGET * 4_usize);
}

fn async_config(v2: bool, timeout_ms: u64, delay_ms: u64) -> MemoryExperienceConfig {
    MemoryExperienceConfig {
        force_v2: Some(v2),
        timeout_v1_ms: timeout_ms,
        timeout_v2_ms: timeout_ms,
        retrieval_delay_ms: Some(delay_ms),
        ..MemoryExperienceConfig::default()
    }
}

#[tokio::test]
async fn async_v2_timeout_releases_main_flow_with_stage2_reason() {
    let dir = tempfile::tempdir().unwrap();
    write(
        &dir.path().join("experience_a.md"),
        &experience_text(
            "Rust memory leak",
            "rust, memory",
            "memory leak",
            "S",
            95,
            body(),
        ),
    );
    let experience = MemoryExperience::new(async_config(true, 60_u64, 500_u64));
    let start = Instant::now();
    let result = experience
        .retrieve_experiences_async(
            "rust memory leak",
            &dir.path().to_string_lossy(),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(start.elapsed() < Duration::from_millis(350));
    assert!(result.experiences.is_empty());
    assert!(result.is_empty);
    assert_eq!(result.exit_reason, RetrieveExitReason::TimeoutStage2);
}

#[tokio::test]
async fn async_v1_timeout_returns_stage1_reason() {
    let dir = tempfile::tempdir().unwrap();
    let experience = MemoryExperience::new(async_config(false, 60_u64, 500_u64));
    let start = Instant::now();
    let result = experience
        .retrieve_experiences_async(
            "rust memory leak",
            &dir.path().to_string_lossy(),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(start.elapsed() < Duration::from_millis(350));
    assert!(result.experiences.is_empty());
    assert_eq!(result.exit_reason, RetrieveExitReason::TimeoutStage1);
}

#[tokio::test]
async fn async_cancel_discards_late_result() {
    let dir = tempfile::tempdir().unwrap();
    write(
        &dir.path().join("experience_a.md"),
        &experience_text(
            "Rust memory leak",
            "rust, memory",
            "memory leak",
            "S",
            95,
            body(),
        ),
    );
    let experience = MemoryExperience::new(MemoryExperienceConfig {
        force_v2: Some(true),
        timeout_v2_ms: 2000_u64,
        retrieval_delay_ms: Some(500_u64),
        ..MemoryExperienceConfig::default()
    });
    let cancel = CancellationToken::new();
    let task_experience = experience.clone();
    let task_cancel = cancel.clone();
    let dir_text = dir.path().to_string_lossy().into_owned();
    let handle = tokio::spawn(async move {
        task_experience
            .retrieve_experiences_async("rust memory leak", &dir_text, None, task_cancel)
            .await
    });
    tokio::time::sleep(Duration::from_millis(30)).await;
    let cancel_start = Instant::now();
    cancel.cancel();
    let result = handle.await.unwrap().unwrap();
    assert!(cancel_start.elapsed() < Duration::from_millis(300));
    assert!(result.experiences.is_empty());
    assert!(result.is_empty);
}

#[test]
fn telemetry_fields_and_exit_reason_codes_are_locked() {
    let success = RetrievalResult {
        experiences: vec![RankedExperience {
            experience: ExperienceDocument {
                filename: "experience_a.md".into(),
                content: "## 做法\nDo it\n".into(),
            },
            score: 10.0_f64,
            guidance_summary: "Do it".into(),
            sections: None,
        }],
        is_empty: false,
        exit_reason: RetrieveExitReason::Success,
        stage1_candidates: 1_usize,
    };
    let telemetry = retrieve_telemetry(&success, 12_u64);
    assert_eq!(telemetry.result_count, 1_usize);
    assert!(!telemetry.is_empty);
    assert_eq!(telemetry.duration_ms, 12_u64);
    assert_eq!(telemetry.exit_reason, 5_u8);
    emit_retrieve_telemetry(&success, 12_u64);

    let cases = [
        (RetrieveExitReason::EmptyQuery, 0_u8),
        (RetrieveExitReason::EmptyIndex, 1_u8),
        (RetrieveExitReason::TimeoutStage1, 2_u8),
        (RetrieveExitReason::NoCandidates, 3_u8),
        (RetrieveExitReason::TimeoutStage2, 4_u8),
        (RetrieveExitReason::Success, 5_u8),
        (RetrieveExitReason::Error, 6_u8),
    ];
    for (reason, code) in cases {
        let result = RetrievalResult {
            exit_reason: reason,
            is_empty: true,
            ..RetrievalResult::default()
        };
        let telemetry = retrieve_telemetry(&result, 7_u64);
        assert_eq!(telemetry.exit_reason, code);
        assert!(telemetry.is_empty);
        assert_eq!(telemetry.result_count, 0_usize);
        assert_eq!(telemetry.duration_ms, 7_u64);
    }
    let timeout = RetrievalResult {
        exit_reason: RetrieveExitReason::TimeoutStage2,
        is_empty: true,
        ..RetrievalResult::default()
    };
    emit_retrieve_telemetry(&timeout, 2000_u64);

    let prefetch = prefetch_collected_telemetry("session-secret", 2_usize, 33_u64);
    assert_eq!(prefetch.count, 2_usize);
    assert_eq!(prefetch.duration_ms, 33_u64);
    assert_eq!(
        prefetch,
        prefetch_collected_telemetry("session-secret", 2_usize, 33_u64)
    );
    assert_ne!(
        prefetch.session_id_hash,
        prefetch_collected_telemetry("session-other", 2_usize, 33_u64).session_id_hash
    );
    emit_prefetch_collected_telemetry("session-secret", 2_usize, 33_u64);
}
