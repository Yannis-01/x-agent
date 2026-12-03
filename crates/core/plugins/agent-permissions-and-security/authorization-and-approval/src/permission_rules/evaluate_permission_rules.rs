//! 规则模块作为一个可选检查项接入权限判断：按“进程级 → 工作区级 → 会话级”的顺序取规则并判断。
use super::manage_permission_rules::{ManagePermissionRules, evaluate_permission_rules};
use permission_approval_contracts::permission::*;
use std::sync::Arc;

/// 进程级规则的作用域：整个进程共用一份。
pub fn process_rule_scope() -> EvaluationScope {
    EvaluationScope {
        subject: "*".into(),
        workspace: None,
        session: String::new(),
    }
}

/// 工作区级规则的作用域：同一个工作目录的会话共用一份。
pub fn workspace_rule_scope(directory: &str) -> EvaluationScope {
    EvaluationScope {
        subject: "*".into(),
        workspace: Some(directory.to_owned()),
        session: String::new(),
    }
}

/// 把一次判断用到的三层规则在判断时取齐，避免切换模式或目录时混用。
struct LayeredRuleSnapshot {
    rules: Arc<ManagePermissionRules>,
}

/// 可选的规则检查项；移除此实现不需要修改权限判断主流程。
pub struct EvaluatePermissionRules(pub Arc<ManagePermissionRules>);
impl PermissionPolicy for EvaluatePermissionRules {
    fn descriptor(&self) -> PolicyDescriptor {
        PolicyDescriptor {
            policy_id: "rules".into(),
        }
    }
    fn snapshot<'a>(
        &'a self,
        _: &'a EvaluationScope,
    ) -> PermissionFuture<'a, Arc<dyn PolicySnapshot>> {
        Box::pin(async move {
            Ok(Arc::new(LayeredRuleSnapshot {
                rules: self.0.clone(),
            }) as Arc<dyn PolicySnapshot>)
        })
    }
}
impl PolicySnapshot for LayeredRuleSnapshot {
    fn evaluate<'a>(&'a self, eval: &'a Evaluation) -> PermissionFuture<'a, VoteWithReason> {
        Box::pin(async move {
            let mut layers = Vec::new();
            layers.push(self.rules.snapshot(process_rule_scope()).await?);
            if let Some(directory) = eval
                .session
                .session_paths
                .working_directory
                .as_deref()
                .and_then(|p| p.to_str())
            {
                layers.push(self.rules.snapshot(workspace_rule_scope(directory)).await?);
            }
            layers.push(self.rules.snapshot(eval.request.scope.clone()).await?);
            let refs = layers.iter().map(Arc::as_ref).collect::<Vec<_>>();
            evaluate_permission_rules(&refs, eval).await
        })
    }
}
