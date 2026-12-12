use git_contracts::{
    MAX_SLUG_INPUT_LEN, MAX_SLUG_LEN, build_agent_worktree_slug, build_workflow_worktree_slug,
    is_whitelisted_cleanup_slug, is_whitelisted_worktree_path, normalize_workflow_slug, retry_slug,
    validate_input_slug, validate_product_slug, worktree_path_for,
};
use std::path::Path;

#[test]
fn slug_validation_enforces_bounds_and_safe_segments() {
    assert!(validate_input_slug("feature-1").is_ok());
    assert!(validate_input_slug("team/feature_a.1").is_ok());
    assert!(validate_input_slug("").is_err());
    assert!(validate_input_slug("../escape").is_err());
    assert!(validate_input_slug("a/../b").is_err());
    assert!(validate_input_slug("/abs").is_err());
    assert!(validate_input_slug("trail/").is_err());
    assert!(validate_input_slug("a//b").is_err());
    assert!(validate_input_slug("bad space").is_err());

    let max_in = "a".repeat(MAX_SLUG_INPUT_LEN);
    assert!(validate_input_slug(&max_in).is_ok());
    assert!(validate_input_slug(&format!("{max_in}x")).is_err());

    let wf = normalize_workflow_slug(&max_in).unwrap();
    assert_eq!(wf.len(), MAX_SLUG_LEN);
    assert_eq!(normalize_workflow_slug(&wf).unwrap(), wf);
    assert!(
        !normalize_workflow_slug("wf_task")
            .unwrap()
            .starts_with("wf_wf_")
    );

    let r2 = retry_slug(&max_in, 2).unwrap();
    assert!(r2.ends_with("_r2"));
    assert!(validate_product_slug(&r2).is_ok());

    let built_wf = build_workflow_worktree_slug("wf_123", "step_1").unwrap();
    assert_eq!(built_wf, "wf_123-step_1");
    assert!(!built_wf.starts_with("wf_wf_"));
    assert!(is_whitelisted_cleanup_slug(&built_wf));
}

#[test]
fn cleanup_whitelist_matches_exact_five_patterns_and_rejects_user_names() {
    let auto_agent = build_agent_worktree_slug("abc1234deadbeef");
    assert_eq!(auto_agent, "agent-aabc1234");
    assert!(is_whitelisted_cleanup_slug(&auto_agent));
    assert!(is_whitelisted_cleanup_slug("agent-a1234567_r2"));
    assert!(is_whitelisted_cleanup_slug("wf_m1a2b3_deadbeef-build"));
    assert!(is_whitelisted_cleanup_slug("wf_run1-step2_r2"));
    assert!(is_whitelisted_cleanup_slug("wf-12"));
    assert!(is_whitelisted_cleanup_slug("bridge-sess1"));
    assert!(is_whitelisted_cleanup_slug("job-nightly-1a2b3c4d"));

    // User-authored or mismatched names must NEVER be auto-cleaned.
    assert!(!is_whitelisted_cleanup_slug("agent-my-feature"));
    assert!(!is_whitelisted_cleanup_slug("agent-short1"));
    assert!(!is_whitelisted_cleanup_slug("wf-myfeature"));
    assert!(!is_whitelisted_cleanup_slug("wf_no_step_separator"));
    assert!(!is_whitelisted_cleanup_slug("job-nightly-badhex"));
    assert!(!is_whitelisted_cleanup_slug("feat-alpha"));
}

#[test]
fn worktree_paths_and_whitelist_reject_escapes() {
    let repo = Path::new("/tmp/repo");
    assert_eq!(
        worktree_path_for(repo, "fix-1").unwrap(),
        repo.join(".codeagent").join("worktrees").join("fix-1")
    );
    assert!(is_whitelisted_worktree_path(
        repo,
        &repo.join(".codeagent/worktrees/fix-1")
    ));
    assert!(is_whitelisted_worktree_path(
        repo,
        &repo.join("worktrees/w1")
    ));
    assert!(is_whitelisted_worktree_path(
        repo,
        &repo.join(".worktrees/w1")
    ));
    assert!(is_whitelisted_worktree_path(
        repo,
        &repo.join(".git/worktrees/w1")
    ));
    assert!(!is_whitelisted_worktree_path(repo, repo));
    assert!(!is_whitelisted_worktree_path(
        repo,
        &repo.join(".codeagent/worktrees")
    ));
    assert!(!is_whitelisted_worktree_path(
        repo,
        Path::new("/tmp/repo/../other/.codeagent/worktrees/x")
    ));
}
