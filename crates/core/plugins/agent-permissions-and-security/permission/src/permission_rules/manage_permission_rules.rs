//! Whole-set rule transactions and immutable business compilation snapshots.
use crate::contracts::{permission::*, permission_rules::*};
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

/// Default memory backend; compare-and-commit is atomic.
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
/// 规则检查项按作用域取用它；测试可以用它验证单个作用域的规则。
pub struct CompiledRuleSet {
    rules: Vec<CompiledRule>,
    matchers: Arc<dyn GetPermissionRuleMatcher>,
}
impl CompiledRuleSet {
    /// 这套规则里的原始规则，按存放顺序排列。
    pub fn specs(&self) -> impl Iterator<Item = &RuleSpec> {
        self.rules.iter().map(|rule| &rule.spec)
    }

    /// 只用这一个作用域的规则判断一次请求。
    pub fn evaluate<'a>(&'a self, eval: &'a Evaluation) -> PermissionFuture<'a, VoteWithReason> {
        Box::pin(async move { evaluate_permission_rules(std::slice::from_ref(&self), eval).await })
    }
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

/// 询问原因里携带匹配规则原始内容的分隔符。
///
/// 审批插件据此还原用户看到的规则内容（例如 `python:*`），用于危险操作标记；规则 ID 是
/// `来源/原文` 的拼接，不能直接当规则内容使用。
pub const ASK_RULE_CONTENT_SEPARATOR: &str = " | rule: ";

/// 把规则转换成规则字符串里的内容部分；工具级规则没有内容时返回 None。
fn ask_rule_content(rule: &CompiledRule) -> Option<String> {
    rule.spec
        .parameters
        .get("pattern")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
}

/// 生成带规则内容的询问原因；工具级规则没有内容，原因里只有规则 ID。
fn ask_vote(rule: &CompiledRule) -> VoteWithReason {
    let reason = match ask_rule_content(rule) {
        Some(content) => format!(
            "ask rule matched: {}{ASK_RULE_CONTENT_SEPARATOR}{content}",
            rule.spec.id
        ),
        None => format!("ask rule matched: {}", rule.spec.id),
    };
    vote(DecisionVote::Ask, reason)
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
                    builtin_ask.get_or_insert_with(|| match ask_rule_content(rule) {
                        Some(content) => {
                            format!("{}{ASK_RULE_CONTENT_SEPARATOR}{content}", rule.spec.id)
                        }
                        None => rule.spec.id.clone(),
                    });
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
                DecisionVote::Ask => return Ok(ask_vote(rule)),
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

/// 会话级规则的作用域：只按会话 ID 区分，与调用主体和工作区无关。
pub fn session_rule_scope(session_id: &str) -> RuleScope {
    RuleScope {
        subject: "*".into(),
        workspace: None,
        session: session_id.to_owned(),
        run: None,
    }
}

/// 运行级规则的作用域：同一次运行内的工具调用共用一份规则。
pub fn run_rule_scope(session_id: &str, run_id: &str) -> RuleScope {
    RuleScope {
        subject: "*".into(),
        workspace: None,
        session: session_id.to_owned(),
        run: Some(run_id.to_owned()),
    }
}

/// 作用域带会话时返回它的会话 ID；进程级和工作区级作用域没有会话。
fn session_id_of(scope: &RuleScope) -> Option<String> {
    (!scope.session.is_empty()).then(|| scope.session.clone())
}

/// 作用域带运行时返回 `(会话 ID, 运行 ID)`；其余作用域没有运行。
fn run_of(scope: &RuleScope) -> Option<(String, String)> {
    match (&scope.run, session_id_of(scope)) {
        (Some(run), Some(session)) if !run.is_empty() => Some((session, run.clone())),
        _ => None,
    }
}

/// 某个会话的规则数据，只保存在内存里。
type SessionRuleMap = BTreeMap<String, RuleSetView>;
/// 某次运行的规则数据，只保存在内存里；运行结束后由权限插件删除。
type RunRuleMap = BTreeMap<(String, String), RuleSetView>;

type RuleSnapshots = BTreeMap<RuleScope, Arc<CompiledRuleSet>>;
type ChangeNotification =
    Arc<dyn Fn(RuleScope, u64, &[RuleSpec]) -> Result<(), String> + Send + Sync>;

/// Rule component owns data versions, not plugin registration or service lifetimes.
pub struct ManagePermissionRules {
    store: Arc<dyn RuleStore>,
    matchers: Arc<dyn GetPermissionRuleMatcher>,
    write: tokio::sync::Mutex<()>,
    active: Mutex<RuleSnapshots>,
    sessions: Mutex<SessionRuleMap>,
    runs: Mutex<RunRuleMap>,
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
            sessions: Mutex::new(BTreeMap::new()),
            runs: Mutex::new(BTreeMap::new()),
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
    fn session_rules(&self) -> Result<MutexGuard<'_, SessionRuleMap>, PermissionError> {
        self.sessions
            .lock()
            .map_err(|_| storage("session rules poisoned"))
    }
    fn run_rules(&self) -> Result<MutexGuard<'_, RunRuleMap>, PermissionError> {
        self.runs.lock().map_err(|_| storage("run rules poisoned"))
    }
    /// 读取一个作用域的规则数据：会话级规则来自内存，其余作用域来自规则存储。
    async fn load(&self, scope: &RuleScope) -> Result<RuleSetView, PermissionError> {
        match run_of(scope) {
            Some(key) => Ok(self.run_rules()?.get(&key).cloned().unwrap_or_default()),
            None => match session_id_of(scope) {
                Some(id) => Ok(self.session_rules()?.get(&id).cloned().unwrap_or_default()),
                None => self.store.load(scope.clone()).await,
            },
        }
    }
    /// 会话结束时删除该会话的全部规则；没有规则时也返回成功，不发出规则变更事件。
    pub async fn remove_session_rules(&self, session_id: &str) -> Result<(), PermissionError> {
        let _write = self.write.lock().await;
        self.session_rules()?.remove(session_id);
        self.active()?.remove(&session_rule_scope(session_id));
        // 会话关闭时，它名下尚未结束的运行规则一并清除。
        self.runs
            .lock()
            .map_err(|_| storage("run rules poisoned"))?
            .retain(|(session, _), _| session != session_id);
        self.active()?
            .retain(|scope, _| !(scope.session == session_id && scope.run.is_some()));
        Ok(())
    }

    /// 运行结束时删除这次运行的规则；没有规则时也返回成功，不发出规则变更事件。
    pub async fn remove_run_rules(
        &self,
        session_id: &str,
        run_id: &str,
    ) -> Result<(), PermissionError> {
        let _write = self.write.lock().await;
        self.run_rules()?
            .remove(&(session_id.to_owned(), run_id.to_owned()));
        self.active()?.remove(&run_rule_scope(session_id, run_id));
        Ok(())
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
    /// 取得指定作用域的完整编译快照。带会话的作用域按会话 ID 取用会话级规则。
    pub async fn snapshot(
        &self,
        scope: RuleScope,
    ) -> Result<Arc<CompiledRuleSet>, PermissionError> {
        let _write = self.write.lock().await;
        // 运行级规则按会话和运行取用，会话级规则按会话取用；调用主体和工作区不参与。
        let scope = match run_of(&scope) {
            Some((session, run)) => run_rule_scope(&session, &run),
            None => match session_id_of(&scope) {
                Some(id) => session_rule_scope(&id),
                None => scope,
            },
        };
        if let Some(snapshot) = self.active()?.get(&scope).cloned() {
            return Ok(snapshot);
        }
        let view = self.load(&scope).await?;
        let compiled = self.compile(&view).await?;
        self.active()?.insert(scope, compiled.clone());
        Ok(compiled)
    }
    /// 保存一个新版本并刷新编译快照：会话级规则只写内存，其余作用域写入规则存储。
    async fn publish(
        &self,
        scope: RuleScope,
        expected: u64,
        next: RuleSetView,
    ) -> Result<u64, PermissionError> {
        let compiled = self.compile(&next).await?;
        let notified_rules = next.rules.clone();
        let version = next.revision;
        let scope = match run_of(&scope) {
            Some((session, run)) => {
                let key = (session.clone(), run.clone());
                {
                    let mut runs = self.run_rules()?;
                    if runs.get(&key).map_or(0, |rules| rules.revision) != expected {
                        return Err(PermissionError::RevisionConflict);
                    }
                    if next.revision != revision(expected)? {
                        return Err(PermissionError::InvalidRequest(
                            "nonconsecutive rule revision".into(),
                        ));
                    }
                    runs.insert(key, next);
                }
                run_rule_scope(&session, &run)
            }
            None => match session_id_of(&scope) {
                Some(id) => {
                    {
                        let mut sessions = self.session_rules()?;
                        if sessions.get(&id).map_or(0, |rules| rules.revision) != expected {
                            return Err(PermissionError::RevisionConflict);
                        }
                        if next.revision != revision(expected)? {
                            return Err(PermissionError::InvalidRequest(
                                "nonconsecutive rule revision".into(),
                            ));
                        }
                        sessions.insert(id.clone(), next);
                    }
                    session_rule_scope(&id)
                }
                None => {
                    self.store.commit(scope.clone(), expected, next).await?;
                    scope
                }
            },
        };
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
        Box::pin(async move { self.load(&scope).await })
    }
    fn update_permission_rules(
        &self,
        scope: RuleScope,
        expected: u64,
        changes: Vec<RuleChange>,
    ) -> PermissionFuture<'_, u64> {
        Box::pin(async move {
            let _write = self.write.lock().await;
            let mut next = self.load(&scope).await?;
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
            let mut next = self.load(&scope).await?;
            if next.revision != expected {
                return Err(PermissionError::RevisionConflict);
            }
            next.revision = revision(expected)?;
            self.publish(scope, expected, next).await
        })
    }
}
