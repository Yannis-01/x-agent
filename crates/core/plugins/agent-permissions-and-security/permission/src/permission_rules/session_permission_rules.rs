//! 会话级规则的查询、新增和删除：规则只保存在内存里，按会话 ID 区分，不写入配置文件。
//! 会话结束后由权限插件清除。
use crate::contracts::permission::PermissionError;
use crate::contracts::permission_rules::{
    PermissionRuleItem, PermissionRuleSource, PermissionRuleValue, RuleBehavior, RuleChange,
    RuleManagement, RuleSpec,
};
use crate::permission_evaluate::write_permission_settings::rule_source_name;
use crate::permission_rules::manage_permission_rules::session_rule_scope;
use crate::permission_rules::parse_permission_rules::{
    format_permission_rule, parse_permission_rule, rule_value_of,
};
use std::sync::Arc;

/// 有并发修改导致版本冲突时，重新读取后再试的次数。
const RETRIES: usize = 16;

/// 会话级规则的查询、新增和删除，只修改内存里的规则。
pub struct EditSessionPermissionRules {
    rules: Arc<dyn RuleManagement>,
}

impl EditSessionPermissionRules {
    /// 创建会话规则的增删查入口，使用权限插件自己的规则存储。
    pub fn new(rules: Arc<dyn RuleManagement>) -> Self {
        Self { rules }
    }

    /// 向会话追加一条规则，规则立即参与该会话的权限判断。
    /// 同一条规则已经存在时不重复添加；存在但行为不同时，改为这次指定的行为。
    pub async fn add_permission_rule(
        &self,
        session_id: &str,
        behavior: RuleBehavior,
        rule_value: PermissionRuleValue,
    ) -> Result<PermissionRuleItem, PermissionError> {
        // 先确认规则能被解析，格式错误的规则不加入内存。
        let spec = parse_permission_rule(
            &rule_value.raw_rule(),
            behavior.into(),
            PermissionRuleSource::Session,
        )?;
        self.change(session_id, |rules| {
            match rules.iter().find(|rule| rule.id == spec.id) {
                Some(existing) if existing.behavior == spec.behavior => None,
                Some(_) => Some(RuleChange::Update(spec.clone())),
                None => Some(RuleChange::Add(spec.clone())),
            }
        })
        .await?;
        Ok(item(&spec))
    }

    /// 从会话删除一条规则，按行为和原始字符串精确匹配；返回是否删除了规则。
    pub async fn delete_permission_rule(
        &self,
        session_id: &str,
        behavior: RuleBehavior,
        raw_rule_string: &str,
    ) -> Result<bool, PermissionError> {
        if !self
            .change(session_id, |rules| {
                rules
                    .iter()
                    .find(|rule| is_rule(rule, behavior, raw_rule_string))
                    .map(|rule| RuleChange::Remove(rule.id.clone()))
            })
            .await?
        {
            return Err(PermissionError::RuleNotFound(raw_rule_string.to_owned()));
        }
        Ok(true)
    }

    /// 查询会话里的规则，可以按行为过滤。
    pub async fn list_permission_rules(
        &self,
        session_id: &str,
        behavior: Option<RuleBehavior>,
    ) -> Result<Vec<PermissionRuleItem>, PermissionError> {
        let view = self
            .rules
            .get_permission_rules(session_rule_scope(session_id))
            .await?;
        let mut items = Vec::new();
        items
            .try_reserve(view.rules.len())
            .map_err(|e| PermissionError::StoreFailure(e.to_string()))?;
        for rule in &view.rules {
            if rule.source != PermissionRuleSource::Session
                || behavior.is_some_and(|wanted| RuleBehavior::from(rule.behavior) != wanted)
            {
                continue;
            }
            items.push(item(rule));
        }
        Ok(items)
    }

    /// 在当前版本上修改会话规则，返回是否发生了修改。
    /// 有并发修改导致版本冲突时，重新读取后再试；重试次数用完仍冲突时返回版本冲突。
    async fn change(
        &self,
        session_id: &str,
        change: impl Fn(&[RuleSpec]) -> Option<RuleChange> + Send,
    ) -> Result<bool, PermissionError> {
        let scope = session_rule_scope(session_id);
        for _ in 0..RETRIES {
            let view = self.rules.get_permission_rules(scope.clone()).await?;
            let Some(change) = change(&view.rules) else {
                return Ok(false);
            };
            match self
                .rules
                .update_permission_rules(scope.clone(), view.revision, vec![change])
                .await
            {
                Ok(_) => return Ok(true),
                Err(PermissionError::RevisionConflict) => continue,
                Err(error) => return Err(error),
            }
        }
        Err(PermissionError::RevisionConflict)
    }

    /// 用一组规则整体替换该会话的规则：现有规则全部移除，再写入给定规则；一次提交完成。
    pub async fn replace_permission_rules(
        &self,
        session_id: &str,
        rules: &crate::contracts::permission_rules::RulesOfSource,
    ) -> Result<bool, PermissionError> {
        let mut next = Vec::new();
        for (behavior, list) in [
            (RuleBehavior::Allow, &rules.allow),
            (RuleBehavior::Deny, &rules.deny),
            (RuleBehavior::Ask, &rules.ask),
        ] {
            for raw in list {
                next.push(parse_permission_rule(
                    raw,
                    behavior.into(),
                    PermissionRuleSource::Session,
                )?);
            }
        }
        let scope = session_rule_scope(session_id);
        for _ in 0..RETRIES {
            let view = self.rules.get_permission_rules(scope.clone()).await?;
            let mut changes: Vec<RuleChange> = view
                .rules
                .iter()
                .map(|rule| RuleChange::Remove(rule.id.clone()))
                .collect();
            changes.extend(next.iter().cloned().map(RuleChange::Add));
            match self
                .rules
                .update_permission_rules(scope.clone(), view.revision, changes)
                .await
            {
                Ok(_) => return Ok(true),
                Err(PermissionError::RevisionConflict) => continue,
                Err(error) => return Err(error),
            }
        }
        Err(PermissionError::RevisionConflict)
    }
}

/// 判断一条规则是否就是指定的行为和原始字符串。
fn is_rule(rule: &RuleSpec, behavior: RuleBehavior, raw_rule_string: &str) -> bool {
    RuleBehavior::from(rule.behavior) == behavior
        && format_permission_rule(rule).is_some_and(|text| text == raw_rule_string)
}

/// 把内存里的规则转换成增删查接口使用的规则项。会话规则可以由这个接口删除。
fn item(rule: &RuleSpec) -> PermissionRuleItem {
    PermissionRuleItem {
        source: rule_source_name(rule.source).to_owned(),
        rule_behavior: rule.behavior.into(),
        rule_value: rule_value_of(rule).unwrap_or(PermissionRuleValue {
            tool_name: String::new(),
            rule_content: None,
        }),
        raw_rule_string: format_permission_rule(rule).unwrap_or_else(|| rule.id.clone()),
        editable: true,
    }
}
