//! 获取权限规则匹配器的 Cordis 适配。
use super::check_permission_extension_id::check_permission_extension_id;
use super::extensions::*;
use crate::contracts::permission::*;
use crate::contracts::permission_rules::*;
use cordis_plugin_sdk::{Context, ServiceRef};
use std::{collections::BTreeSet, sync::Arc};

/// Matcher discovery with business format validation at the caller.
pub struct CordisGetPermissionRuleMatcher(pub Context);
impl GetPermissionRuleMatcher for CordisGetPermissionRuleMatcher {
    fn get_permission_rule_matcher<'a>(
        &'a self,
        id: &'a str,
    ) -> PermissionFuture<'a, Arc<dyn RuleMatcher>> {
        Box::pin(async move {
            let mut found = None;
            let mut ids = BTreeSet::new();
            for service in discover_matchers(&self.0)
                .await
                .map_err(|_| PermissionError::MatcherUnavailable(id.into()))?
            {
                let descriptor = service
                    .call(|s, _| s.0.descriptor())
                    .map_err(|_| PermissionError::MatcherUnavailable(id.into()))?;
                check_permission_extension_id(&mut ids, &descriptor.matcher_id)?;
                if descriptor.matcher_id == id {
                    found = Some(Arc::new(CallableMatcher {
                        service,
                        descriptor,
                    }) as Arc<dyn RuleMatcher>);
                }
            }
            found.ok_or_else(|| PermissionError::MatcherUnavailable(id.into()))
        })
    }
}
struct CallableMatcher {
    service: ServiceRef<MatcherService>,
    descriptor: MatcherDescriptor,
}
impl RuleMatcher for CallableMatcher {
    fn descriptor(&self) -> MatcherDescriptor {
        self.descriptor.clone()
    }
    fn compile<'a>(&'a self, spec: &'a RuleSpec) -> PermissionFuture<'a, CompiledRule> {
        Box::pin(async move {
            self.service
                .call_async(|s, _| async move { s.0.compile(spec).await })
                .await
                .map_err(|_| {
                    PermissionError::MatcherUnavailable(self.descriptor.matcher_id.clone())
                })?
        })
    }
    fn evaluate<'a>(
        &'a self,
        rule: &'a CompiledRule,
        eval: &'a Evaluation,
    ) -> PermissionFuture<'a, bool> {
        Box::pin(async move {
            self.service
                .call_async(|s, _| async move { s.0.evaluate(rule, eval).await })
                .await
                .map_err(|_| {
                    PermissionError::MatcherUnavailable(self.descriptor.matcher_id.clone())
                })?
        })
    }
}
