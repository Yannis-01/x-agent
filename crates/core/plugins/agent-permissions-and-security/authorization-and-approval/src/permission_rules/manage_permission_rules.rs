//! Whole-set rule transactions and immutable business compilation snapshots.
use permission_approval_contracts::{permission::*, permission_rules::*};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, MutexGuard},
};

fn storage(message: impl ToString) -> PermissionError {
    PermissionError::StoreFailure(message.to_string())
}
fn revision(value: u64) -> Result<u64, PermissionError> {
    value
        .checked_add(1)
        .ok_or_else(|| storage("rule revision exhausted"))
}

/// Default memory backend; compare-and-commit includes grant receipts.
#[derive(Default)]
pub struct MemoryRuleStore {
    data: Mutex<BTreeMap<RuleScope, RuleSetView>>,
}
impl RuleStore for MemoryRuleStore {
    fn load(&self, scope: RuleScope) -> PermissionFuture<'_, RuleSetView> {
        Box::pin(async move {
            Ok(self
                .data
                .lock()
                .map_err(|_| storage("rule store poisoned"))?
                .get(&scope)
                .cloned()
                .unwrap_or_default())
        })
    }
    fn commit(
        &self,
        scope: RuleScope,
        expected: u64,
        next: RuleSetView,
    ) -> PermissionFuture<'_, ()> {
        Box::pin(async move {
            let mut data = self
                .data
                .lock()
                .map_err(|_| storage("rule store poisoned"))?;
            if data.get(&scope).map(|s| s.revision).unwrap_or(0) != expected {
                return Err(PermissionError::RevisionConflict);
            }
            if next.revision != revision(expected)? {
                return Err(PermissionError::InvalidRequest(
                    "nonconsecutive rule revision".into(),
                ));
            }
            data.insert(scope, next);
            Ok(())
        })
    }
}
/// 编译后的整套规则，以及编译时使用的匹配器。
/// 编排层通过 PolicySnapshot 使用它，不直接引用这个类型；测试可以用它验证单个作用域的规则。
pub struct CompiledRuleSet {
    rules: Vec<CompiledRule>,
    matchers: Arc<dyn GetPermissionRuleMatcher>,
}
impl CompiledRuleSet {
    // 判断一条规则是否匹配本次调用。
    async fn matches(
        &self,
        rule: &CompiledRule,
        eval: &Evaluation,
    ) -> Result<bool, PermissionError> {
        let matcher = self
            .matchers
            .get_permission_rule_matcher(&rule.spec.matcher_id)
            .await?;
        if matcher.descriptor().compiled_schema != rule.compiled_schema {
            return Err(PermissionError::MatcherIncompatible);
        }
        matcher.evaluate(rule, eval).await
    }
}

/// 单个作用域的规则快照：判断时只使用这一层规则。
impl PolicySnapshot for CompiledRuleSet {
    fn evaluate<'a>(&'a self, eval: &'a Evaluation) -> PermissionFuture<'a, VoteWithReason> {
        Box::pin(async move { evaluate_permission_rules(std::slice::from_ref(&self), eval).await })
    }
}

/// bypassPermissions 模式的 ID，用于判断内置询问规则是否直接放行。
pub const BYPASS_PERMISSIONS_MODE_ID: &str = "bypassPermissions";
/// 工具级匹配器的 ID；工具级允许规则不构成对内置询问规则的覆盖。
const TOOL_NAME_MATCHER_ID: &str = "tool_name_equals";

/// 进入 auto 模式时需要暂时停用的允许规则前缀。
pub const DANGEROUS_ALLOW_PREFIXES: [&str; 6] =
    ["python", "python3", "node", "git credential", "pwsh", "iex"];
/// auto 模式的 ID。
pub const AUTO_MODE_ID: &str = "auto";

/// auto 模式下，危险的允许规则暂时停用，退出 auto 模式后恢复。
pub fn is_dangerous_allow(rule: &CompiledRule) -> bool {
    rule.spec.behavior == DecisionVote::Allow
        && rule.spec.source != PermissionRuleSource::Builtin
        && rule.spec.matcher_id != TOOL_NAME_MATCHER_ID
        && rule
            .spec
            .parameters
            .get("pattern")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|pattern| {
                DANGEROUS_ALLOW_PREFIXES
                    .iter()
                    .any(|prefix| pattern.trim().starts_with(prefix))
            })
}

fn is_stripped(rule: &CompiledRule, eval: &Evaluation) -> bool {
    eval.session.binding.mode_id == AUTO_MODE_ID && is_dangerous_allow(rule)
}

/// 判断一条内容级允许规则是否只是通配符（如 `Bash(*))`）；通配符允许不构成对内置询问规则的覆盖。
fn is_wildcard_allow(rule: &CompiledRule) -> bool {
    rule.spec
        .parameters
        .get("pattern")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|pattern| pattern.trim().trim_end_matches(':').trim() == "*")
}
fn vote(vote: DecisionVote, reason: String) -> VoteWithReason {
    VoteWithReason { vote, reason }
}

/// 按设计稿的顺序判断多层规则，得到结果 A：
/// 内置拒绝 → 用户拒绝 → 内置询问（可被覆盖）→ 用户询问 → 用户允许 → 都未命中时为询问。
/// 层与层之间合并使用，不按层覆盖。
pub(super) async fn evaluate_permission_rules(
    layers: &[&CompiledRuleSet],
    eval: &Evaluation,
) -> Result<VoteWithReason, PermissionError> {
    let bypass = eval.session.binding.mode_id == BYPASS_PERMISSIONS_MODE_ID;
    let mut content_allow = false;
    let mut builtin_ask: Option<String> = None;
    for layer in layers {
        for rule in &layer.rules {
            if is_stripped(rule, eval) || !layer.matches(rule, eval).await? {
                continue;
            }
            let builtin = rule.spec.source == PermissionRuleSource::Builtin;
            match (builtin, rule.spec.behavior) {
                (_, DecisionVote::Deny) => {
                    return Ok(vote(
                        DecisionVote::Deny,
                        format!("deny rule matched: {}", rule.spec.id),
                    ));
                }
                (true, DecisionVote::Ask) => {
                    builtin_ask.get_or_insert_with(|| rule.spec.id.clone());
                }
                (false, DecisionVote::Allow)
                    if rule.spec.matcher_id != TOOL_NAME_MATCHER_ID && !is_wildcard_allow(rule) =>
                {
                    content_allow = true;
                }
                _ => {}
            };
        }
    }
    if let Some(id) = builtin_ask
        && !(bypass || content_allow)
    {
        return Ok(vote(
            DecisionVote::Ask,
            format!("builtin ask rule matched: {id}"),
        ));
    }
    for layer in layers {
        for rule in &layer.rules {
            if is_stripped(rule, eval)
                || !layer.matches(rule, eval).await?
                || rule.spec.source == PermissionRuleSource::Builtin
            {
                continue;
            }
            match rule.spec.behavior {
                DecisionVote::Ask => {
                    return Ok(vote(
                        DecisionVote::Ask,
                        format!("ask rule matched: {}", rule.spec.id),
                    ));
                }
                DecisionVote::Allow => {
                    return Ok(vote(
                        DecisionVote::Allow,
                        format!("allow rule matched: {}", rule.spec.id),
                    ));
                }
                _ => {}
            }
        }
    }
    Ok(vote(DecisionVote::Ask, "no rule matched".into()))
}

type RuleSnapshots = BTreeMap<RuleScope, Arc<CompiledRuleSet>>;
type ChangeNotification =
    Arc<dyn Fn(RuleScope, u64, &[RuleSpec]) -> Result<(), String> + Send + Sync>;

/// Rule component owns data versions, not plugin registration or service lifetimes.
pub struct ManagePermissionRules {
    store: Arc<dyn RuleStore>,
    matchers: Arc<dyn GetPermissionRuleMatcher>,
    write: tokio::sync::Mutex<()>,
    active: Mutex<RuleSnapshots>,
    notify: Option<ChangeNotification>,
}
impl ManagePermissionRules {
    /// Construct using independent storage and matching ports.
    pub fn new(store: Arc<dyn RuleStore>, matchers: Arc<dyn GetPermissionRuleMatcher>) -> Self {
        Self {
            store,
            matchers,
            write: tokio::sync::Mutex::new(()),
            active: Mutex::new(BTreeMap::new()),
            notify: None,
        }
    }
    /// Attach an optional best-effort business-change projection.
    pub fn with_notifications(mut self, notify: ChangeNotification) -> Self {
        self.notify = Some(notify);
        self
    }
    fn active(&self) -> Result<MutexGuard<'_, RuleSnapshots>, PermissionError> {
        self.active
            .lock()
            .map_err(|_| storage("rule snapshots poisoned"))
    }
    async fn compile(&self, view: &RuleSetView) -> Result<Arc<CompiledRuleSet>, PermissionError> {
        let mut rules = Vec::new();
        rules.try_reserve(view.rules.len()).map_err(storage)?;
        let mut ids = BTreeSet::new();
        for spec in &view.rules {
            if spec.id.trim().is_empty()
                || spec.matcher_id.trim().is_empty()
                || !ids.insert(spec.id.clone())
            {
                return Err(PermissionError::InvalidRequest(
                    "empty or duplicate rule identifier".into(),
                ));
            }
            let matcher = self
                .matchers
                .get_permission_rule_matcher(&spec.matcher_id)
                .await?;
            let compiled = matcher.compile(spec).await?;
            if compiled.spec != *spec
                || compiled.compiled_schema != matcher.descriptor().compiled_schema
            {
                return Err(PermissionError::MatcherIncompatible);
            }
            rules.push(compiled);
        }
        Ok(Arc::new(CompiledRuleSet {
            rules,
            matchers: self.matchers.clone(),
        }))
    }
    /// Capture a complete rule revision.
    /// 取得指定作用域的完整编译快照。
    pub async fn snapshot(
        &self,
        scope: RuleScope,
    ) -> Result<Arc<CompiledRuleSet>, PermissionError> {
        let _write = self.write.lock().await;
        if let Some(snapshot) = self.active()?.get(&scope).cloned() {
            return Ok(snapshot);
        }
        let view = self.store.load(scope.clone()).await?;
        let compiled = self.compile(&view).await?;
        self.active()?.insert(scope, compiled.clone());
        Ok(compiled)
    }
    async fn publish(
        &self,
        scope: RuleScope,
        expected: u64,
        next: RuleSetView,
    ) -> Result<u64, PermissionError> {
        let compiled = self.compile(&next).await?;
        let notified_rules = next.rules.clone();
        let version = next.revision;
        self.store.commit(scope.clone(), expected, next).await?;
        self.active()?.insert(scope.clone(), compiled);
        if let Some(notify) = &self.notify {
            let _ = notify(scope, version, &notified_rules);
        }
        Ok(version)
    }
    fn change(next: &mut RuleSetView, changes: Vec<RuleChange>) -> Result<(), PermissionError> {
        next.rules.try_reserve(changes.len()).map_err(storage)?;
        for change in changes {
            match change {
                RuleChange::Add(rule) => {
                    if next.rules.iter().any(|r| r.id == rule.id) {
                        return Err(PermissionError::InvalidRequest("duplicate rule".into()));
                    }
                    next.rules.push(rule);
                }
                RuleChange::Update(rule) => {
                    let target = next
                        .rules
                        .iter_mut()
                        .find(|r| r.id == rule.id)
                        .ok_or_else(|| PermissionError::InvalidRequest("missing rule".into()))?;
                    *target = rule;
                }
                RuleChange::Remove(id) => {
                    let position =
                        next.rules.iter().position(|r| r.id == id).ok_or_else(|| {
                            PermissionError::InvalidRequest("missing rule".into())
                        })?;
                    next.rules.remove(position);
                }
            }
        }
        Ok(())
    }
}
impl RuleManagement for ManagePermissionRules {
    fn get_permission_rules(&self, scope: RuleScope) -> PermissionFuture<'_, RuleSetView> {
        self.store.load(scope)
    }
    fn update_permission_rules(
        &self,
        scope: RuleScope,
        expected: u64,
        changes: Vec<RuleChange>,
    ) -> PermissionFuture<'_, u64> {
        Box::pin(async move {
            let _write = self.write.lock().await;
            let mut next = self.store.load(scope.clone()).await?;
            if next.revision != expected {
                return Err(PermissionError::RevisionConflict);
            }
            Self::change(&mut next, changes)?;
            next.revision = revision(expected)?;
            self.publish(scope, expected, next).await
        })
    }
    fn reload_permission_rules(
        &self,
        scope: RuleScope,
        expected: u64,
    ) -> PermissionFuture<'_, u64> {
        Box::pin(async move {
            let _write = self.write.lock().await;
            let mut next = self.store.load(scope.clone()).await?;
            if next.revision != expected {
                return Err(PermissionError::RevisionConflict);
            }
            next.revision = revision(expected)?;
            self.publish(scope, expected, next).await
        })
    }
    fn grant_permission_rules(
        &self,
        scope: RuleScope,
        key: String,
        expected: u64,
        rules: Vec<RuleSpec>,
    ) -> PermissionFuture<'_, RuleGrantReceipt> {
        Box::pin(async move {
            let _write = self.write.lock().await;
            let mut next = self.store.load(scope.clone()).await?;
            if let Some((_, original, receipt)) = next.grants.iter().find(|(k, _, _)| *k == key) {
                return if *original == rules {
                    Ok(receipt.clone())
                } else {
                    Err(PermissionError::IdempotencyConflict)
                };
            }
            if key.trim().is_empty()
                || rules.is_empty()
                || rules.iter().any(|r| r.behavior != DecisionVote::Allow)
            {
                return Err(PermissionError::InvalidRequest("invalid rule grant".into()));
            }
            if next.revision != expected {
                return Err(PermissionError::RevisionConflict);
            }
            let mut changes = Vec::new();
            changes.try_reserve(rules.len()).map_err(storage)?;
            for rule in &rules {
                changes.push(RuleChange::Add(rule.clone()));
            }
            Self::change(&mut next, changes)?;
            next.revision = revision(expected)?;
            let receipt = RuleGrantReceipt {
                command_key: key.clone(),
                revision: next.revision,
            };
            next.grants.try_reserve(1).map_err(storage)?;
            next.grants.push((key, rules, receipt.clone()));
            self.publish(scope, expected, next).await?;
            Ok(receipt)
        })
    }
}
