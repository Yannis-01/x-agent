pub mod support;
use codeagent_plugin_permission::contracts::services::permission::{
    CordisGetPermissionRuleMatcher, extensions::provide_matcher,
};
use codeagent_plugin_permission::contracts::{permission::*, permission_rules::*};
use codeagent_plugin_permission::permission_rules::{
    GetPermissionRuleMatcherWithDefaults, ManagePermissionRules, MemoryRuleStore,
};
use cordis_plugin_sdk::{
    Context, FiberHandle, PluginRunContext, PreparedPlugin, sdk::FunctionPlugin,
};
use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use support::permission_evaluate::*;

fn rule(id: &str, vote: DecisionVote) -> RuleSpec {
    RuleSpec {
        id: id.into(),
        matcher_id: "tool_name_equals".into(),
        behavior: vote,
        source: PermissionRuleSource::LocalSettings,
        parameters: json!({"name":"read"}),
    }
}
fn evaluation() -> Evaluation {
    Evaluation {
        request: call(),
        session: SessionSnapshot {
            session_id: scope().session,
            revision: 0,
            binding: ModeBinding {
                mode_id: "m".into(),
                state_schema: "v1".into(),
            },
            state: json!(null),
            pre_plan_mode: None,
            session_paths: SessionPaths::default(),
        },
        rule_outcome: DecisionVote::Abstain,
        paths: Arc::new(codeagent_plugin_permission::permission_evaluate::check_path_in_working_directory::WorkingDirectories::default()),
    }
}
fn repository(root: &Context) -> Arc<ManagePermissionRules> {
    let matchers = Arc::new(GetPermissionRuleMatcherWithDefaults::new(Arc::new(
        CordisGetPermissionRuleMatcher(root.clone()),
    )));
    Arc::new(ManagePermissionRules::new(
        Arc::new(MemoryRuleStore::default()),
        matchers,
    ))
}
async fn vote(repo: &ManagePermissionRules) -> Result<DecisionVote, PermissionError> {
    Ok(repo
        .snapshot(scope())
        .await?
        .evaluate(&evaluation())
        .await?
        .vote)
}

/// SDV for runtime rule data changes.
/// # Brief
/// Add, update and remove a rule without restarting permission.
#[tokio::test]
async fn sdv_add_rule_live() {
    let runtime = runtime();
    let repo = repository(&runtime.context());
    assert_eq!(
        repo.update_permission_rules(
            scope(),
            0,
            vec![RuleChange::Add(rule("r", DecisionVote::Deny))]
        )
        .await
        .unwrap(),
        1
    );
    assert_eq!(vote(&repo).await.unwrap(), DecisionVote::Deny);
    assert_eq!(
        repo.update_permission_rules(
            scope(),
            1,
            vec![RuleChange::Update(rule("r", DecisionVote::Ask))]
        )
        .await
        .unwrap(),
        2
    );
    assert_eq!(vote(&repo).await.unwrap(), DecisionVote::Ask);
    repo.update_permission_rules(scope(), 2, vec![RuleChange::Remove("r".into())])
        .await
        .unwrap();
    assert_eq!(vote(&repo).await.unwrap(), DecisionVote::Ask);
}

/// SDV for concurrent rule writers.
/// # Brief
/// Two version-zero writes can commit only once.
#[tokio::test]
async fn sdv_rule_revision_conflict() {
    let runtime = runtime();
    let repo = repository(&runtime.context());
    let x = repo.update_permission_rules(
        scope(),
        0,
        vec![RuleChange::Add(rule("x", DecisionVote::Deny))],
    );
    let y = repo.update_permission_rules(
        scope(),
        0,
        vec![RuleChange::Add(rule("y", DecisionVote::Ask))],
    );
    let (x, y) = tokio::join!(x, y);
    assert!(matches!(
        (&x, &y),
        (Ok(1), Err(PermissionError::RevisionConflict))
            | (Err(PermissionError::RevisionConflict), Ok(1))
    ));
    assert_eq!(
        repo.get_permission_rules(scope())
            .await
            .unwrap()
            .rules
            .len(),
        1
    );
}

/// SDV for all-or-nothing rule compilation.
/// # Brief
/// An unknown algorithm prevents every mutation in the batch.
#[tokio::test]
async fn sdv_rule_batch_atomic() {
    let runtime = runtime();
    let repo = repository(&runtime.context());
    let mut bad = rule("bad", DecisionVote::Allow);
    bad.matcher_id = "unknown".into();
    assert!(matches!(
        repo.update_permission_rules(
            scope(),
            0,
            vec![
                RuleChange::Add(rule("good", DecisionVote::Deny)),
                RuleChange::Add(bad)
            ]
        )
        .await,
        Err(PermissionError::MatcherUnavailable(_))
    ));
    assert_eq!(
        repo.get_permission_rules(scope()).await.unwrap().revision,
        0
    );
    assert_eq!(vote(&repo).await.unwrap(), DecisionVote::Ask);
}
struct FailingStore;
impl RuleStore for FailingStore {
    fn load(&self, _: RuleScope) -> PermissionFuture<'_, RuleSetView> {
        Box::pin(async { Ok(RuleSetView::default()) })
    }
    fn commit(&self, _: RuleScope, _: u64, _: RuleSetView) -> PermissionFuture<'_, ()> {
        Box::pin(async { Err(PermissionError::StoreFailure("injected".into())) })
    }
}

/// SDV for storage failure before publication.
/// # Brief
/// The complete previous in-memory snapshot remains active.
#[tokio::test]
async fn sdv_rule_store_failure() {
    let runtime = runtime();
    let repo = ManagePermissionRules::new(
        Arc::new(FailingStore),
        Arc::new(GetPermissionRuleMatcherWithDefaults::new(Arc::new(
            CordisGetPermissionRuleMatcher(runtime.context()),
        ))),
    );
    // 会话级规则只保存在内存里，不经过规则存储；这里用不带会话的作用域验证存储失败。
    let scope = codeagent_plugin_permission::permission_rules::workspace_rule_scope("/work");
    let old = repo.snapshot(scope.clone()).await.unwrap();
    assert!(matches!(
        repo.update_permission_rules(
            scope.clone(),
            0,
            vec![RuleChange::Add(rule("r", DecisionVote::Deny))]
        )
        .await,
        Err(PermissionError::StoreFailure(_))
    ));
    assert_eq!(
        old.evaluate(&evaluation()).await.unwrap().vote,
        DecisionVote::Ask
    );
    assert_eq!(repo.get_permission_rules(scope).await.unwrap().revision, 0);
}

/// SDV for whole-rule-set snapshot isolation.
/// # Brief
/// A captured revision seven cannot see revision eight changes.
#[tokio::test]
async fn sdv_rule_snapshot() {
    let runtime = runtime();
    let repo = repository(&runtime.context());
    repo.update_permission_rules(
        scope(),
        0,
        vec![RuleChange::Add(rule("r", DecisionVote::Deny))],
    )
    .await
    .unwrap();
    for version in 1..7 {
        repo.update_permission_rules(
            scope(),
            version,
            vec![RuleChange::Update(rule("r", DecisionVote::Deny))],
        )
        .await
        .unwrap();
    }
    let old = repo.snapshot(scope()).await.unwrap();
    assert_eq!(
        repo.update_permission_rules(
            scope(),
            7,
            vec![RuleChange::Update(rule("r", DecisionVote::Allow))]
        )
        .await
        .unwrap(),
        8
    );
    assert_eq!(
        old.evaluate(&evaluation()).await.unwrap().vote,
        DecisionVote::Deny
    );
    assert_eq!(vote(&repo).await.unwrap(), DecisionVote::Allow);
}
struct CustomMatcher(&'static str);
impl RuleMatcher for CustomMatcher {
    fn descriptor(&self) -> MatcherDescriptor {
        MatcherDescriptor {
            matcher_id: "custom".into(),
            compiled_schema: self.0.into(),
        }
    }
    fn compile<'a>(&'a self, spec: &'a RuleSpec) -> PermissionFuture<'a, CompiledRule> {
        Box::pin(async move {
            Ok(CompiledRule {
                spec: spec.clone(),
                compiled_schema: self.0.into(),
                payload: json!(true),
            })
        })
    }
    fn evaluate<'a>(
        &'a self,
        _: &'a CompiledRule,
        _: &'a Evaluation,
    ) -> PermissionFuture<'a, bool> {
        Box::pin(async { Ok(true) })
    }
}
async fn custom(root: &Context, schema: &'static str) -> FiberHandle {
    root.spawn(
        PreparedPlugin::prepare(
            FunctionPlugin::new(
                "matcher",
                move |ctx: PluginRunContext, _: Arc<()>| async move {
                    provide_matcher(&ctx, Arc::new(CustomMatcher(schema)))
                },
            ),
            (),
        )
        .unwrap(),
    )
    .await
    .unwrap()
}
async fn custom_repo(root: &Context) -> Arc<ManagePermissionRules> {
    let repo = repository(root);
    let mut r = rule("r", DecisionVote::Deny);
    r.matcher_id = "custom".into();
    repo.update_permission_rules(scope(), 0, vec![RuleChange::Add(r)])
        .await
        .unwrap();
    repo
}

/// SDV for adding a matcher through Cordis.
/// # Brief
/// A rule references a separately supplied algorithm.
#[tokio::test]
async fn sdv_matcher_extension() {
    let runtime = runtime();
    let root = runtime.context();
    let p = custom(&root, "v1").await;
    let repo = custom_repo(&root).await;
    assert_eq!(vote(&repo).await.unwrap(), DecisionVote::Deny);
    p.dispose().await.unwrap();
}

/// SDV for missing required matching capability.
/// # Brief
/// The rule must fail rather than disappear.
#[tokio::test]
async fn sdv_matcher_unavailable() {
    let runtime = runtime();
    let root = runtime.context();
    let p = custom(&root, "v1").await;
    let repo = custom_repo(&root).await;
    let old = repo.snapshot(scope()).await.unwrap();
    p.dispose().await.unwrap();
    assert!(matches!(
        old.evaluate(&evaluation()).await,
        Err(PermissionError::MatcherUnavailable(_))
    ));
}

/// SDV for incompatible compiled business formats.
/// # Brief
/// Changed algorithms need a complete check_permission_approval_plan recompilation.
#[tokio::test]
async fn sdv_matcher_compatibility() {
    let runtime = runtime();
    let root = runtime.context();
    let p = custom(&root, "v1").await;
    let repo = custom_repo(&root).await;
    let old = repo.snapshot(scope()).await.unwrap();
    p.dispose().await.unwrap();
    let q = custom(&root, "v2").await;
    assert_eq!(
        old.evaluate(&evaluation()).await,
        Err(PermissionError::MatcherIncompatible)
    );
    assert_eq!(repo.reload_permission_rules(scope(), 1).await.unwrap(), 2);
    assert_eq!(vote(&repo).await.unwrap(), DecisionVote::Deny);
    q.dispose().await.unwrap();
}

/// The user settings and the user-local settings both map to the UserSettings source.
/// The same rule string in both files must load once, and the user-local file wins.
#[tokio::test]
async fn same_rule_in_two_user_layers_loads_once_and_local_wins() {
    use codeagent_plugin_permission::permission_evaluate::config::PermissionSettings;
    use codeagent_plugin_permission::permission_evaluate::read_permission_settings::PermissionRuleLayer;
    use codeagent_plugin_permission::permission_rules::load_permission_rules::sync_configured_permission_rules;

    let runtime = runtime();
    let repo = repository(&runtime.context());
    let mut settings = PermissionSettings::default();
    // The settings provider lists layers from lowest to highest precedence, so the
    // user-local layer arrives after the user layer.
    settings.rule_layers.push(PermissionRuleLayer {
        source: PermissionRuleSource::UserSettings,
        allow: vec!["mcp__wiki-mcp__fetch_wiki_content".into()],
        ..Default::default()
    });
    settings.rule_layers.push(PermissionRuleLayer {
        source: PermissionRuleSource::UserSettings,
        deny: vec!["mcp__wiki-mcp__fetch_wiki_content".into()],
        ..Default::default()
    });
    let changed = sync_configured_permission_rules(&repo, &settings, Some(Path::new("D:/work")))
        .await
        .expect("duplicate rules from two user layers must load");
    assert!(changed);
    let rules = repo
        .get_permission_rules(
            codeagent_plugin_permission::permission_rules::workspace_rule_scope("D:/work"),
        )
        .await
        .unwrap();
    let matching: Vec<_> = rules
        .rules
        .iter()
        .filter(|rule| rule.source == PermissionRuleSource::UserSettings)
        .collect();
    assert_eq!(matching.len(), 1, "the rule is loaded once");
    assert_eq!(
        matching[0].behavior,
        DecisionVote::Deny,
        "the user-local layer overrides the user layer"
    );
}
